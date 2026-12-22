//! Membership and sending permissions come from the room's XEP-0045 self presence.
use super::*;
use crate::{encryption_policy::Mode, model::Message};
use chrono::{DateTime, Local, SecondsFormat, Utc};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

const MUC: &str = "http://jabber.org/protocol/muc";
const USER: &str = "http://jabber.org/protocol/muc#user";
const SID: &str = "urn:xmpp:sid:0";
const DELAY: &str = "urn:xmpp:delay";
const STANZAS: &str = "urn:ietf:params:xml:ns:xmpp-stanzas";

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Presence {
    pub jid: String,
    pub joined: bool,
    pub can_send: bool,
    pub detail: String,
}
#[derive(Debug)]
enum Membership {
    Joining {
        occupant: Jid,
        started: Instant,
    },
    Joined {
        occupant: Jid,
        can_send: bool,
        locked: bool,
        created: bool,
        owner: bool,
    },
    Failed(String),
}
pub struct Rooms {
    owner: String,
    bookmarks: BTreeMap<String, Bookmark>,
    server_bookmarks: BTreeMap<String, Bookmark>,
    membership: BTreeMap<String, Membership>,
    stable_ids: BTreeSet<String>,
    identities: members::Registry,
    choices: BTreeMap<String, LocalBookmark>,
    join_ids: BTreeMap<String, u64>,
    join_serial: u64,
}

impl Rooms {
    pub fn member_removal_targets(&self, room: &str, address: &str) -> Result<Vec<members::Participant>> {
        if !self.is_joined(room) {return Err(Error::NotJoined);}
        let address=bare(address)?;
        if address==self.owner {return Err(Error::Forbidden);}
        self.identities.member_removal_targets(room,&address)
    }
    pub fn kick_target(&self, room: &str, selected: &members::Participant) -> Result<members::Participant> {
        if !self.is_joined(room) { return Err(Error::NotJoined); }
        self.identities.kick_target(room, selected)
    }
}
pub(super) fn occupant(room: &str, nick: &str) -> Result<Jid> {
    if nick.is_empty() || nick.len() > 1023 {
        return Err(Error::Invalid);
    }
    let jid: Jid = format!("{room}/{nick}")
        .parse()
        .map_err(|_| Error::Invalid)?;
    if jid.to_bare().as_str() != room || jid.resource().is_none() {
        return Err(Error::Invalid);
    }
    Ok(jid)
}
fn code(user: &Element, code: &str) -> bool {
    user.children()
        .any(|status| status.is("status", USER) && status.attr("code") == Some(code))
}
fn error_detail(stanza: &Element) -> &'static str {
    let error = stanza.get_child("error", CLIENT);
    let has = |name| error.is_some_and(|e| e.get_child(name, STANZAS).is_some());
    if has("not-authorized") {
        "The room requires a valid password"
    } else if has("registration-required") {
        "This room is members only"
    } else if has("forbidden") {
        "You are not allowed to join this room"
    } else if has("conflict") {
        "This room nickname is already in use"
    } else if has("item-not-found") || has("gone") {
        "The room could not be found"
    } else if has("service-unavailable") {
        "The room is full or unavailable"
    } else {
        "Could not join this room"
    }
}
fn left_detail(user: &Element) -> &'static str {
    if code(user, "301") {
        "You were banned from this room"
    } else if code(user, "307") {
        "You were removed from this room"
    } else if code(user, "321") || code(user, "322") {
        "Room membership is no longer available"
    } else if code(user, "332") {
        "The room service shut down"
    } else {
        "Room is disconnected"
    }
}
impl Rooms {
    pub fn new(owner: String) -> Self {
        Self {
            owner,
            bookmarks: BTreeMap::new(),
            server_bookmarks: BTreeMap::new(),
            membership: BTreeMap::new(),
            stable_ids: BTreeSet::new(),
            identities: members::Registry::default(),
            choices: BTreeMap::new(),
            join_ids: BTreeMap::new(),
            join_serial: 0,
        }
    }
    /// Refresh bookmark metadata without discarding current verified membership.
    pub fn import(&mut self, bookmarks: Vec<Bookmark>) -> Vec<BookmarkInfo> {
        self.server_bookmarks = bookmarks
            .into_iter()
            .map(|entry| (entry.info().jid.clone(), entry))
            .collect();
        self.apply_choices(false);
        self.bookmarks
            .values()
            .map(|entry| entry.info().clone())
            .collect()
    }
    pub fn update_choices(&mut self, choices: Vec<LocalBookmark>) {
        self.choices = choices
            .into_iter()
            .filter(|entry| bare(&entry.info.jid).is_ok())
            .take(1024)
            .map(|entry| (entry.info.jid.clone(), entry))
            .collect();
        self.apply_choices(false);
    }
    pub fn cached_choices(&mut self) -> Vec<BookmarkInfo> {
        self.apply_choices(true);
        self.bookmarks
            .values()
            .map(|entry| entry.info().clone())
            .collect()
    }
    fn apply_choices(&mut self, offline: bool) {
        self.bookmarks = self.server_bookmarks.clone();
        for (room, choice) in &self.choices {
            if !choice.dirty && !offline {
                continue;
            }
            let password = self
                .bookmarks
                .get(room)
                .and_then(Bookmark::password)
                .map(|value| zeroize::Zeroizing::new(value.into()));
            if let Ok(entry) = Bookmark::new(choice.info.clone(), password) {
                self.bookmarks.insert(room.clone(), entry);
            }
        }
    }
    pub fn preferred_nick(&self, room: &str) -> String {
        self.bookmarks
            .get(room)
            .and_then(|entry| entry.info().nick.clone())
            .unwrap_or_else(|| {
                self.owner
                    .split_once('@')
                    .map(|(name, _)| name.to_string())
                    .unwrap_or_default()
            })
    }
    pub fn imported_password(&self, room: &str) -> Option<manage::Password> {
        self.bookmarks
            .get(room)
            .and_then(Bookmark::password)
            .map(|value| manage::Password(zeroize::Zeroizing::new(value.into())))
    }
    pub fn known(&self, jid: &str) -> bool {
        self.bookmarks.contains_key(jid) || self.membership.contains_key(jid)
    }
    pub fn autojoin(&self) -> Vec<String> {
        self.bookmarks
            .values()
            .filter(|entry| {
                entry.info().autojoin && !self.membership.contains_key(&entry.info().jid)
            })
            .map(|entry| entry.info().jid.clone())
            .collect()
    }
    #[cfg(test)]
    pub fn join(&mut self, jid: &str, nick: Option<&str>) -> Result<Element> {
        self.join_with(jid, nick, None, 30)
    }
    pub fn join_with(
        &mut self,
        jid: &str,
        nick: Option<&str>,
        password: Option<&str>,
        history: u32,
    ) -> Result<Element> {
        let jid = bare(jid)?;
        match self.membership.get(&jid) {
            Some(Membership::Joining { .. }) => return Err(Error::Joining),
            Some(Membership::Joined { .. }) => return Err(Error::AlreadyJoined),
            _ => {}
        }
        let bookmark = self.bookmarks.get(&jid);
        let nick = nick
            .filter(|nick| !nick.is_empty())
            .or_else(|| bookmark.and_then(|entry| entry.info().nick.as_deref()))
            .or_else(|| self.owner.split_once('@').map(|(local, _)| local))
            .ok_or(Error::Invalid)?;
        let occupant = occupant(&jid, nick)?;
        let mut join = el("x", MUC);
        join.append_child(attr(
            el("history", MUC),
            "maxstanzas",
            history.min(50).to_string(),
        ));
        if let Some(password) = password.or_else(|| bookmark.and_then(Bookmark::password)) {
            if password.encode_utf16().count() > 4096 {
                return Err(Error::Invalid);
            }
            join.append_child(Element::builder("password", MUC).append(password).build());
        }
        let mut stanza = attr(el("presence", CLIENT), "to", occupant.to_string());
        stanza.append_child(join);
        self.identities.reset(&jid);
        self.join_serial = self.join_serial.wrapping_add(1);
        self.join_ids.insert(jid.clone(), self.join_serial);
        self.membership.insert(
            jid,
            Membership::Joining {
                occupant,
                started: Instant::now(),
            },
        );
        Ok(stanza)
    }
    pub fn disconnect(&mut self) {
        self.membership.clear();
        self.stable_ids.clear();
        self.identities.clear();
        self.join_ids.clear();
    }

