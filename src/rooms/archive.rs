//! XEP-0313 pages are scoped to the account archive or a joined room's own archive.
use super::*;
use crate::{model::new_id, protocol::BackendEvent};
use std::time::Instant;

pub const NS: &str = "urn:xmpp:mam:2";
pub const PAGE_SIZE: usize = 50;
const RSM: &str = "http://jabber.org/protocol/rsm";
const FORM: &str = "jabber:x:data";
const FORWARDED: &str = "urn:xmpp:forward:0";
const DELAY: &str = "urn:xmpp:delay";

pub struct Page {
    pub peer: String,
    pub room: bool,
    pub started: Instant,
    before: String,
}

pub struct ResultStanza<'a> {
    pub xml: &'a Element,
    pub uid: &'a str,
    pub stamp: &'a str,
}

impl Page {
    pub fn query(peer: String, room: bool, before: String) -> (String, Element, Self) {
        Self::range(peer, room, before, None, PAGE_SIZE)
    }
    pub fn range(
        peer: String,
        room: bool,
        before: String,
        interval: Option<(&str, &str)>,
        max: usize,
    ) -> (String, Element, Self) {
        let id = new_id();
        let mut form = attr(el("x", FORM), "type", "submit");
        let mut form_type = attr(
            attr(el("field", FORM), "var", "FORM_TYPE"),
            "type",
            "hidden",
        );
        form_type.append_child(value("value", FORM, NS));
        form.append_child(form_type);
        if !room {
            let mut field = attr(el("field", FORM), "var", "with");
            field.append_child(value("value", FORM, &peer));
            form.append_child(field);
        }
        if let Some((start, end)) = interval {
            for (name, stamp) in [("start", start), ("end", end)] {
                let mut field = attr(el("field", FORM), "var", name);
                field.append_child(value("value", FORM, stamp));
                form.append_child(field);
            }
        }
        let mut set = el("set", RSM);
        set.append_child(value("max", RSM, &max.clamp(1, PAGE_SIZE).to_string()));
        set.append_child(value("before", RSM, &before));
        let mut query = attr(el("query", NS), "queryid", &id);
        query.append_child(form);
        query.append_child(set);
        let mut request = attr(attr(el("iq", CLIENT), "type", "set"), "id", &id);
        if room {
            request = attr(request, "to", &peer);
        }
        request.append_child(query);
        let page = Self {
            peer,
            room,
            started: Instant::now(),
            before,
        };
        (id, request, page)
    }

    pub fn accepts(&self, envelope: &Element, owner: &str) -> bool {
        let from = envelope.attr("from").unwrap_or("");
        addressed_to(envelope, owner)
            && if self.room {
                from == self.peer
            } else {
                from.is_empty() || from == owner
            }
    }

    pub fn result<'a>(&self, wrapper: &'a Element) -> Option<ResultStanza<'a>> {
        let forwarded = child(wrapper, "forwarded", FORWARDED).ok()??;
        let xml = child(forwarded, "message", CLIENT).ok()??;
        let uid = wrapper.attr("id").unwrap_or("");
        let stamp = child(forwarded, "delay", DELAY)
            .ok()?
            .and_then(|delay| delay.attr("stamp"))
            .unwrap_or("");
        if self.room && (!valid_uid(uid) || chrono::DateTime::parse_from_rfc3339(stamp).is_err()) {
            return None;
        }
        // The archive may only replay its own room. Its entries can name a real JID as the author,
        // so an entry from another room would let this room forge messages, reactions and
        // retractions in a room whose archive was never asked.
        if self.room
            && xml
                .attr("from")
                .and_then(|from| from.parse::<Jid>().ok())
                .is_none_or(|from| from.to_bare().as_str() != self.peer)
        {
            return None;
        }
        Some(ResultStanza { xml, uid, stamp })
    }

    pub fn finish(self, stanza: &Element) -> BackendEvent {
        let fin = child(stanza, "fin", NS).ok().flatten();
        let before = fin
            .and_then(|fin| child(fin, "set", RSM).ok().flatten())
            .and_then(|set| child(set, "first", RSM).ok().flatten())
            .filter(|first| first.children().next().is_none())
            .map(Element::text)
            .unwrap_or_default();
        let complete = fin.is_some_and(|f| matches!(f.attr("complete"), Some("true" | "1")));
        let error = stanza.attr("type") != Some("result")
            || fin.is_none()
            || (before.is_empty() && !complete)
            || (!before.is_empty()
                && (!valid_uid(&before) || (before == self.before && !complete)));
        BackendEvent::History {
            peer: self.peer,
            before,
            complete: complete && !error,
            error,
        }
    }
}

pub fn failed(peer: String) -> BackendEvent {
    BackendEvent::History {
        peer,
        before: String::new(),
        complete: false,
        error: true,
    }
}

pub fn valid_uid(uid: &str) -> bool {
    !uid.is_empty() && uid.len() <= 4096
}

fn value(name: &str, namespace: &str, value: &str) -> Element {
    Element::builder(name, namespace).append(value).build()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: &str = "room@conference.example.invalid";
    const OTHER: &str = "trusted@conference.example.invalid";

    #[test]
    fn missing_cursor_does_not_close_an_incomplete_archive() {
        let (_, _, page) = Page::query(ROOM.into(), true, String::new());
        let iq = "<iq xmlns='jabber:client' type='result'><fin xmlns='urn:xmpp:mam:2' complete='false'/></iq>".parse().unwrap();
        assert!(matches!(page.finish(&iq), BackendEvent::History { error: true, complete: false, .. }));
    }

    fn wrapper(inner_from: &str) -> Element {
        let from = if inner_from.is_empty() { String::new() } else { format!(" from='{inner_from}'") };
        format!(
            "<result xmlns='urn:xmpp:mam:2' queryid='q' id='uid-1'>\
             <forwarded xmlns='urn:xmpp:forward:0'>\
             <delay xmlns='urn:xmpp:delay' stamp='2026-01-01T00:00:00Z'/>\
             <message xmlns='jabber:client' type='groupchat'{from}><body>hi</body></message>\
             </forwarded></result>"
        )
        .parse()
        .unwrap()
    }

    #[test]
    fn a_room_archive_cannot_replay_another_rooms_messages() {
        let (_, _, page) = Page::query(ROOM.into(), true, String::new());
        assert!(page.result(&wrapper(&format!("{ROOM}/alice"))).is_some());
        assert!(page.result(&wrapper(&format!("{OTHER}/alice"))).is_none());
        assert!(page.result(&wrapper(OTHER)).is_none());
        assert!(page.result(&wrapper("")).is_none());
    }

    #[test]
    fn an_account_archive_page_is_not_bound_to_a_room() {
        let (_, _, page) = Page::query("friend@example.invalid".into(), false, String::new());
        assert!(page.result(&wrapper("friend@example.invalid/phone")).is_some());
    }
}
