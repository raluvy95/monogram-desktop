//! Mobile-compatible direct-message controls and deterministic, durable projections.
use crate::model::Message;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};
use tokio_xmpp::minidom::Element;
pub const CORRECT: &str = "urn:xmpp:message-correct:0";
pub const REACTIONS: &str = "urn:xmpp:reactions:0";
pub const RETRACT: &str = "urn:xmpp:message-retract:1";
pub const OLD_RETRACT: &str = "urn:xmpp:message-retract:0";
const FASTEN: &str = "urn:xmpp:fasten:0";
const FALLBACK: &str = "urn:xmpp:fallback:0";
const CLIENT: &str = "jabber:client";
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Correct {
        target: String,
    },
    React {
        target: String,
        emojis: BTreeSet<String>,
    },
    Retract {
        target: String,
        legacy: bool,
    },
}
impl Action {
    pub fn target(&self) -> &str {
        match self {
            Self::Correct { target }
            | Self::React { target, .. }
            | Self::Retract { target, .. } => target,
        }
    }
}
pub fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.encode_utf16().count() <= 4096
}
fn empty(element: &Element) -> bool {
    element.children().next().is_none() && element.text().trim_matches(|c| c <= '\u{20}').is_empty()
}
fn one<'a>(xml: &'a Element, name: &str, ns: &str) -> Result<Option<&'a Element>, ()> {
    let mut found = xml.children().filter(|c| c.is(name, ns));
    let first = found.next();
    if found.next().is_some() {
        Err(())
    } else {
        Ok(first)
    }
}
fn target(element: &Element) -> Result<String, ()> {
    let id = element.attr("id").filter(|v| valid_id(v)).ok_or(())?;
    Ok(id.into())
}
pub fn public_legacy_content(xml: &Element) -> Result<Option<Element>, ()> {
    if xml
        .get_child("encrypted", crate::crypto::legacy::NS)
        .is_none()
        || xml.get_child("reactions", REACTIONS).is_none()
        || xml
            .children()
            .any(|child| child.name() == "encrypted" && child.ns() != crate::crypto::legacy::NS)
    {
        return Ok(None);
    }
    // Legacy ciphertext protects no reaction metadata; keep its classification public.
    let mut clear = xml.clone();
    let nodes = clear.take_nodes();
    for node in nodes {
        if node.as_element().is_none_or(|child| {
            !child.is("encrypted", crate::crypto::legacy::NS)
                && !child.is("encryption", "urn:xmpp:eme:0")
                && !child.is("body", CLIENT)
        }) {
            clear.append_node(node);
        }
    }
    match parse(&clear)? {
        Some(Action::React { .. }) => Ok(Some(clear)),
        _ => Err(()),
    }
}
pub fn parse(xml: &Element) -> Result<Option<Action>, ()> {
    let correction = one(xml, "replace", CORRECT)
        .ok()
        .flatten()
        .filter(|e| empty(e))
        .and_then(|e| target(e).ok());
    let current = one(xml, "retract", RETRACT)?;
    let mut legacy = None;
    for wrapper in xml.children().filter(|c| c.is("apply-to", FASTEN)) {
        if wrapper.get_child("retract", OLD_RETRACT).is_some() {
            if legacy.is_some() || wrapper.children().count() != 1 {
                return Err(());
            }
            legacy = Some(wrapper);
        }
    }
    let retraction = if let Some(e) = current {
        if legacy.is_some() || !empty(e) {
            return Err(());
        }
        Some(Action::Retract {
            target: target(e)?,
            legacy: false,
        })
    } else if let Some(e) = legacy {
        if !empty(e.children().next().unwrap()) {
            return Err(());
        }
        Some(Action::Retract {
            target: target(e)?,
            legacy: true,
        })
    } else {
        None
    };
    if let Some(reactions) = one(xml, "reactions", REACTIONS)? {
        if correction.is_some()
            || retraction.is_some()
            || !reactions.text().trim_matches(|c| c <= '\u{20}').is_empty()
            || reactions.children().count() > 32
            || xml.get_child("file-sharing", "urn:xmpp:sfs:0").is_some()
        {
            return Err(());
        }
        let id = target(reactions)?;
        let mut emojis = BTreeSet::new();
        for e in reactions.children() {
            let emoji = e.text();
            if !e.is("reaction", REACTIONS)
                || e.children().next().is_some()
                || emoji.is_empty()
                || emoji.encode_utf16().count() > 128
                || emoji.chars().any(|c| {
                    c.is_control()
                        || c.is_whitespace()
                            && !matches!(c, '\u{85}' | '\u{a0}' | '\u{2007}' | '\u{202f}')
                })
            {
                return Err(());
            }
            emojis.insert(emoji);
        }
        if let Some(reply) = one(xml, "reply", "urn:xmpp:reply:0")? {
            if reply.attr("id") != Some(&id) {
                return Err(());
            }
        }
        let body = xml
            .get_child("body", CLIENT)
            .map(|b| b.text())
            .unwrap_or_default();
        if !body.is_empty() {
            let valid = xml
                .children()
                .filter(|f| f.is("fallback", FALLBACK) && f.attr("for") == Some(REACTIONS))
                .any(|f| {
                    let mut children = f.children();
                    let Some(text) = children.next() else {
                        return false;
                    };
                    children.next().is_none()
                        && text.is("body", FALLBACK)
                        && text.children().next().is_none()
                        && text
                            .attr_ns("http://www.w3.org/XML/1998/namespace", "lang")
                            .is_none()
                        && ((text.attr("start").is_none() && text.attr("end").is_none())
                            || (text.attr("start") == Some("0")
                                && text.attr("end")
                                    == Some(body.chars().count().to_string().as_str())))
                });
            if !valid {
                return Err(());
            }
        }
        return Ok(Some(Action::React { target: id, emojis }));
    }
    if retraction.is_some() {
        return Ok(retraction);
    }
    Ok(correction.map(|target| Action::Correct { target }))
}
pub fn canonical_emoji(value: &str) -> Option<String> {
    static VALUES: OnceLock<BTreeMap<&'static str, &'static str>> = OnceLock::new();
    let values = VALUES.get_or_init(|| {
        include_str!("../assets/reaction-emoji.tsv")
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .collect()
    });
    values
        .get(value.replace('\u{fe0f}', "").as_str())
        .map(|v| (*v).into())
}
pub fn decorate(root: &mut Element, action: &Action) {
    match action {
        Action::Correct { target } => {
            root.append_child(
                Element::builder("replace", CORRECT)
                    .attr("id".try_into().unwrap(), target)
                    .build(),
            );
        }
        Action::React { target, emojis } => {
            let nodes = root.take_nodes();
            for node in nodes {
                if node.as_element().is_none_or(|e| {
                    !e.is("body", CLIENT)
                        && !e.is("reply", "urn:xmpp:reply:0")
                        && !e.is("fallback", FALLBACK)
                }) {
                    root.append_node(node);
                }
            }
            let mut set = Element::builder("reactions", REACTIONS)
                .attr("id".try_into().unwrap(), target)
                .build();
            for emoji in emojis {
                set.append_child(
                    Element::builder("reaction", REACTIONS)
                        .append(emoji.as_str())
                        .build(),
                );
            }
            root.append_child(set);
        }
        Action::Retract { target, legacy } => {
            let ns = if *legacy { OLD_RETRACT } else { RETRACT };
            let mut retract = Element::builder("retract", ns).build();
            if *legacy {
                root.append_child(
                    Element::builder("apply-to", FASTEN)
                        .attr("id".try_into().unwrap(), target)
                        .append(retract)
                        .build(),
                );
            } else {
                retract.set_attr("".into(), "id".try_into().unwrap(), target);
                root.append_child(retract);
            }
            root.append_child(
                Element::builder("fallback", FALLBACK)
                    .attr("for".try_into().unwrap(), ns)
                    .build(),
            );
        }
    }
    if root.get_child("store", "urn:xmpp:hints").is_none() {
        root.append_child(Element::builder("store", "urn:xmpp:hints").build());
    }
}
pub fn source_key(message: &Message) -> String {
    message
        .aliases
        .iter()
        .find(|v| v.starts_with("wire:"))
        .or_else(|| message.aliases.iter().find(|v| v.starts_with("omemo2:")))
        .or_else(|| message.aliases.first())
        .cloned()
        .unwrap_or_else(|| format!("local:{}", message.id))
}
pub fn original_wire(message: &Message) -> Option<String> {
    valid_id(&message.wire_id).then(|| message.wire_id.clone())
}
/// XEP-0359 room-assigned IDs take precedence for group replies and retractions.
pub fn stanza_reference(message: &Message) -> Option<String> {
    message.aliases.iter().find_map(|alias| {
        alias.strip_prefix("room-archive:").filter(|id| valid_id(id)).map(str::to_owned)
    }).or_else(|| original_wire(message))
}
pub fn room_reply_address(message: &Message, room: &str) -> String {
    let sender = message.legacy_room_sender.as_ref()
        .filter(|sender| sender.room == room).map(|sender| sender.occupant.as_str())
        .unwrap_or(&message.sender);
    sender.parse::<tokio_xmpp::jid::Jid>().ok()
        .filter(|jid| jid.resource().is_some() && jid.to_bare().as_str() == room)
        .map(|jid| jid.to_string()).unwrap_or_default()
}
pub fn reaction_reference(message: &Message) -> Option<String> {
    // XEP-0444: in a group chat a reaction points at the id the room assigned (its stanza-id),
    // which is the only one every occupant can resolve. Direct chats never carry that alias.
    message
        .aliases
        .iter()
        .find_map(|v| {
            v.strip_prefix("room-archive:")
                .filter(|v| valid_id(v))
                .map(str::to_string)
        })
        .or_else(|| {
            message.aliases.iter().find_map(|v| {
                v.strip_prefix("origin:")
                    .filter(|v| valid_id(v))
                    .map(str::to_string)
            })
        })
        .or_else(|| original_wire(message))
}
fn match_wire(message: &Message, target: &str) -> bool {
    message.wire_id == target
        || message
            .aliases
            .iter()
            .any(|v| v.strip_prefix("wire:") == Some(target))
}
fn same_action_author(base: &Message, event: &Message, account: &str, peer: &str) -> bool {
    if base.own != event.own { return false; }
    match (&base.legacy_room_sender, &event.legacy_room_sender) {
        (Some(a), Some(b)) => a.room == peer && b.room == peer && a.author == b.author,
        (None, Some(b)) => base.own && b.room == peer && b.author == account,
        (Some(a), None) => base.own && event.sender == account && a.room == peer && a.author == account,
        (None, None) => true,
    }
}
fn match_reaction(message: &Message, target: &str) -> bool {
    match_wire(message, target)
        || message
            .aliases
            .iter()
            .any(|v| v.strip_prefix("origin:") == Some(target))
        // Only room messages carry this alias, so it cannot match in a direct chat.
        || message
            .aliases
            .iter()
            .any(|v| v.strip_prefix("room-archive:") == Some(target))
}
/// Who a reaction set belongs to. Our own reactions are one set per message; in a room every
/// other occupant has a set of their own, instead of sharing (and overwriting) a single "peer" set.
fn reactor(event: &Message) -> String {
    match &event.legacy_room_sender {
        Some(sender) if !event.own => sender.author.clone(),
        _ => String::new(),
    }
}
#[derive(Clone, Debug)]
pub struct Event {
    pub row: i64,
    pub message: Message,
    pub failed: bool,
    pub resolved: Option<String>,
}
pub struct Projection {
    pub messages: Vec<Message>,
    pub events: Vec<Event>,
}
pub fn project(
    mut bases: Vec<Message>,
    mut events: Vec<Event>,
    owner: &str,
    peer: &str,
) -> Projection {
    for base in &mut bases {
        base.hydrate_compatibility();
    }
    for event in &mut events {
        event.message.hydrate_compatibility();
    }
    events.sort_by(|a, b| {
        a.message
            .timestamp
            .cmp(&b.message.timestamp)
            .then(a.row.cmp(&b.row))
    });
    let mut floors: BTreeMap<String, crate::encryption_policy::Mode> =
        bases.iter().map(|m| (m.id.clone(), m.mode())).collect();
    let mut rendered: BTreeMap<String, Message> =
        bases.iter().cloned().map(|m| (m.id.clone(), m)).collect();
    for event in &mut events {
        event.resolved = None;
        if event.failed {
            continue;
        }
        let m = &event.message;
        let Some(Action::Correct { target }) = &m.action else {
            continue;
        };
        let candidates: Vec<_> = bases
            .iter()
            .filter(|base| same_action_author(base, m, owner, peer) && match_wire(base, target) && !base.unavailable)
            .collect();
        if candidates.len() != 1 {
            continue;
        }
        let base = candidates[0];
        // Caption edits need an unchanged attachment identity; text replacement is insufficient.
        if base.attachment.is_some() || m.attachment.is_some() {
            continue;
        }
        let floor = floors[&base.id];
        if floor.encrypted() && !m.encrypted
            || matches!(floor, crate::encryption_policy::Mode::Omemo2 | crate::encryption_policy::Mode::Pq)
                && m.mode() == crate::encryption_policy::Mode::Legacy {
            continue;
        }
        match (&base.poll, &m.poll) {
            (Some(original), Some(edit))
                if edit.closed
                    && original.same_definition(edit)
                    && base.poll_source() == m.poll_source() => {}
            (None, None)
                if base.poll_source() != crate::polls::Source::Structured
                    && m.poll_source() != crate::polls::Source::Structured => {}
            _ => continue,
        }
        event.resolved = Some(base.id.clone());
        if base.retracted {
            continue;
        }
        floors.insert(base.id.clone(), m.mode());
        let value = rendered.get_mut(&base.id).unwrap();
        if !value.edited {
            value.edit_history.push(value.content_text());
        }
        if m.poll.as_ref().is_some_and(|poll| poll.closed) && value.poll_closed_at.is_empty() {
            value.poll_closed_at = if base.poll.as_ref().is_some_and(|poll| poll.closed) {
                base.timestamp.clone()
            } else {
                m.timestamp.clone()
            };
        }
        value.poll = m.poll.clone();
        value.poll_source = m.poll_source;
        value.text = m.text.clone();
        value.formatting = m.formatting.clone();
        value.preview_spoilers = m.preview_spoilers.clone();
        value.inline_emoji = m.inline_emoji.clone();
        value.link_metadata = m.link_metadata.clone();
        value.forwarded = m.forwarded.clone();
        value.unsupported_attachment = m.unsupported_attachment;
        value.reply = m.reply.clone();
        value.reply_id = m.reply_id.clone();
        value.reply_to = m.reply_to.clone();
        value.encrypted = m.encrypted;
        value.encryption_mode = Some(m.mode());
        value.fingerprint = m.fingerprint.clone();
        value.edited = true;
        value.edit_history.push(m.content_text());
    }
    for event in &mut events {
        if event.failed {
            continue;
        }
        let m = &event.message;
        let Some(Action::Retract { target, legacy }) = &m.action else {
            continue;
        };
        let candidates: Vec<_> = bases
            .iter()
            .filter(|base| {
                same_action_author(base, m, owner, peer)
                    && !base.unavailable
                    && if *legacy {
                        base.aliases
                            .iter()
                            .any(|v| v.strip_prefix("origin:") == Some(target))
                    } else {
                        match_wire(base, target)
                            || m.legacy_room_sender.is_some()
                                && base.aliases.iter().any(|alias| alias.strip_prefix("room-archive:") == Some(target))
                    }
            })
            .collect();
        if candidates.len() != 1 {
            continue;
        }
        let base = candidates[0];
        let public_legacy_room = !m.encrypted && m.legacy_room_sender.is_some()
            && base.mode() == crate::encryption_policy::Mode::Legacy;
        if base.encrypted && !public_legacy_room && (base.mode() != m.mode() || m.fingerprint.is_empty()) {
            continue;
        }
        event.resolved = Some(base.id.clone());
        let value = rendered.get_mut(&base.id).unwrap();
        value.retracted = true;
    }
    let mut vote_latest: BTreeMap<(String, bool), (bool, BTreeSet<String>)> = BTreeMap::new();
    let mut latest: BTreeMap<(String, bool, String), (String, bool, BTreeSet<String>, i64)> =
        BTreeMap::new();
    let correction_refs: Vec<_> = events
        .iter()
        .filter_map(|e| {
            e.resolved
                .as_ref()
                .filter(|_| matches!(e.message.action, Some(Action::Correct { .. })))
                .map(|id| (e.message.clone(), id.clone()))
        })
        .collect();
    for event in &mut events {
        if event.failed {
            continue;
        }
        let m = &event.message;
        let Some(Action::React { target, emojis }) = &m.action else {
            continue;
        };
        let mut candidates: BTreeSet<_> = bases
            .iter()
            .filter(|base| !base.unavailable && match_reaction(base, target))
            .map(|base| base.id.clone())
            .collect();
        for (correction, id) in &correction_refs {
            if match_reaction(correction, target) {
                candidates.insert(id.clone());
            }
        }
        if candidates.len() != 1 {
            continue;
        }
        let id = candidates.pop_first().unwrap();
        event.resolved = Some(id.clone());
        let key = (id, m.own, reactor(m));
        if latest.get(&key).is_some_and(|v| v.1 && !m.encrypted) {
            continue;
        }
        let known: BTreeSet<String> = emojis.iter().filter_map(|e| canonical_emoji(e)).collect();
        let value = rendered.get(&key.0).unwrap();
        let original = bases.iter().find(|m| m.id == key.0).unwrap();
        let cutoff = if value.poll.as_ref().is_some_and(|p| p.closed) {
            if value.poll_closed_at.is_empty() {
                &original.timestamp
            } else {
                &value.poll_closed_at
            }
        } else {
            "~"
        };
        if value.poll.is_some()
            && m.timestamp.as_str() <= cutoff
            && (!original.encrypted || m.encrypted)
            && !vote_latest.get(&(key.0.clone(), key.1)).is_some_and(|v| v.0 && !m.encrypted)
        {
            vote_latest.insert((key.0.clone(), key.1), (m.encrypted, known.clone()));
        }
        latest.insert(
            key,
            (
                if m.own { owner } else { peer }.into(),
                m.encrypted,
                known,
                event.row,
            ),
        );
    }
    for value in rendered.values_mut() {
        value.reactions.clear();
        value.my_reactions.clear();
        if value.retracted {
            scrub(value);
            continue;
        }
        let mut counts: BTreeMap<String, u32> = BTreeMap::new();
        for ((id, own, _), (_, _, emojis, _)) in &latest {
            if id == &value.id {
                for emoji in emojis {
                    *counts.entry(emoji.clone()).or_default() += 1;
                }
                if *own {
                    value.my_reactions = emojis.clone();
                }
            }
        }
        if let Some(poll) = &value.poll {
            let sets = vote_latest
                .iter()
                .filter(|((id, _), _)| id == &value.id)
                .map(|((_, own), (_, emojis))| (*own, emojis.clone()))
                .collect();
            value.poll_tally = Some(poll.tally(&sets, owner, peer));
        }
        value.reactions = counts
            .into_iter()
            .map(|(e, n)| format!("{e} {n}"))
            .collect();
    }
    let mut output: Vec<_> = rendered.into_values().collect();
    for event in &events {
        if !event.failed
            && event.resolved.is_none()
            && matches!(event.message.action, Some(Action::Correct { .. }))
        {
            let mut visible = event.message.clone();
            if visible.poll.is_some() {
                visible.text = visible.content_text();
                visible.poll = None;
                visible.poll_source = crate::polls::Source::Text;
                visible.poll_tally = None;
                visible.kind = "text".into();
            }
            output.push(visible);
        }
    }
    output.sort_by(|a, b| a.timestamp.cmp(&b.timestamp).then(a.id.cmp(&b.id)));
    Projection {
        messages: output,
        events,
    }
}
pub fn scrub(message: &mut Message) {
    message.attachment = None;
    message.link_metadata = None;
    message.forwarded = None;
    message.unsupported_attachment = false;
    message.retracted = true;
    message.text.clear();
    message.poll = None;
    message.poll_source = crate::polls::Source::Text;
    message.poll_tally = None;
    message.poll_closed_at.clear();
    message.ciphertext.clear();
    message.reply.clear();
    message.reply_id.clear();
    message.reply_to.clear();
    message.reactions.clear();
    message.my_reactions.clear();
    message.edit_history.clear();
    message.unread = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse_xml(content: &str) -> Result<Option<Action>, ()> {
        parse(
            &format!("<message xmlns='jabber:client'>{content}</message>")
                .parse::<Element>()
                .unwrap(),
        )
    }
    /// In a room each occupant has a reaction set of their own, and reactions name the room's
    /// stanza-id. Occupants used to share one "peer" set, so the last reaction replaced the others.
    #[test]
    fn room_reactions_count_each_occupant_once_by_stanza_id() {
        const ROOM: &str = "room@conference.example.invalid";
        const OWNER: &str = "owner@example.invalid";
        let base = Message {
            id: "base".into(),
            wire_id: "wire-1".into(),
            aliases: vec!["wire:wire-1".into(), "room-archive:server-1".into()],
            sender: format!("{ROOM}/alice"),
            text: "hello".into(),
            ..Default::default()
        };
        assert_eq!(reaction_reference(&base).as_deref(), Some("server-1"));
        let react = |id: &str, nick: &str, author: &str, own: bool, emoji: &str, row: i64| Event {
            row,
            failed: false,
            resolved: None,
            message: Message {
                id: id.into(),
                wire_id: id.into(),
                sender: format!("{ROOM}/{nick}"),
                own,
                timestamp: "2026-12-06T10:00:00Z".into(),
                legacy_room_sender: Some(crate::rooms::members::RoomSender {
                    room: ROOM.into(),
                    occupant: format!("{ROOM}/{nick}"),
                    author: author.into(),
                }),
                action: Some(Action::React {
                    target: "server-1".into(),
                    emojis: [emoji.to_owned()].into(),
                }),
                ..Default::default()
            },
        };
        let events = vec![
            react("r1", "bob", "bob@example.invalid", false, "\u{1f44d}", 1),
            react("r2", "carol", "carol@example.invalid", false, "\u{1f44d}", 2),
            react("r3", "me", OWNER, true, "\u{1f44d}", 3),
            // Bob changes his mind: only his own set is replaced.
            react("r4", "bob", "bob@example.invalid", false, "\u{2764}", 4),
        ];
        let projection = project(vec![base], events, OWNER, ROOM);
        let message = &projection.messages[0];
        assert_eq!(message.reactions.len(), 2, "{:?}", message.reactions);
        assert!(message.reactions.contains(&"\u{1f44d} 2".to_owned()), "carol and I: {:?}", message.reactions);
        let heart = canonical_emoji("\u{2764}").unwrap();
        assert!(message.reactions.contains(&format!("{heart} 1")), "bob: {:?}", message.reactions);
        assert!(message.my_reactions.contains("\u{1f44d}"));
        assert!(projection.events.iter().all(|event| event.resolved.is_some()), "every reaction resolves");
    }
    #[test]
    fn legacy_public_reactions_and_author_scoped_cross_device_retractions() {
        use crate::{
            encryption_policy::Mode,
            model::{Account, Chat},
            storage::Store,
        };
        let owner = "owner@example.org";
        let peer = "peer@example.org";
        let db = Store::open(true).unwrap();
        db.save_account(&Account {
            jid: owner.into(),
            host: String::new(),
            port: 5222,
            direct_tls: false,
        })
        .unwrap();
        let mut original = Message {
            id: "original".into(),
            wire_id: "original-wire".into(),
            aliases: vec!["wire:original-wire".into()],
            sender: format!("{owner}/phone"),
            own: true,
            text: "own message from another device".into(),
            ..Default::default()
        };
        original.set_encryption(Mode::Legacy, "phone-identity".into());
        db.save_chat_message(
            owner,
            &Chat {
                jid: peer.into(),
                ..Default::default()
            },
            Some(&original),
        )
        .unwrap();

        // Mobile treats outer Legacy reaction metadata as public even without decryption.
        let outer: Element = format!("<message xmlns='jabber:client' type='chat' from='{peer}/mobile' to='{owner}' id='reaction'><body>Encrypted fallback</body><encrypted xmlns='eu.siacs.conversations.axolotl'><payload>opaque</payload></encrypted><reactions xmlns='urn:xmpp:reactions:0' id='original-wire'><reaction>👍</reaction></reactions></message>").parse().unwrap();
        let clear = public_legacy_content(&outer).unwrap().unwrap();
        let (_, reaction, _) = crate::protocol::normalize(&clear, owner, None).unwrap();
        assert!(!reaction.encrypted);
        assert!(reaction.text.is_empty());
        db.record_action(owner, peer, &reaction, "received")
            .unwrap();
        db.reconcile_actions(owner, peer).unwrap();
        assert_eq!(
            db.message(owner, peer, "original").unwrap().reactions,
            vec!["👍 1"]
        );
        let sent = crate::protocol::outgoing(peer, &reaction, "");
        assert!(
            sent.get_child("encrypted", crate::crypto::legacy::NS)
                .is_none()
        );
        assert_eq!(parse(&sent).unwrap(), reaction.action);
        let mixed: Element = format!("<message xmlns='jabber:client' type='chat' from='{peer}' to='{owner}'><encrypted xmlns='eu.siacs.conversations.axolotl'/><reactions xmlns='urn:xmpp:reactions:0' id='original-wire'/><retract xmlns='urn:xmpp:message-retract:1' id='original-wire'/></message>").parse().unwrap();
        assert!(public_legacy_content(&mixed).is_err());

        let mut deletion = Message {
            id: "cross-device-delete".into(),
            wire_id: "delete-wire".into(),
            aliases: vec!["wire:delete-wire".into()],
            sender: format!("{owner}/desktop"),
            own: true,
            action: Some(Action::Retract {
                target: "original-wire".into(),
                legacy: false,
            }),
            ..Default::default()
        };
        deletion.set_encryption(Mode::Legacy, "desktop-identity".into());
        let mut foreign = deletion.clone();
        foreign.sender = peer.into();
        assert!(db.record_action(owner, peer, &foreign, "received").is_err());
        foreign.own = false;
        foreign.id = "foreign-delete".into();
        foreign.wire_id = foreign.id.clone();
        foreign.aliases = vec!["wire:foreign-delete".into()];
        db.record_action(owner, peer, &foreign, "received").unwrap();
        db.reconcile_actions(owner, peer).unwrap();
        assert!(!db.message(owner, peer, "original").unwrap().retracted);
        let mut unsigned = deletion.clone();
        unsigned.fingerprint.clear();
        assert!(
            db.record_action(owner, peer, &unsigned, "received")
                .is_err()
        );
        db.record_action(owner, peer, &deletion, "received")
            .unwrap();
        db.reconcile_actions(owner, peer).unwrap();
        assert!(db.message(owner, peer, "original").unwrap().retracted);

        let key = format!("plain-reactions:{owner}\n{peer}");
        assert_eq!(db.pref(&key, "false"), "false");
        db.set_pref(&key, "true").unwrap();
        db.set_pref(
            "plain-reactions:another@example.org\npeer@example.org",
            "true",
        )
        .unwrap();
        db.forget(owner).unwrap();
        assert_eq!(db.pref(&key, "false"), "false");
        assert_eq!(
            db.pref(
                "plain-reactions:another@example.org\npeer@example.org",
                "false"
            ),
            "true"
        );
    }
    #[test]
    fn grammar_matches_mobile_controls() {
        assert_eq!(
            parse_xml("<body>new</body><replace xmlns='urn:xmpp:message-correct:0' id='a'/>"),
            Ok(Some(Action::Correct { target: "a".into() }))
        );
        assert_eq!(
            parse_xml(
                "<body>ordinary</body><replace xmlns='urn:xmpp:message-correct:0' id='a'/><replace xmlns='urn:xmpp:message-correct:0' id='b'/>"
            ),
            Ok(None)
        );
        assert!(parse_xml("<reactions xmlns='urn:xmpp:reactions:0' id='a'><reaction>👍</reaction><reaction>👍</reaction></reactions>").is_ok());
        assert!(parse_xml("<reactions xmlns='urn:xmpp:reactions:0' id='a'/>").is_ok());
        assert!(
            parse_xml(
                "<body>unmarked fallback</body><reactions xmlns='urn:xmpp:reactions:0' id='a'/>"
            )
            .is_err()
        );
        assert!(parse_xml("<body>😀 hi</body><reactions xmlns='urn:xmpp:reactions:0' id='a'/><fallback xmlns='urn:xmpp:fallback:0' for='urn:xmpp:reactions:0'><body start='0' end='4'/></fallback>").is_ok());
        assert!(parse_xml("<reactions xmlns='urn:xmpp:reactions:0' id='a'><reaction>two words</reaction></reactions>").is_err());
        assert!(
            parse_xml("<retract xmlns='urn:xmpp:message-retract:1' id='a'><body/></retract>")
                .is_err()
        );
        assert!(parse_xml("<retract xmlns='urn:xmpp:message-retract:1' id='a'/><apply-to xmlns='urn:xmpp:fasten:0' id='a'><retract xmlns='urn:xmpp:message-retract:0'/></apply-to>").is_err());
        assert_eq!(canonical_emoji("❤"), Some("❤️".into()));
        assert_eq!(canonical_emoji("👍🏽"), Some("👍🏽".into()));
        assert_eq!(canonical_emoji("hello"), None);
        assert_eq!(
            parse_xml(
                "<body>ordinary</body><replace xmlns='urn:xmpp:message-correct:0' id='a'> </replace>"
            ),
            Ok(None)
        );
    }
    #[test]
    fn outgoing_controls_roundtrip_without_exposing_reaction_body() {
        for action in [
            Action::Correct {
                target: "first".into(),
            },
            Action::React {
                target: "first".into(),
                emojis: ["❤️".into()].into(),
            },
            Action::Retract {
                target: "first".into(),
                legacy: false,
            },
            Action::Retract {
                target: "first".into(),
                legacy: true,
            },
        ] {
            let m = Message {
                action: Some(action.clone()),
                text: "new".into(),
                wire_id: "event".into(),
                ..Default::default()
            };
            let mut xml = crate::protocol::outgoing("b@example.org", &m, "");
            xml.set_attr(
                "".into(),
                "from".try_into().unwrap(),
                "a@example.org/device",
            );
            let (_, decoded, _) = crate::protocol::normalize(&xml, "b@example.org", None).unwrap();
            assert_eq!(decoded.action, Some(action.clone()));
            if matches!(action, Action::React { .. } | Action::Retract { .. }) {
                assert!(decoded.text.is_empty());
            }
        }
    }
}