    pub fn enable_stable_ids(&mut self, room: String) {
        if self.known(&room) {
            self.stable_ids.insert(room);
        }
    }
    /// The room's service discovery advertised XEP-0317, so the hats in its presence are its own.
    pub fn enable_hats(&mut self, room: String) {
        if self.known(&room) {
            self.identities.set_hats(&room, true);
        }
    }
    pub fn status(&self, jid: &str) -> Presence {
        let (joined, can_send, detail) = match self.membership.get(jid) {
            Some(Membership::Joined { locked: true, .. }) => {
                (true, false, "Room requires configuration")
            }
            Some(Membership::Joined { can_send: true, .. }) => (true, true, "Joined"),
            Some(Membership::Joined {
                can_send: false, ..
            }) => (true, false, "Joined · read only"),
            Some(Membership::Joining { .. }) => (false, false, "Joining…"),
            Some(Membership::Failed(detail)) => (false, false, detail.as_str()),
            None => (false, false, "Not joined"),
        };
        Presence {
            jid: jid.into(),
            joined,
            can_send,
            detail: detail.into(),
        }
    }
    pub fn join_failed(&mut self, jid: &str, error: &Error) -> Presence {
        if !self.is_joined(jid)
            && !matches!(self.membership.get(jid), Some(Membership::Failed(_)) if error == &Error::Forbidden)
        {
            self.identities.remove(jid);
            self.membership
                .insert(jid.into(), Membership::Failed(error.to_string()));
        }
        let mut presence = self.status(jid);
        if presence.joined {
            presence.detail = error.to_string();
        }
        presence
    }
    pub fn expire(&mut self) -> Vec<Presence> {
        let expired: Vec<_> = self.membership.iter().filter_map(|(jid, membership)| {
            matches!(membership, Membership::Joining { started, .. } if started.elapsed() >= Duration::from_secs(20)).then_some(jid.clone())
        }).collect();
        expired
            .into_iter()
            .map(|jid| {
                self.identities.remove(&jid);
                self.membership.insert(
                    jid.clone(),
                    Membership::Failed("The room did not confirm your join".into()),
                );
                self.status(&jid)
            })
            .collect()
    }
    pub fn presence(&mut self, xml: &Element) -> Option<Presence> {
        if !xml.is("presence", CLIENT) || !addressed_to(xml, &self.owner) {
            return None;
        }
        let address = xml.attr("from")?.parse::<Jid>().ok()?;
        let jid = address.to_bare().as_str().to_owned();
        let previous = self.membership.get(&jid)?;
        if xml.attr("type") == Some("error") {
            if matches!(previous, Membership::Joining { occupant, .. } if address == *occupant || address.resource().is_none())
            {
                self.identities.remove(&jid);
                self.membership
                    .insert(jid.clone(), Membership::Failed(error_detail(xml).into()));
                return Some(self.status(&jid));
            }
            return None;
        }
        bounded(xml).ok()?;
        let user = child(xml, "x", USER).ok().flatten()?;
        if address.resource().is_none()
            || matches!(previous, Membership::Failed(_))
            || !matches!(xml.attr("type"), None | Some("available" | "unavailable"))
            || xml.get_child("delay", DELAY).is_some()
            || xml.get_child("x", "jabber:x:delay").is_some()
        {
            return None;
        }
        if !code(user, "110") {
            self.identities
                .presence(&jid, &address.to_string(), xml, user);
            return None;
        }
        let item = user_item(user).ok()?;
        if item
            .and_then(|value| value.attr("jid"))
            .is_some_and(|real| {
                real.parse::<Jid>()
                    .ok()
                    .is_none_or(|jid| jid.to_bare().as_str() != self.owner)
            })
        {
            return None;
        }
        let (expected, locked, created) = match previous {
            Membership::Joining { occupant, .. } => {
                (address == *occupant || code(user, "210"), false, false)
            }
            Membership::Joined {
                occupant,
                locked,
                created,
                ..
            } => (address == *occupant, *locked, *created),
            Membership::Failed(_) => return None,
        };
        if !expected {
            return None;
        }
        self.identities
            .presence(&jid, &address.to_string(), xml, user);
        match xml.attr("type") {
            Some("unavailable") => {
                let replacement = if code(user, "303") {
                    item.and_then(|value| value.attr("nick"))
                        .and_then(|nick| occupant(&jid, nick).ok())
                } else {
                    None
                };
                let next = if let Some(occupant) = replacement {
                    self.join_serial = self.join_serial.wrapping_add(1);
                    self.join_ids.insert(jid.clone(), self.join_serial);
                    Membership::Joining {
                        occupant,
                        started: Instant::now(),
                    }
                } else {
                    Membership::Failed(left_detail(user).into())
                };
                if matches!(next, Membership::Failed(_)) {
                    self.identities.remove(&jid);
                }
                self.membership.insert(jid.clone(), next);
            }
            None | Some("available") => {
                let role = item?.attr("role")?;
                if !matches!(role, "moderator" | "participant" | "visitor") {
                    return None;
                }
                self.membership.insert(
                    jid.clone(),
                    Membership::Joined {
                        occupant: address,
                        can_send: matches!(role, "moderator" | "participant"),
                        locked: locked || code(user, "201"),
                        created: created || code(user, "201"),
                        owner: item?.attr("affiliation") == Some("owner"),
                    },
                );
            }
            _ => return None,
        }
        Some(self.status(&jid))
    }
    pub fn take_roster_changes(&mut self) -> Vec<(String, Vec<members::Participant>)> {
        self.identities.take_roster_changes()
    }
    pub fn is_joined(&self, jid: &str) -> bool {
        matches!(self.membership.get(jid), Some(Membership::Joined { .. }))
    }
    pub fn joining(&self, room: &str) -> bool {
        matches!(self.membership.get(room), Some(Membership::Joining { .. }))
    }
    pub fn join_id(&self, room: &str) -> Option<u64> {
        self.join_ids.get(room).copied()
    }
    pub fn join_receipt(&self, room: &str) -> Option<manage::JoinReceipt> {
        let Membership::Joined {
            occupant,
            created,
            owner,
            ..
        } = self.membership.get(room)?
        else {
            return None;
        };
        Some(manage::JoinReceipt {
            room: room.into(),
            nick: occupant.resource()?.as_str().into(),
            id: self.join_id(room)?,
            created: *created,
            owner: *owner,
        })
    }
    pub fn configured(&mut self, room: &str, id: u64) -> Result<()> {
        if self.join_id(room) != Some(id) {
            return Err(Error::Cancelled);
        }
        let Some(Membership::Joined {
            locked,
            created,
            owner,
            ..
        }) = self.membership.get_mut(room)
        else {
            return Err(Error::NotJoined);
        };
        if !*created || !*owner {
            return Err(Error::Forbidden);
        }
        *locked = false;
        Ok(())
    }
    pub fn leave(&mut self, room: &str) -> Result<Element> {
        let room = bare(room)?;
        let address = match self.membership.get(&room) {
            Some(Membership::Joining { occupant, .. } | Membership::Joined { occupant, .. }) => {
                occupant.clone()
            }
            _ => return Err(Error::NotJoined),
        };
        self.membership.remove(&room);
        self.identities.remove(&room);
        self.join_ids.remove(&room);
        self.stable_ids.remove(&room);
        Ok(attr(
            attr(el("presence", CLIENT), "to", address.to_string()),
            "type",
            "unavailable",
        ))
    }

    pub fn begin_member_refresh(&mut self, room: &str) -> Option<u64> {
        if !self.status(room).can_send {
            return None;
        }
        self.identities.begin(room)
    }
    pub fn member_refresh_finished(
        &mut self,
        room: &str,
        revision: u64,
        result: Result<members::MemberSnapshot>,
    ) {
        self.identities.finish(room, revision, result);
    }
    pub fn recipients(&self, room: &str) -> Result<members::RoomRecipients> {
        if !self.is_joined(room) {
            return Err(Error::NotJoined);
        }
        if !self.status(room).can_send {
            return Err(Error::Forbidden);
        }
        self.identities.recipients(room, &self.owner)
    }
    pub fn recipient_revision(&self, room: &str) -> Result<u64> {
        if !self.is_joined(room) {
            return Err(Error::NotJoined);
        }
        if !self.status(room).can_send {
            return Err(Error::Forbidden);
        }
        self.identities
            .revision(room)
            .ok_or(Error::RecipientsUnavailable)
    }
    pub fn install_recipients(
        &mut self,
        room: &str,
        revision: u64,
        snapshot: members::MemberSnapshot,
    ) -> Result<members::RoomRecipients> {
        if self.recipient_revision(room)? != revision {
            return Err(Error::RecipientsUnavailable);
        }
        self.identities.install(room, revision, snapshot)?;
        self.recipients(room)
    }
    /// Capture this before crypto waits; historical nicknames never use today's map.
    pub fn sender(&self, xml: &Element, archived: bool) -> Result<members::RoomSender> {
        if !xml.is("message", CLIENT)
            || xml.attr("type") != Some("groupchat")
            || !addressed_to(xml, &self.owner)
        {
            return Err(Error::Invalid);
        }
        bounded(xml)?;
        let address = xml
            .attr("from")
            .ok_or(Error::Invalid)?
            .parse::<Jid>()
            .map_err(|_| Error::Invalid)?;
        let room = address.to_bare().to_string();
        if address.resource().is_none() || !self.is_joined(&room) {
            return Err(Error::NotJoined);
        }
        let occupant = address.to_string();
        let marked = xml.get_child("delay", DELAY).is_some()
            || xml.get_child("x", "jabber:x:delay").is_some()
            || xml.get_child("forwarded", "urn:xmpp:forward:0").is_some()
            || xml.children().any(|child| {
                matches!(
                    child.ns().as_str(),
                    "urn:xmpp:carbons:2" | "urn:xmpp:mam:2" | "urn:xmpp:mam:1"
                )
            });
        // An occupant can write every marker and the muc#user item, so only the room's own
        // archive may name a real JID; a live marked message has an unknown author.
        if marked && !archived {
            return Err(Error::RecipientsUnavailable);
        }
        let author = if archived {
            let user = child(xml, "x", USER)?.ok_or(Error::Invalid)?;
            let item = user_item(user)?.ok_or(Error::Invalid)?;
            let real = item
                .attr("jid")
                .ok_or(Error::Invalid)?
                .parse::<Jid>()
                .map_err(|_| Error::Invalid)?;
            if real.node().is_none() {
                return Err(Error::Invalid);
            }
            real.to_bare().to_string()
        } else {
            self.identities
                .author(&room, &occupant)
                .ok_or(Error::RecipientsUnavailable)?
        };
        Ok(members::RoomSender {
            room,
            occupant,
            author,
        })
    }
    pub fn configuration_changed(&mut self, xml: &Element) {
        if !xml.is("message", CLIENT)
            || xml.attr("type") != Some("groupchat")
            || !addressed_to(xml, &self.owner)
            || xml.get_child("delay", DELAY).is_some()
            || xml.get_child("x", "jabber:x:delay").is_some()
            || xml.children().any(|child| {
                matches!(
                    child.ns().as_str(),
                    "urn:xmpp:forward:0"
                        | "urn:xmpp:carbons:2"
                        | "urn:xmpp:mam:2"
                        | "urn:xmpp:mam:1"
                )
            })
            || bounded(xml).is_err()
        {
            return;
        }
        let Some(room) = xml.attr("from").filter(|room| self.is_joined(room)) else {
            return;
        };
        if let Ok(Some(user)) = child(xml, "x", USER)
            && ["104", "172", "173"].iter().any(|value| code(user, value))
        {
            self.identities.invalidate(room);
        }
    }

    pub fn archived_message(
        &self,
        room: &str,
        archive: archive::ResultStanza<'_>,
    ) -> Option<Message> {
        let address = archive.xml.attr("from")?.parse::<Jid>().ok()?;
        if address.to_bare().as_str() != room || archive.xml.attr("to").is_some() {
            return None;
        }
        let (_, message, _) =
            self.decode_message(archive.xml, Some((archive.uid, archive.stamp)))?;
        Some(message)
    }

    /// Typing needs a joined room occupant, not an OMEMO real-JID disclosure.
    pub fn typing_sender(&self, xml: &Element) -> Option<(String, String)> {
        if xml.attr("type") != Some("groupchat") || !addressed_to(xml, &self.owner) {
            return None;
        }
        let sender = xml.attr("from")?.parse::<Jid>().ok()?;
        let room = sender.to_bare().to_string();
        let Membership::Joined { occupant, .. } = self.membership.get(&room)? else {
            return None;
        };
        (sender.resource().is_some() && sender != *occupant)
            .then(|| (room, sender.to_string()))
    }

    pub fn message(&self, xml: &Element) -> Option<(String, Message, bool)> {
        self.decode_message(xml, None)
    }

    fn decode_message(
        &self,
        xml: &Element,
        archive: Option<(&str, &str)>,
    ) -> Option<(String, Message, bool)> {
        if !xml.is("message", CLIENT)
            || xml.attr("type") != Some("groupchat")
            || !addressed_to(xml, &self.owner)
        {
            return None;
        }
        let address = xml.attr("from")?.parse::<Jid>().ok()?;
        let jid = address.to_bare().as_str().to_owned();
        let Membership::Joined { occupant, .. } = self.membership.get(&jid)? else {
            return None;
        };
        let nick = address.resource()?.as_str();
        bounded(xml).ok()?;
        let delay = child(xml, "delay", DELAY).ok()?;
        let historical =
            archive.is_some() || delay.is_some() || xml.get_child("x", "jabber:x:delay").is_some();
        // Only the archive's sanitized MUC user element can establish historical ownership.
        let own = if archive.is_some() {
            child(xml, "x", USER)
                .ok()?
                .and_then(|user| user_item(user).ok().flatten())
                .and_then(|item| item.attr("jid"))
                .and_then(|real| real.parse::<Jid>().ok())
                .is_some_and(|real| real.to_bare().as_str() == self.owner)
        } else {
            !historical && address == *occupant
        };
        let stamp = archive
            .map(|(_, stamp)| stamp)
            .or_else(|| delay.and_then(|delay| delay.attr("stamp")));
        let date = stamp
            .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
            .map(|date| date.with_timezone(&Utc))
            .unwrap_or_else(Utc::now);
        let unavailable = xml
            .children()
            .any(|child| child.name() == "encrypted" || child.is("encryption", "urn:xmpp:eme:0"));
        let action = if unavailable {
            None
        } else {
            crate::message_actions::parse(xml).ok()?.filter(|action| {
                matches!(
                    action,
                    crate::message_actions::Action::Retract { .. }
                        | crate::message_actions::Action::React { .. }
                )
            })
        };
        let room_sender = self.sender(xml, archive.is_some()).ok().or_else(|| {
            own.then(|| members::RoomSender {
                room: jid.clone(), occupant: address.to_string(), author: self.owner.clone(),
            })
        });
        if action.is_some() && room_sender.is_none() {
            return None;
        }
        let own = own || room_sender.as_ref().is_some_and(|sender| sender.author == self.owner);
        let text = if unavailable {
            "Encrypted room message · this encryption is unavailable on desktop".into()
        } else {
            match child(xml, "body", CLIENT).ok().flatten() {
                Some(body) if body.children().next().is_none() => body.text(),
                None => String::new(),
                _ => return None,
            }
        };
        let attachment = (!unavailable && action.is_none())
            .then(|| crate::file_share::Attachment::incoming(xml, &text, false))
            .flatten();
        if (text.trim().is_empty() && attachment.is_none() && action.is_none()) || text.len() > 256 * 1024 {
            return None;
        }
        let caption = attachment.as_ref().map(|file| file.caption(xml, &text));
        let (reply_id, mut reply_to, reply, text) = if unavailable {
            (String::new(), String::new(), String::new(), text)
        } else {
            crate::protocol::reply_content(xml, &text)
        };
        let text = caption.unwrap_or(text);
        if !reply_id.is_empty()
            && let Some(address) = xml
                .get_child("reply", "urn:xmpp:reply:0")
                .and_then(|reply| reply.attr("to"))
                .and_then(|to| to.parse::<Jid>().ok())
            && address.to_bare().as_str() == jid
        {
            reply_to = address.to_string();
        }
        let wire_id = xml
            .attr("id")
            .filter(|id| !id.is_empty() && id.len() <= 4096)
            .unwrap_or_default()
            .to_owned();
        let mut aliases = vec![];
        let uid = if let Some((uid, _)) = archive {
            Some(uid)
        } else if self.stable_ids.contains(&jid) {
            let mut ids = xml
                .children()
                .filter(|id| id.is("stanza-id", SID) && id.attr("by") == Some(&jid));
            let id = ids
                .next()
                .filter(|id| id.children().next().is_none() && id.text().is_empty());
            id.filter(|_| ids.next().is_none())
                .and_then(|id| id.attr("id"))
                .filter(|uid| archive::valid_uid(uid))
        } else {
            None
        };
        if let Some(uid) = uid {
            aliases.push(format!("room-archive:{uid}"));
        }
        if !wire_id.is_empty() {
            aliases.push(format!("wire:{wire_id}"));
        }
        {
            if let Some(id) = child(xml, "origin-id", SID)
                .ok()
                .flatten()
                .and_then(|root| root.attr("id"))
                .filter(|id| !id.is_empty() && id.len() <= 4096)
            {
                aliases.push(format!("origin:{id}"));
            }
        }
        let mut message = Message {
            kind: if attachment.is_some() { "file" } else { "text" }.into(),
            attachment,
            unsupported_attachment: xml
                .get_child("file-sharing", crate::file_share::NS)
                .is_some()
                || xml.get_child("x", crate::file_share::OOB).is_some(),
            text: if action.is_some() { String::new() } else { text },
            action,
            legacy_room_sender: room_sender,
            reply_id,
            reply_to,
            reply,
            wire_id,
            aliases,
            own,
            unavailable,
            sender: address.to_string(),
            author: if own { "You".into() } else { nick.into() },
            timestamp: date.to_rfc3339_opts(SecondsFormat::Micros, false),
            time: date.with_timezone(&Local).format("%H:%M").to_string(),
            delivery: "delivered".into(),
            ..Default::default()
        };
        message.hydrate_compatibility();
        message.inline_emoji = (!unavailable && message.attachment.is_none())
            .then(|| crate::packs::normalized_inline(xml, &message.text))
            .flatten();
        message.formatting = (!unavailable).then(|| crate::formatting::normalized(xml, &message.text)).flatten();
        message.link_metadata = (!unavailable && message.attachment.is_none() && message.action.is_none())
            .then(|| crate::link_metadata::parse(xml))
            .flatten();
        message.preview_spoilers = if unavailable {
            None
        } else {
            crate::spoilers::normalized(xml, &message.text)
        };
        if let Some(markup)=message.formatting.as_ref(){message.preview_spoilers=Some(markup.spoiler_context());}
        Some((jid, message, historical))
    }
    pub fn outgoing(&self, peer: &str, message: &Message, quote: &str) -> Result<Element> {
        let jid = bare(peer)?;
        if message.mode() != Mode::Plain {
            return Err(Error::Encryption);
        }
        match self.membership.get(&jid) {
            Some(Membership::Joined { locked: true, .. }) => return Err(Error::Locked),
            Some(Membership::Joined {
                can_send: false, ..
            }) => return Err(Error::Forbidden),
            Some(Membership::Joined { .. }) => {}
            _ => return Err(Error::NotJoined),
        }
        // A reaction is the one action a room carries: a public XEP-0444 `<reactions/>` that
        // names the room's stanza-id. It has no body, so empty text is expected for it.
        let reaction = matches!(message.action, Some(crate::message_actions::Action::React { .. }));
        if (message.text.trim().is_empty() && message.attachment.is_none() && !reaction)
            || message.text.len() > 256 * 1024
            || message.wire_id.is_empty()
            || message.wire_id.len() > 4096
            || message.unavailable
            || !matches!(message.kind.as_str(), "text" | "file")
            || message
                .attachment
                .as_ref()
                .is_some_and(|file| !file.valid_outgoing(false))
            || message.upload.is_some()
            || message.poll.is_some()
            || (message.action.is_some() && !reaction)
            || (reaction && (message.attachment.is_some() || !message.text.is_empty()))
            || message.forwarded.is_some()
            || (!message.reply_id.is_empty()
                && !crate::message_actions::valid_id(&message.reply_id))
        {
            return Err(Error::UnsupportedMessage);
        }
        let clear = crate::protocol::outgoing(&jid, message, quote);
        let mut root = Element::builder("message", CLIENT)
            .attr("type".try_into().unwrap(), "groupchat")
            .attr("to".try_into().unwrap(), &jid)
            .attr("id".try_into().unwrap(), &message.wire_id)
            .build();
        for child in clear
            .children()
            .filter(|child| !child.is("request", "urn:xmpp:receipts"))
        {
            root.append_child(child.clone());
        }
        Ok(root)
    }
}

#[cfg(test)]
mod retraction_tests {
    use super::*;
    use crate::{model::Account, message_actions::{self, Action, Event}, storage::Store};

    #[test]
    fn room_retractions_resolve_archive_ids_and_repair_cached_compatibility_notices() {
        const OWNER: &str = "owner@example.invalid";
        const ROOM: &str = "room@conference.example.invalid";
        let mut rooms = Rooms::new(OWNER.into());
        rooms.membership.insert(ROOM.into(), Membership::Joined {
            occupant: format!("{ROOM}/me").parse().unwrap(), can_send: true,
            locked: false, created: false, owner: false,
        });
        rooms.enable_stable_ids(ROOM.into());
        let xml: Element = format!("<message xmlns='jabber:client' type='groupchat' from='{ROOM}/me' to='{OWNER}' id='original-wire'><body>original</body><stanza-id xmlns='urn:xmpp:sid:0' by='{ROOM}' id='server-original'/><origin-id xmlns='urn:xmpp:sid:0' id='original-origin'/></message>").parse().unwrap();
        let (_,mut base,_) = rooms.message(&xml).unwrap();
        base.id = "original".into();
        base.set_encryption(Mode::Legacy, "trusted-original-key".into());
        let xml: Element = format!("<message xmlns='jabber:client' type='groupchat' from='{ROOM}/me' to='{OWNER}' id='control-wire'><body>A previous message was retracted.</body><retract xmlns='urn:xmpp:message-retract:1' id='server-original'/><fallback xmlns='urn:xmpp:fallback:0' for='urn:xmpp:message-retract:1'/><stanza-id xmlns='urn:xmpp:sid:0' by='{ROOM}' id='server-control'/></message>").parse().unwrap();
        let (_,mut control,_) = rooms.message(&xml).unwrap();
        control.id = "control".into();
        assert!(control.text.is_empty());
        assert!(matches!(&control.action,Some(Action::Retract{target,..}) if target=="server-original"));
        let db = Store::open(true).unwrap();
        db.save_account(&Account { jid: OWNER.into(), host: String::new(), port: 5222, direct_tls: false }).unwrap();
        let chat=crate::model::Chat { jid:ROOM.into(),group:true,..Default::default() };
        db.save_chat_message(OWNER,&chat,Some(&base)).unwrap();
        // Simulate history saved by the old room decoder, including its already indexed aliases.
        db.db.execute("DELETE FROM action_refs WHERE kind='room-archive'", []).unwrap();
        let mut notice=control.clone();notice.action=None;notice.legacy_room_sender=None;
        notice.text="A previous message was retracted.".into();db.save_chat_message(OWNER,&chat,Some(&notice)).unwrap();
        db.record_action(OWNER,ROOM,&control,"received").unwrap();
        db.reconcile_actions(OWNER,ROOM).unwrap();
        assert!(db.history(OWNER,ROOM,None,20).is_empty());
        assert!(db.message(OWNER,ROOM,"control").is_none());
        for mode in [Mode::Omemo2,Mode::Pq] {
            let mut protected=base.clone();protected.set_encryption(mode,"protected-key".into());
            let projected=message_actions::project(vec![protected],vec![Event {row:1,message:control.clone(),failed:false,resolved:None}],OWNER,ROOM);
            assert!(!projected.messages[0].retracted,"public metadata cannot remove authenticated SCE messages");
        }
        let mut other=base.clone();other.own=false;
        other.legacy_room_sender.as_mut().unwrap().author="friend@example.invalid".into();
        let mut spoof=control.clone();spoof.own=false;
        spoof.legacy_room_sender.as_mut().unwrap().author="different@example.invalid".into();
        let projected=message_actions::project(vec![other],vec![Event {row:1,message:spoof,failed:false,resolved:None}],OWNER,ROOM);
        assert!(!projected.messages[0].retracted,"one participant cannot retract another participant's message");
    }
}

#[cfg(test)]
mod hats_tests {
    use super::*;

    const OWNER: &str = "owner@example.invalid";
    const ROOM: &str = "room@conference.example.invalid";

    fn joined() -> Rooms {
        let mut rooms = Rooms::new(OWNER.into());
        rooms.membership.insert(ROOM.into(), Membership::Joined {
            occupant: format!("{ROOM}/me").parse().unwrap(),
            can_send: true,
            locked: false,
            created: false,
            owner: false,
        });
        rooms.identities.reset(ROOM);
        rooms
    }
    fn presence(rooms: &mut Rooms, nick: &str, extra: &str, own: bool) {
        let status = if own { "<status code='110'/>" } else { "" };
        let xml: Element = format!(
            "<presence xmlns='jabber:client' from='{ROOM}/{nick}' to='{OWNER}'>{extra}<x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='member' role='participant'/>{status}</x></presence>"
        )
        .parse()
        .unwrap();
        rooms.presence(&xml);
    }
    fn titles(rooms: &mut Rooms, nick: &str) -> Vec<String> {
        rooms
            .take_roster_changes()
            .pop()
            .and_then(|(_, people)| people.into_iter().find(|p| p.nick == nick))
            .map(|p| p.hats.into_iter().map(|h| h.title).collect())
            .unwrap_or_default()
    }

    #[test]
    fn hats_flow_from_presence_to_the_roster_only_for_a_room_that_advertised_them() {
        let hat = "<hats xmlns='urn:xmpp:hats:0'><hat title='Host' uri='urn:h' hue='200'/></hats>";
        let mut rooms = joined();
        presence(&mut rooms, "me", "", true);
        presence(&mut rooms, "amy", hat, false);
        assert!(titles(&mut rooms, "amy").is_empty());
        rooms.enable_hats(ROOM.into());
        assert_eq!(titles(&mut rooms, "amy"), ["Host"]);
        // The user's own hats are shown the same way.
        presence(&mut rooms, "me", hat, true);
        assert_eq!(titles(&mut rooms, "me"), ["Host"]);
    }

    #[test]
    fn a_room_the_client_is_not_in_cannot_switch_hats_on() {
        let mut rooms = Rooms::new(OWNER.into());
        rooms.enable_hats("stranger@conference.example.invalid".into());
        assert!(rooms.identities.take_roster_changes().is_empty());
        rooms.disconnect();
        // Leaving or disconnecting forgets the advertisement.
        let mut rooms = joined();
        rooms.enable_hats(ROOM.into());
        rooms.disconnect();
        rooms.membership.insert(ROOM.into(), Membership::Joined {
            occupant: format!("{ROOM}/me").parse().unwrap(),
            can_send: true,
            locked: false,
            created: false,
            owner: false,
        });
        rooms.identities.reset(ROOM);
        presence(&mut rooms, "me", "", true);
        presence(&mut rooms, "amy", "<hats xmlns='urn:xmpp:hats:0'><hat title='Host' uri='urn:h'/></hats>", false);
        assert!(titles(&mut rooms, "amy").is_empty());
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;

    const OWNER: &str = "owner@example.invalid";
    const ROOM: &str = "room@conference.example.invalid";

    fn joined() -> Rooms {
        let mut rooms = Rooms::new(OWNER.into());
        rooms.membership.insert(
            ROOM.into(),
            Membership::Joined {
                occupant: format!("{ROOM}/me").parse().unwrap(),
                can_send: true,
                locked: false,
                created: false,
                owner: false,
            },
        );
        rooms
    }
    fn plain(text: &str) -> Message {
        Message {
            wire_id: "wire-1".into(),
            kind: "text".into(),
            text: text.into(),
            own: true,
            encryption_mode: Some(Mode::Plain),
            ..Default::default()
        }
    }
    fn reaction(target: &str) -> Message {
        let mut message = plain("");
        message.action = Some(crate::message_actions::Action::React {
            target: target.into(),
            emojis: ["\u{1f44d}".to_owned()].into(),
        });
        message
    }

    /// A room carries plain text and a public XEP-0444 reaction that names the room's stanza-id.
    /// Reactions were once refused here, so reacting in a Legacy OMEMO room failed on every try even
    /// after public reactions were allowed.
    #[test]
    fn a_room_carries_a_public_reaction() {
        let rooms = joined();
        assert!(rooms.outgoing(ROOM, &plain("hello"), "").is_ok());
        let wire = rooms.outgoing(ROOM, &reaction("server-1"), "").unwrap();
        assert_eq!(wire.attr("type"), Some("groupchat"));
        assert_eq!(wire.attr("to"), Some(ROOM));
        let set = wire
            .get_child("reactions", crate::message_actions::REACTIONS)
            .expect("a reactions element");
        assert_eq!(set.attr("id"), Some("server-1"));
        assert_eq!(set.children().map(|c| c.text()).collect::<Vec<_>>(), ["\u{1f44d}"]);
        assert!(wire.get_child("body", CLIENT).is_none(), "a reaction has no body");
        assert!(wire.get_child("request", "urn:xmpp:receipts").is_none());
    }

    /// Other actions, and a reaction that also carries content or is encrypted, stay refused.
    #[test]
    fn a_room_still_refuses_other_actions() {
        let rooms = joined();
        let mut retract = plain("");
        retract.action = Some(crate::message_actions::Action::Retract { target: "server-1".into(), legacy: false });
        assert!(matches!(rooms.outgoing(ROOM, &retract, ""), Err(Error::UnsupportedMessage)));
        let mut correct = plain("edited");
        correct.action = Some(crate::message_actions::Action::Correct { target: "wire-0".into() });
        assert!(matches!(rooms.outgoing(ROOM, &correct, ""), Err(Error::UnsupportedMessage)));
        let mut with_text = reaction("server-1");
        with_text.text = "\u{1f44d}".into();
        assert!(matches!(rooms.outgoing(ROOM, &with_text, ""), Err(Error::UnsupportedMessage)));
        let mut secret = reaction("server-1");
        secret.set_encryption(Mode::Legacy, "fingerprint".into());
        assert!(matches!(rooms.outgoing(ROOM, &secret, ""), Err(Error::Encryption)));
    }
}

#[cfg(test)]
mod spoofing_tests {
    use super::*;

    const OWNER: &str = "owner@example.invalid";
    const ROOM: &str = "room@conference.example.invalid";
    const STAMP: &str = "<delay xmlns='urn:xmpp:delay' stamp='2026-01-01T00:00:00Z'/>";

    fn joined() -> Rooms {
        let mut rooms = Rooms::new(OWNER.into());
        rooms.membership.insert(ROOM.into(), Membership::Joined {
            occupant: format!("{ROOM}/me").parse().unwrap(),
            can_send: true,
            locked: false,
            created: false,
            owner: false,
        });
        rooms.identities.reset(ROOM);
        rooms
    }
    fn forged(real: &str, extra: &str, to: bool) -> Element {
        let to = if to { format!(" to='{OWNER}'") } else { String::new() };
        format!("<message xmlns='jabber:client' type='groupchat' from='{ROOM}/mallory'{to}><body>hi</body>{extra}<x xmlns='http://jabber.org/protocol/muc#user'><item jid='{real}/phone' affiliation='member' role='participant'/></x></message>")
            .parse()
            .unwrap()
    }

    #[test]
    fn a_live_delayed_message_cannot_claim_a_real_jid_for_its_sender() {
        let rooms = joined();
        for marker in [
            STAMP,
            "<x xmlns='jabber:x:delay' stamp='20260101T00:00:00'/>",
            "<forwarded xmlns='urn:xmpp:forward:0'/>",
            "<sent xmlns='urn:xmpp:carbons:2'/>",
            "<result xmlns='urn:xmpp:mam:2'/>",
        ] {
            let xml = forged(OWNER, marker, true);
            assert!(rooms.sender(&xml, false).is_err(), "{marker}");
            if let Some((_, message, _)) = rooms.message(&xml) {
                assert!(!message.own, "{marker}");
                assert!(message.legacy_room_sender.is_none(), "{marker}");
            }
        }
        let (_, message, historical) = rooms.message(&forged(OWNER, STAMP, true)).unwrap();
        assert!(historical && !message.own && message.legacy_room_sender.is_none());
    }

    #[test]
    fn a_live_delayed_retraction_naming_another_member_is_dropped() {
        let rooms = joined();
        let retract = format!("{STAMP}<retract xmlns='urn:xmpp:message-retract:1' id='victim'/>");
        assert!(rooms.message(&forged("friend@example.invalid", &retract, true)).is_none());
    }

    #[test]
    fn the_rooms_own_archive_may_still_name_the_sender() {
        let rooms = joined();
        let archived = |real: &str, extra: &str| {
            rooms.archived_message(ROOM, archive::ResultStanza {
                xml: &forged(real, extra, false),
                uid: "uid-1",
                stamp: "2026-01-01T00:00:00Z",
            })
        };
        let message = archived(OWNER, STAMP).unwrap();
        assert!(message.own);
        assert_eq!(message.legacy_room_sender.unwrap().author, OWNER);
        let retract = "<retract xmlns='urn:xmpp:message-retract:1' id='victim'/>";
        let message = archived("friend@example.invalid", retract).unwrap();
        assert!(!message.own);
        assert_eq!(message.legacy_room_sender.unwrap().author, "friend@example.invalid");
    }
}
