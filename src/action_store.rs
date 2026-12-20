//! Original payloads and control events persist separately so replay can be reconciled safely.
use crate::{
    message_actions::{self as actions, Action, Event},
    model::*,
    storage::Store,
};
use rusqlite::{OptionalExtension, params};
const UNREFERENCED_BASES: &str = "SELECT account,peer,body FROM message_bases WHERE NOT EXISTS(SELECT 1 FROM action_refs r WHERE r.account=message_bases.account AND r.peer=message_bases.peer AND r.message=message_bases.id)";
// Freeze ranks and join them once: the cached metadata UPDATE trigger makes the
// equivalent correlated scalar lookup scan/rerank history for every legacy row.
const UPGRADE_UNREAD: &str = "
WITH ranked AS MATERIALIZED (
    SELECT account,peer,id,row_number() OVER (
        PARTITION BY account,peer ORDER BY timestamp DESC,id DESC
    ) AS position
    FROM messages WHERE json_valid(body) AND json_extract(body,'$.own')=0
)
UPDATE messages AS m
SET body=json_set(m.body,'$.unread',json(CASE
    WHEN COALESCE(r.position,2147483647)<=COALESCE(json_extract(c.body,'$.unread'),0)
    THEN 'true' ELSE 'false' END))
FROM messages AS legacy
LEFT JOIN ranked AS r ON r.account=legacy.account AND r.peer=legacy.peer AND r.id=legacy.id
LEFT JOIN chats AS c ON c.account=legacy.account AND c.peer=legacy.peer
WHERE m.rowid=legacy.rowid AND json_valid(legacy.body) AND json_type(legacy.body,'$.unread') IS NULL;
";
/// The bases that a conversation's actions can change. SQLite must start the room-archive branch
/// from the actions and seek each alias by its full key (`CROSS JOIN` fixes that order). Left to
/// itself it compares every alias with every action, which stalls each incoming message.
const EVENT_BASES: &str = "SELECT b.body FROM message_bases b WHERE b.account=?1 AND b.peer=?2 AND b.id IN(SELECT r.message FROM action_refs r JOIN action_events e ON e.account=r.account AND e.peer=r.peer AND e.target=r.value WHERE r.account=?1 AND r.peer=?2 UNION SELECT r.message FROM action_events e CROSS JOIN aliases r ON r.account=e.account AND r.peer=e.peer AND r.own IN(0,1) AND r.alias='room-archive:'||e.target WHERE e.account=?1 AND e.peer=?2 UNION SELECT resolved FROM action_events WHERE account=?1 AND peer=?2)";
/// Whether any action involves one message: the same links `EVENT_BASES` follows, plus a stored
/// row that is itself an action.
const ACTIONS_TOUCH: &str = "SELECT EXISTS(SELECT 1 FROM action_events e WHERE e.account=?1 AND e.peer=?2 AND (e.resolved=?3 OR e.local=?3 OR EXISTS(SELECT 1 FROM action_refs r INDEXED BY action_message WHERE r.account=?1 AND r.peer=?2 AND r.message=?3 AND r.value=e.target) OR EXISTS(SELECT 1 FROM aliases a WHERE a.account=?1 AND a.peer=?2 AND a.own IN(0,1) AND a.alias='room-archive:'||e.target AND a.message=?3)))";
impl Store {
    pub fn init_actions(&self) -> rusqlite::Result<()> {
        self.db.execute_batch("CREATE TABLE IF NOT EXISTS message_bases(account TEXT NOT NULL REFERENCES accounts(jid) ON DELETE CASCADE,peer TEXT NOT NULL,id TEXT NOT NULL,body TEXT NOT NULL,PRIMARY KEY(account,peer,id));CREATE TABLE IF NOT EXISTS action_refs(account TEXT NOT NULL REFERENCES accounts(jid) ON DELETE CASCADE,peer TEXT NOT NULL,own INTEGER NOT NULL,kind TEXT NOT NULL,value TEXT NOT NULL,message TEXT NOT NULL,PRIMARY KEY(account,peer,own,kind,value,message));CREATE INDEX IF NOT EXISTS action_reference ON action_refs(account,peer,value);CREATE TABLE IF NOT EXISTS action_events(account TEXT NOT NULL REFERENCES accounts(jid) ON DELETE CASCADE,peer TEXT NOT NULL,own INTEGER NOT NULL,identity TEXT NOT NULL,target TEXT NOT NULL,local TEXT NOT NULL,wire TEXT NOT NULL,status TEXT NOT NULL,resolved TEXT,body TEXT NOT NULL,PRIMARY KEY(account,peer,own,identity));CREATE INDEX IF NOT EXISTS action_target ON action_events(account,peer,target);CREATE INDEX IF NOT EXISTS action_local ON action_events(account,peer,local);")?;
        // Backfill and deletion look up local messages, independently of wire ID or direction.
        self.db.execute_batch("CREATE INDEX IF NOT EXISTS action_message ON action_refs(account,peer,message);")?;
        // Upgrade cached unread counts once, before serde adds defaults to old rows.
        self.db.execute_batch(UPGRADE_UNREAD)?;
        self.db.execute_batch("INSERT OR IGNORE INTO message_bases SELECT account,peer,id,body FROM messages WHERE json_valid(body) AND COALESCE(json_type(body,'$.action'),'null')='null' AND COALESCE(json_type(body,'$.upload'),'null')='null';")?;
        let rows = {
            let mut query=self.db.prepare(UNREFERENCED_BASES)?;
            query
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (a, peer, body) in rows {
            if let Ok(m) = Message::decode(&body) {
                self.add_refs(&a, &peer, &m)?;
            }
        }
        Ok(())
    }
    pub fn add_refs(&self, a: &str, peer: &str, m: &Message) -> rusqlite::Result<()> {
        for alias in &m.aliases {
            if let Some((kind, value)) = alias.split_once(':') {
                if matches!(kind, "wire" | "origin" | "room-archive") && actions::valid_id(value) {
                    self.db.execute(
                        "INSERT OR IGNORE INTO action_refs VALUES(?,?,?,?,?,?)",
                        params![a, peer, m.own, kind, value, m.id],
                    )?;
                }
            }
        }
        if actions::valid_id(&m.wire_id) {
            self.db.execute(
                "INSERT OR IGNORE INTO action_refs VALUES(?,?,?,?,?,?)",
                params![a, peer, m.own, "wire", m.wire_id, m.id],
            )?;
        }
        Ok(())
    }
    pub fn save_base(&self, a: &str, peer: &str, m: &Message) -> rusqlite::Result<()> {
        if m.action.is_some() || m.upload.is_some() {
            return Ok(());
        }
        let body = serde_json::to_string(m).unwrap();
        self.db.execute(
            "INSERT OR IGNORE INTO message_bases VALUES(?,?,?,?)",
            params![a, peer, m.id, body],
        )?;
        self.db.execute("UPDATE message_bases SET body=CASE WHEN json_extract(body,'$.unavailable')=1 AND ?=0 THEN ? ELSE json_set(body,'$.pinned',json(?),'$.unread',json(?),'$.delivery',?,'$.aliases',json(?),'$.sender',CASE WHEN COALESCE(json_extract(body,'$.sender'),'')='' THEN ? ELSE json_extract(body,'$.sender') END,'$.fingerprint',CASE WHEN json_extract(body,'$.encrypted')=1 AND COALESCE(json_extract(body,'$.fingerprint'),'')='' THEN ? ELSE COALESCE(json_extract(body,'$.fingerprint'),'') END) END WHERE account=? AND peer=? AND id=? AND COALESCE(json_extract(body,'$.retracted'),0)=0",params![m.unavailable,body,if m.pinned{"true"}else{"false"},if m.unread{"true"}else{"false"},m.delivery,serde_json::to_string(&m.aliases).unwrap(),m.sender,m.fingerprint,a,peer,m.id])?;
        self.add_refs(a, peer, m)
    }
    pub fn record_action(
        &self,
        a: &str,
        peer: &str,
        m: &Message,
        status: &str,
    ) -> rusqlite::Result<()> {
        let tx = self.db.unchecked_transaction()?;
        self.record_action_transaction(&tx, a, peer, m, status)?;
        tx.commit()
    }
    pub(crate) fn record_action_transaction(
        &self,
        tx: &rusqlite::Transaction<'_>,
        a: &str,
        peer: &str,
        m: &Message,
        status: &str,
    ) -> rusqlite::Result<()> {
        let Some(action) = &m.action else {
            return Err(rusqlite::Error::InvalidQuery);
        };
        let verified_room = m.legacy_room_sender.as_ref().is_some_and(|sender| {
            sender.room == peer && sender.occupant == m.sender
                && crate::protocol::bare(&sender.author).ok().as_deref() == Some(sender.author.as_str())
                && m.own == (sender.author == a)
                && matches!(m.action, Some(Action::Correct { .. } | Action::Retract { .. } | Action::React { .. }))
        });
        if (!verified_room && m.sender.split('/').next() != Some(if m.own { a } else { peer }))
            || !actions::valid_id(action.target())
            || m.encrypted && matches!(action, Action::Retract { .. }) && m.fingerprint.is_empty()
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        if matches!(action, Action::React { .. }) {
            let stamp = chrono::DateTime::parse_from_rfc3339(&m.timestamp)
                .map_err(|_| rusqlite::Error::InvalidQuery)?
                .timestamp_millis();
            if stamp < 0 || stamp > chrono::Utc::now().timestamp_millis() + 300000 {
                return Err(rusqlite::Error::InvalidQuery);
            }
        }
        // Both stored senders are `None` in a room, so an unverified action there (a MUC private
        // message from an occupant) would pass the same-author test; only own or verified ones count.
        let group = tx
            .query_row(
                "SELECT COALESCE(json_extract(body,'$.group'),0) FROM chats WHERE account=? AND peer=?",
                params![a, peer],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            == Some(1);
        if group && !m.own && !verified_room {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let identity = format!("{}:{}", m.encrypted, actions::source_key(m));
        let chat = Chat {
            jid: peer.into(),
            name: peer.into(),
            ..Default::default()
        };
        tx.execute(
            "INSERT OR IGNORE INTO chats VALUES(?,?,?)",
            params![a, peer, serde_json::to_string(&chat).unwrap()],
        )?;
        let known: Option<String> = m
            .aliases
            .iter()
            .filter(|v| v.starts_with("omemo2:"))
            .find_map(|alias| {
                tx.query_row(
                    "SELECT message FROM aliases WHERE account=? AND peer=? AND own=? AND alias=?",
                    params![a, peer, m.own, alias],
                    |r| r.get::<_, String>(0),
                )
                .ok()
                .and_then(|v| v.strip_prefix("event:").map(str::to_string))
            });
        if known.is_none() {
            tx.execute(
                "INSERT OR IGNORE INTO action_events VALUES(?,?,?,?,?,?,?,?,NULL,?)",
                params![
                    a,
                    peer,
                    m.own,
                    identity,
                    action.target(),
                    m.id,
                    m.wire_id,
                    status,
                    serde_json::to_string(m).unwrap()
                ],
            )?;
        }
        let local = if let Some(known) = known {
            known
        } else {
            tx.query_row("SELECT local FROM action_events WHERE account=? AND peer=? AND own=? AND identity=?",params![a,peer,m.own,identity],|r|r.get(0))?
        };
        for alias in &m.aliases {
            let old: Option<String> = tx
                .query_row(
                    "SELECT message FROM aliases WHERE account=? AND peer=? AND own=? AND alias=?",
                    params![a, peer, m.own, alias],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(old) = old {
                let unavailable: Option<String> = tx
                    .query_row(
                        "SELECT body FROM messages WHERE account=? AND peer=? AND id=?",
                        params![a, peer, old],
                        |r| r.get(0),
                    )
                    .optional()?;
                if unavailable.is_some_and(|body| {
                    Message::decode(&body).is_ok_and(|previous| {
                        previous.unavailable
                            || verified_room && matches!(m.action, Some(Action::Retract { .. }))
                                && !previous.encrypted && previous.own == m.own
                                && previous.text == "A previous message was retracted."
                                && previous.sender == m.sender && previous.wire_id == m.wire_id
                            || matches!(m.action, Some(Action::Retract { .. }))
                                && m.mode() == crate::encryption_policy::Mode::Legacy
                                && previous.mode() == m.mode()
                                && !m.fingerprint.is_empty()
                                && previous.fingerprint == m.fingerprint
                                && previous.sender.split('/').next() == m.sender.split('/').next()
                                && previous.aliases.iter().any(|alias| {
                                    alias.starts_with("legacy-omemo:") && m.aliases.contains(alias)
                                })
                    })
                }) {
                    for table in ["messages", "message_bases"] {
                        tx.execute(
                            &format!("DELETE FROM {table} WHERE account=? AND peer=? AND id=?"),
                            params![a, peer, old],
                        )?;
                    }
                    tx.execute(
                        "DELETE FROM action_refs WHERE account=? AND peer=? AND message=?",
                        params![a, peer, old],
                    )?;
                    tx.execute("UPDATE aliases SET message=? WHERE account=? AND peer=? AND own=? AND message=?",params![format!("event:{local}"),a,peer,m.own,old])?;
                }
            }
            tx.execute(
                "INSERT OR IGNORE INTO aliases VALUES(?,?,?,?,?)",
                params![a, peer, m.own, alias, format!("event:{local}")],
            )?;
        }
        Ok(())
    }
    /// Whether saving message `id` can change what `reconcile_actions` produces. Reconciling
    /// rewrites every action in the conversation, too much to repeat for each message of a
    /// history sync. Answers yes when in doubt.
    pub fn actions_touch(&self, a: &str, peer: &str, id: &str) -> bool {
        self.db
            .query_row(ACTIONS_TOUCH, params![a, peer, id], |row| row.get(0))
            .unwrap_or(true)
    }
    pub fn reconcile_actions(&self, a: &str, peer: &str) -> rusqlite::Result<bool> {
        let mut events = {
            let mut query=self.db.prepare("SELECT rowid,body,status FROM action_events WHERE account=? AND peer=? ORDER BY rowid")?;
            query
                .query_map(params![a, peer], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if events.is_empty() {
            return Ok(false);
        }
        let events: Vec<Event> = events
            .drain(..)
            .filter_map(|(row, body, status)| {
                Message::decode(&body).ok().map(|mut message| {
                    message.delivery = status.clone();
                    Event {
                        row,
                        failed: matches!(status.as_str(), "failed" | "uncertain")
                            || status == "sending"
                                && matches!(message.action, Some(Action::Retract { .. })),
                        message,
                        resolved: None,
                    }
                })
            })
            .collect();
        let bases = {
            let mut query=self.db.prepare(EVENT_BASES)?;
            query
                .query_map(params![a, peer], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter_map(|body| Message::decode(&body).ok())
                .collect()
        };
        let projection = actions::project(bases, events, a, peer);
        let tx = self.db.unchecked_transaction()?;
        for event in &projection.events {
            tx.execute(
                "UPDATE action_events SET resolved=? WHERE rowid=?",
                params![event.resolved, event.row],
            )?;
            tx.execute(
                "DELETE FROM messages WHERE account=? AND peer=? AND id=?",
                params![a, peer, event.message.id],
            )?;
        }
        let deleted: std::collections::BTreeSet<_> = projection
            .messages
            .iter()
            .filter(|m| m.retracted)
            .map(|m| m.id.clone())
            .collect();
        for mut m in projection.messages {
            if m.retracted {
                actions::scrub(&mut m);
                tx.execute(
                    "UPDATE message_bases SET body=? WHERE account=? AND peer=? AND id=?",
                    params![serde_json::to_string(&m).unwrap(), a, peer, m.id],
                )?;
            }
            tx.execute("INSERT INTO messages VALUES(?,?,?,?,?) ON CONFLICT(account,peer,id) DO UPDATE SET body=excluded.body",params![a,peer,m.id,m.timestamp,serde_json::to_string(&m).unwrap()])?;
        }
        for event in projection.events {
            if event
                .resolved
                .as_ref()
                .is_some_and(|id| deleted.contains(id))
                && matches!(event.message.action, Some(Action::Correct { .. }))
            {
                let mut m = event.message;
                actions::scrub(&mut m);
                tx.execute(
                    "UPDATE action_events SET body=? WHERE rowid=?",
                    params![serde_json::to_string(&m).unwrap(), event.row],
                )?;
            }
        }
        tx.execute("UPDATE chats SET body=json_set(body,'$.unread',(SELECT count(*) FROM messages m WHERE m.account=chats.account AND m.peer=chats.peer AND json_extract(m.body,'$.unread')=1 AND COALESCE(json_extract(m.body,'$.retracted'),0)=0)) WHERE account=? AND peer=?",params![a,peer])?;
        tx.commit()?;
        Ok(true)
    }
    pub fn action_for_wire(&self, a: &str, peer: &str, wire: &str) -> Option<actions::Action> {
        let body: String=self.db.query_row("SELECT body FROM action_events WHERE account=? AND peer=? AND own=1 AND wire=? ORDER BY rowid DESC LIMIT 1",params![a,peer,wire],|row|row.get(0)).ok()?;
        Message::decode(&body).ok()?.action
    }
    pub fn action_delivery(
        &self,
        a: &str,
        peer: &str,
        wire: &str,
        status: &str,
    ) -> rusqlite::Result<bool> {
        let changed = self.db.execute(
            "UPDATE action_events SET status=CASE WHEN status='delivered' THEN status ELSE ? END WHERE account=? AND peer=? AND own=1 AND wire=?",
            params![status, a, peer, wire],
        )?;
        if changed > 0 {
            self.reconcile_actions(a, peer)?;
        }
        Ok(changed > 0)
    }
    pub fn interrupt_actions(&self, a: &str) -> rusqlite::Result<()> {
        self.db.execute("UPDATE action_events SET status='uncertain' WHERE account=? AND own=1 AND status='sending'",[a])?;
        Ok(())
    }
    pub fn failed_edit(&self, a: &str, peer: &str, target: &str) -> Option<String> {
        let mut query=self.db.prepare("SELECT body,status FROM action_events WHERE account=? AND peer=? AND own=1 AND target=? ORDER BY rowid DESC").ok()?;
        let latest = query
            .query_map(params![a, peer, target], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .ok()?
            .flatten()
            .filter_map(|(body, status)| Message::decode(&body).ok().map(|m| (m, status)))
            .find(|(m, _)| matches!(m.action, Some(Action::Correct { .. })))?;
        matches!(latest.1.as_str(), "failed" | "uncertain").then_some(latest.0.text)
    }
    #[cfg(test)]
    pub fn mark_read(&self, a: &str, peer: &str) -> rusqlite::Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        for table in ["messages", "message_bases", "action_events"] {
            tx.execute(&format!("UPDATE {table} SET body=json_set(body,'$.unread',json('false')) WHERE account=? AND peer=? AND json_extract(body,'$.unread')=1"),params![a,peer])?;
        }
        tx.execute("UPDATE chats SET body=json_set(body,'$.unread',0) WHERE account=? AND peer=? AND COALESCE(json_extract(body,'$.unread'),0)!=0",params![a,peer])?;
        tx.commit()
    }
    pub fn mark_read_through(&self, owner:&str, peer:&str, time:&str, id:&str) -> rusqlite::Result<()> {
        let tx=rusqlite::Transaction::new_unchecked(&self.db,rusqlite::TransactionBehavior::Immediate)?;
        for table in ["messages","message_bases","action_events"] {
            let order=if table=="messages" {"(timestamp,id)"} else {"(json_extract(body,'$.timestamp'),json_extract(body,'$.id'))"};
            tx.execute(&format!("UPDATE {table} SET body=json_set(body,'$.unread',json('false')) WHERE account=? AND peer=? AND {order}<=(?,?) AND json_extract(body,'$.unread')=1"),params![owner,peer,time,id])?;
        }
        tx.execute("UPDATE chats SET body=json_set(body,'$.unread',?,'$.unread_mark',json('false')) WHERE account=? AND peer=?",params![self.unread_count(owner,peer),owner,peer])?;
        tx.commit()
    }
    pub fn unread_count(&self, a: &str, peer: &str) -> u32 {
        self.db.query_row("SELECT count(*) FROM messages WHERE account=? AND peer=? AND json_extract(body,'$.unread')=1 AND COALESCE(json_extract(body,'$.retracted'),0)=0",params![a,peer],|r|r.get(0)).unwrap_or(0)
    }
    pub fn action_protected(&self, a: &str, peer: &str, id: &str) -> bool {
        self.db.query_row("SELECT EXISTS(SELECT 1 FROM action_events e WHERE account=? AND peer=? AND own=1 AND status!='failed' AND json_extract(body,'$.encrypted')=1 AND json_type(body,'$.action.React') IS NOT NULL AND(resolved=? OR target IN(SELECT value FROM action_refs WHERE account=e.account AND peer=e.peer AND message=?)))",params![a,peer,id,id],|r|r.get(0)).unwrap_or(true)
    }
    pub fn action_base(&self, a: &str, peer: &str, id: &str) -> rusqlite::Result<Message> {
        let body: String = self.db.query_row(
            "SELECT body FROM message_bases WHERE account=? AND peer=? AND id=?",
            params![a, peer, id],
            |r| r.get(0),
        )?;
        Message::decode(&body).map_err(|_| rusqlite::Error::InvalidQuery)
    }
    pub fn deletion_targets(
        &self,
        account: &str,
        peer: &str,
        ids: &[String],
    ) -> rusqlite::Result<Vec<String>> {
        let mut targets = ids.to_vec();
        for id in ids {
            let Some(parent) = self.message(account, peer, id).filter(|m| {
                m.mode() == crate::encryption_policy::Mode::Legacy
                    && m.attachment.is_some()
                    && !m.retracted
                    && !m.unavailable
                    && actions::valid_id(&m.wire_id)
            }) else {
                continue;
            };
            if let Some(marker) = self.forwarded_attachment_neighbor(account, peer, &parent)? {
                if !targets.contains(&marker.id) { targets.push(marker.id); }
            }
            if !parent.own || parent.sender.split('/').next() != Some(account) { continue; }
            let mut query = self.db.prepare("SELECT body FROM messages WHERE account=? AND peer=? AND json_extract(body,'$.upload_caption_for')=? AND json_extract(body,'$.own')=1")?;
            let rows = query.query_map(params![account, peer, parent.wire_id], |row| {
                row.get::<_, String>(0)
            })?;
            for body in rows {
                let child = Message::decode(&body?).map_err(|_| rusqlite::Error::InvalidQuery)?;
                if child.mode() == parent.mode()
                    && child.fingerprint == parent.fingerprint
                    && child.sender.split('/').next() == Some(account)
                    && !child.retracted
                    && !child.unavailable
                    && child.action.is_none()
                    && child.attachment.is_none()
                    && child.upload.is_none()
                    && !targets.contains(&child.id)
                {
                    targets.push(child.id);
                }
            }
        }
        Ok(targets)
    }
    pub fn action_target(
        &self,
        a: &str,
        peer: &str,
        id: &str,
        kind: &str,
    ) -> rusqlite::Result<Message> {
        let base = self.action_base(a, peer, id)?;
        let current = self
            .message(a, peer, id)
            .ok_or(rusqlite::Error::InvalidQuery)?;
        if current.retracted
            || current.unavailable
            || base.unavailable
            || base.action.is_some()
            || kind == "correct" && (base.unsupported_attachment || current.unsupported_attachment)
            || kind != "react" && !base.own
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let reference = if kind == "react" {
            actions::reaction_reference(&base)
        } else {
            actions::original_wire(&base)
        }
        .ok_or(rusqlite::Error::InvalidQuery)?;
        let count: u32 = if kind == "react" {
            self.db.query_row("SELECT count(DISTINCT message) FROM action_refs WHERE account=? AND peer=? AND value=?",params![a,peer,reference],|r|r.get(0))?
        } else {
            self.db.query_row("SELECT count(DISTINCT message) FROM action_refs WHERE account=? AND peer=? AND own=1 AND kind='wire' AND value=?",params![a,peer,reference],|r|r.get(0))?
        };
        if count != 1 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const OWNER: &str = "a@example.org";
    const PEER: &str = "b@example.org";
    #[test]
    fn legacy_unread_backfill_is_linear_and_preserves_existing_values() {
        let (db, _) = setup();
        let other = "other@example.org";
        db.save_account(&Account { jid: other.into(), host: String::new(), port: 5222, direct_tls: false }).unwrap();
        // Both already exist when a cached database is opened after an upgrade.
        for (kind, name) in [("index", "queued_outbox"), ("trigger", "image_metadata_invalidated")] {
            assert_eq!(db.db.query_row("SELECT count(*) FROM sqlite_schema WHERE type=? AND name=?", params![kind,name], |row| row.get::<_,u32>(0)).unwrap(), 1);
        }
        let count = 300;
        let mut expected = Vec::new();
        let tx = db.db.unchecked_transaction().unwrap();
        for (owner, peer, unread) in [(OWNER, PEER, 13), (OWNER, "second@example.org", 5), (other, PEER, 0)] {
            tx.execute("INSERT INTO chats VALUES(?,?,?)", params![owner,peer,serde_json::json!({"unread":unread}).to_string()]).unwrap();
            let mut position = 0;
            // Equal timestamps exercise the ID tie-break; IDs collide across scopes.
            for i in (0..count).rev() {
                let id = format!("legacy-{i:05}");
                let own = i % 3 == 0;
                if !own { position += 1; }
                let mut body = serde_json::to_value(base(&id, &id, own)).unwrap();
                body.as_object_mut().unwrap().remove("unread");
                if i % 11 == 0 {
                    body["unread"] = serde_json::json!(true);
                } else if i % 13 == 0 {
                    body["unread"] = serde_json::json!(false);
                } else if i % 17 == 0 {
                    body["unread"] = serde_json::Value::Null;
                }
                tx.execute("INSERT INTO messages VALUES(?,?,?,?,?)", params![owner,peer,id,body["timestamp"].as_str().unwrap(),body.to_string()]).unwrap();
                if body.get("unread").is_none() {
                    body["unread"] = serde_json::json!(!own && position <= unread);
                }
                expected.push((owner,peer,id,body));
            }
        }
        tx.commit().unwrap();
        let mut query = db.db.prepare(UPGRADE_UNREAD).unwrap();
        assert!(query.execute([]).unwrap() > 0);
        assert!(query.get_status(rusqlite::StatementStatus::VmStep) < count * 3 * 300,
            "legacy unread migration must not rerank or scan all incoming rows for each message");
        for (owner, peer, id, expected) in expected {
            let body: String = db.db.query_row("SELECT body FROM messages WHERE account=? AND peer=? AND id=?", params![owner,peer,id], |row| row.get(0)).unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&body).unwrap(), expected, "{owner}/{peer}/{id}");
        }
        query.reset_status(rusqlite::StatementStatus::VmStep);
        assert_eq!(query.execute([]).unwrap(), 0, "existing unread values make subsequent opens a no-op");
        assert!(query.get_status(rusqlite::StatementStatus::VmStep) < count * 3 * 20,
            "modern cached history must skip ranking when unread values already exist");
    }
    #[test]
    fn action_reference_backfill_is_linear_and_keeps_author_scope() {
        let (db, _) = setup();
        let other = "other@example.org";
        db.save_account(&Account { jid: other.into(), host: String::new(), port: 5222, direct_tls: false }).unwrap();
        let body = serde_json::to_string(&base("history", "wire", false)).unwrap();
        let count = 2000;
        let tx = db.db.unchecked_transaction().unwrap();
        for i in 0..count {
            let id = format!("history-{i}");
            tx.execute("INSERT INTO message_bases VALUES(?,?,?,?)", params![OWNER,PEER,id,body]).unwrap();
            for kind in ["wire", "origin"] {
                tx.execute("INSERT INTO action_refs VALUES(?,?,?,?,?,?)", params![OWNER,PEER,i%2,kind,format!("{kind}-{i}"),id]).unwrap();
            }
        }
        // Another account's same message ID must not hide a missing reference.
        tx.execute("INSERT INTO message_bases VALUES(?,?,?,?)", params![other,PEER,"history-0",body]).unwrap();
        tx.commit().unwrap();
        let mut query = db.db.prepare(UNREFERENCED_BASES).unwrap();
        let missing = query.query_map([], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?))).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
        assert_eq!(missing, vec![(other.into(),PEER.into())]);
        assert!(query.get_status(rusqlite::StatementStatus::VmStep) < count * 40,
            "startup reference repair must not rescan every reference for every history row");
    }
    fn setup() -> (Store, State) {
        let db = Store::open(true).unwrap();
        db.save_account(&Account {
            jid: OWNER.into(),
            host: String::new(),
            port: 5222,
            direct_tls: false,
        })
        .unwrap();
        let mut s = State::live(OWNER, vec![]);
        s.chat_for(PEER);
        (db, s)
    }
    fn base(id: &str, wire: &str, own: bool) -> Message {
        Message {
            id: id.into(),
            wire_id: wire.into(),
            aliases: vec![format!("wire:{wire}"), format!("origin:o-{wire}")],
            sender: format!("{}/one", if own { OWNER } else { PEER }),
            own,
            text: "original".into(),
            timestamp: "2026-11-10T10:00:00.000000+00:00".into(),
            ..Default::default()
        }
    }
    fn event(id: &str, action: Action, own: bool, second: u32) -> Message {
        let mut m = base(id, id, own);
        m.action = Some(action);
        m.text = "corrected".into();
        m.timestamp = format!("2026-11-10T10:00:{second:02}.000000+00:00");
        m
    }
    fn save(db: &Store, s: &mut State, m: Message) {
        s.chat_for(PEER).messages.push(m);
        db.save(s).unwrap();
    }
    fn record(db: &Store, m: &Message, status: &str) {
        db.record_action(OWNER, PEER, m, status).unwrap();
        db.reconcile_actions(OWNER, PEER).unwrap();
    }
    #[test]
    fn unverified_actions_from_a_room_occupant_are_refused_in_a_group_chat() {
        const ROOM: &str = "room@conference.example.org";
        let (db, mut s) = setup();
        let chat = s.chat_for(ROOM);
        chat.group = true;
        let mut original = base("victim", "victim-wire", false);
        original.sender = format!("{ROOM}/alice");
        chat.messages.push(original);
        db.save(&s).unwrap();
        let mut edit = event("edit", Action::Correct { target: "victim-wire".into() }, false, 1);
        edit.sender = format!("{ROOM}/mallory");
        assert!(db.record_action(OWNER, ROOM, &edit, "received").is_err());
        db.reconcile_actions(OWNER, ROOM).unwrap();
        assert_eq!(db.message(OWNER, ROOM, "victim").unwrap().text, "original");
        // The same unverified action in a one-to-one chat is accepted.
        let mut direct = event("direct", Action::Correct { target: "victim-wire".into() }, false, 2);
        direct.sender = format!("{PEER}/one");
        assert!(db.record_action(OWNER, PEER, &direct, "received").is_ok());
    }
    #[test]
    fn large_archive_reconciliation_stays_scoped_and_under_feedback_budget() {
        let (db, mut state) = setup();
        for n in 0..1000 {
            state.chat_for(PEER).messages.push(base(
                &format!("base-{n}"),
                &format!("wire-{n}"),
                false,
            ));
        }
        db.save(&state).unwrap();
        for n in 0..25 {
            let edit = event(
                &format!("edit-{n}"),
                Action::Correct {
                    target: format!("wire-{n}"),
                },
                false,
                1,
            );
            db.record_action(OWNER, PEER, &edit, "received").unwrap();
        }
        // Identical IDs in another peer must never enter this reconciliation.
        let mut unrelated = State::live(OWNER, vec![]);
        unrelated
            .chat_for("other@example.org")
            .messages
            .push(base("base-0", "wire-0", false));
        db.save(&unrelated).unwrap();
        let start = std::time::Instant::now();
        db.reconcile_actions(OWNER, PEER).unwrap();
        assert!(
            start.elapsed() < std::time::Duration::from_millis(400),
            "1000-base reconciliation exceeded GTK feedback budget: {:?}",
            start.elapsed()
        );
        for n in [0, 24] {
            assert_eq!(
                db.message(OWNER, PEER, &format!("base-{n}")).unwrap().text,
                "corrected"
            );
        }
        assert_eq!(db.message(OWNER, PEER, "base-25").unwrap().text, "original");
        assert_eq!(
            db.message(OWNER, "other@example.org", "base-0")
                .unwrap()
                .text,
            "original"
        );
    }

    #[test]
    fn delayed_edit_replay_and_collision_restore_immutable_original() {
        let (db, mut s) = setup();
        let edit = event(
            "edit",
            Action::Correct {
                target: "same".into(),
            },
            false,
            1,
        );
        record(&db, &edit, "received");
        assert_eq!(db.history(OWNER, PEER, None, 200).len(), 1);
        save(&db, &mut s, base("first", "same", false));
        db.reconcile_actions(OWNER, PEER).unwrap();
        let m = db.message(OWNER, PEER, "first").unwrap();
        assert!(m.edited);
        assert_eq!(m.text, "corrected");
        assert_eq!(m.edit_history, vec!["original", "corrected"]);
        record(&db, &edit, "received");
        assert_eq!(
            db.message(OWNER, PEER, "first").unwrap().edit_history.len(),
            2
        );
        let mut second = base("second", "same", false);
        second.sender = format!("{PEER}/two");
        second.text = "other original".into();
        assert!(db.known_message(OWNER, PEER, &second).is_none());
        save(&db, &mut s, second);
        db.reconcile_actions(OWNER, PEER).unwrap();
        assert_eq!(db.message(OWNER, PEER, "first").unwrap().text, "original");
        assert!(!db.message(OWNER, PEER, "first").unwrap().edited);
        assert_eq!(db.history(OWNER, PEER, None, 200).len(), 3);
    }
    #[test]
    fn file_metadata_survives_reload_refuses_unchecked_caption_edits_and_is_scrubbed() {
        let (db, mut state) = setup();
        let mut original = base("file", "file-wire", false);
        original.kind = "file".into();
        original.attachment =
            crate::file_share::Attachment::bare("https://files.example.org/fixture");
        original.unsupported_attachment = true;
        save(&db, &mut state, original.clone());
        let restored = db
            .load(OWNER)
            .chats
            .into_iter()
            .flat_map(|c| c.messages)
            .find(|m| m.id == "file")
            .unwrap();
        assert_eq!(restored.attachment, original.attachment);
        let edit = event(
            "file-edit",
            Action::Correct {
                target: "file-wire".into(),
            },
            false,
            1,
        );
        record(&db, &edit, "received");
        let unchanged = db.message(OWNER, PEER, "file").unwrap();
        assert_eq!(unchanged.text, original.text);
        assert_eq!(unchanged.attachment, original.attachment);
        let retract = event(
            "file-retract",
            Action::Retract {
                target: "file-wire".into(),
                legacy: false,
            },
            false,
            2,
        );
        record(&db, &retract, "received");
        assert!(
            db.message(OWNER, PEER, "file")
                .unwrap()
                .attachment
                .is_none()
        );
        assert!(
            db.action_base(OWNER, PEER, "file")
                .unwrap()
                .attachment
                .is_none()
        );
    }
    #[test]
    fn sender_scope_encryption_floor_and_cross_device_retraction() {
        let (db, mut s) = setup();
        let mut original = base("first", "wire", false);
        original.forwarded = crate::forwarding::Attribution::new("Original claim", 0);
        original.encrypted = true;
        original.fingerprint = "device-one".into();
        save(&db, &mut s, original.clone());
        let plain = event(
            "plain",
            Action::Correct {
                target: "wire".into(),
            },
            false,
            1,
        );
        record(&db, &plain, "received");
        assert_eq!(db.message(OWNER, PEER, "first").unwrap().text, "original");
        let mut secure = event(
            "secure",
            Action::Correct {
                target: "wire".into(),
            },
            false,
            2,
        );
        secure.encrypted = true;
        secure.fingerprint = "device-two".into();
        secure.forwarded = crate::forwarding::Attribution::new("Edited claim", 1700000000);
        record(&db, &secure, "received");
        assert_eq!(db.message(OWNER, PEER, "first").unwrap().text, "corrected");
        assert_eq!(
            db.message(OWNER, PEER, "first").unwrap().forwarded,
            secure.forwarded
        );
        let mut deletion = event(
            "delete",
            Action::Retract {
                target: "wire".into(),
                legacy: false,
            },
            false,
            3,
        );
        deletion.encrypted = true;
        assert!(
            db.record_action(OWNER, PEER, &deletion, "received")
                .is_err()
        );
        assert!(!db.message(OWNER, PEER, "first").unwrap().retracted);
        deletion.id = "delete-correct-key".into();
        deletion.wire_id = deletion.id.clone();
        deletion.aliases = vec![format!("wire:{}", deletion.id)];
        deletion.fingerprint = "device-two".into();
        record(&db, &deletion, "received");
        let wiped = db.message(OWNER, PEER, "first").unwrap();
        assert!(wiped.retracted);
        assert!(wiped.text.is_empty());
        assert!(wiped.edit_history.is_empty());
        assert!(wiped.forwarded.is_none());
        db.save(&s).unwrap();
        assert!(db.message(OWNER, PEER, "first").unwrap().text.is_empty());
        assert!(
            db.history(OWNER, PEER, None, 200)
                .iter()
                .all(|m| m.id != "first")
        );
        assert!(
            db.action_base(OWNER, PEER, "first")
                .unwrap()
                .text
                .is_empty()
        );
        assert!(
            db.action_base(OWNER, PEER, "first")
                .unwrap()
                .forwarded
                .is_none()
        );
        let mut spoof = secure;
        spoof.sender = "attacker@example.org".into();
        assert!(db.record_action(OWNER, PEER, &spoof, "received").is_err());
    }
    #[test]
    fn reaction_replacement_empty_downgrade_and_corrected_alias() {
        let (db, mut s) = setup();
        save(&db, &mut s, base("first", "wire", true));
        let edit = event(
            "edit",
            Action::Correct {
                target: "wire".into(),
            },
            true,
            1,
        );
        record(&db, &edit, "sent");
        let mut reaction = event(
            "r1",
            Action::React {
                target: "edit".into(),
                emojis: ["❤".into(), "👍".into(), "invalid".into()].into(),
            },
            false,
            2,
        );
        reaction.encrypted = true;
        record(&db, &reaction, "received");
        assert_eq!(
            db.message(OWNER, PEER, "first").unwrap().reactions,
            vec!["❤️ 1", "👍 1"]
        );
        let downgrade = event(
            "r2",
            Action::React {
                target: "o-wire".into(),
                emojis: Default::default(),
            },
            false,
            3,
        );
        record(&db, &downgrade, "received");
        assert_eq!(db.message(OWNER, PEER, "first").unwrap().reactions.len(), 2);
        let own = event(
            "r3",
            Action::React {
                target: "wire".into(),
                emojis: ["❤️".into()].into(),
            },
            true,
            4,
        );
        record(&db, &own, "sending");
        assert!(matches!(
            db.action_for_wire(OWNER, PEER, "r3"),
            Some(Action::React { .. })
        ));
        assert!(
            db.action_for_wire("other@example.invalid", PEER, "r3")
                .is_none()
        );
        assert!(
            db.action_for_wire(OWNER, "other@example.invalid", "r3")
                .is_none()
        );
        assert!(db.action_for_wire(OWNER, PEER, "r1").is_none());
        assert_eq!(
            db.message(OWNER, PEER, "first").unwrap().reactions,
            vec!["❤️ 2", "👍 1"]
        );
        db.action_delivery(OWNER, PEER, "r3", "failed").unwrap();
        assert!(
            db.message(OWNER, PEER, "first")
                .unwrap()
                .my_reactions
                .is_empty()
        );
        reaction.id = "r4".into();
        reaction.wire_id = "r4".into();
        reaction.aliases = vec!["wire:r4".into()];
        reaction.timestamp = "2026-11-10T10:00:05.000000+00:00".into();
        reaction.action = Some(Action::React {
            target: "wire".into(),
            emojis: Default::default(),
        });
        record(&db, &reaction, "received");
        assert!(
            db.message(OWNER, PEER, "first")
                .unwrap()
                .reactions
                .is_empty()
        );
    }
    fn poll() -> crate::polls::Poll {
        crate::polls::Poll {
            question: "Where?".into(),
            description: "Tonight".into(),
            options: vec![
                crate::polls::OptionValue {
                    emoji: "🍕".into(),
                    label: "Pizza".into(),
                },
                crate::polls::OptionValue {
                    emoji: "🍜".into(),
                    label: "Noodles".into(),
                },
            ],
            multiple: false,
            closed: false,
        }
    }
    fn ballot(id: &str, options: &[&str], second: u32, secure: bool) -> Message {
        let mut m = event(
            id,
            Action::React {
                target: "wire".into(),
                emojis: options.iter().map(|s| s.to_string()).collect(),
            },
            false,
            second,
        );
        m.encrypted = secure;
        m
    }
    #[test]
    fn structured_ballots_replay_revote_withdraw_and_freeze_at_authenticated_closure() {
        let (db, mut s) = setup();
        let mut original = base("poll", "wire", true);
        original.poll = Some(poll());
        original.encrypted = true;
        original.fingerprint = "own-key".into();
        record(&db, &ballot("early", &["🍜"], 1, true), "received");
        save(&db, &mut s, original);
        db.reconcile_actions(OWNER, PEER).unwrap();
        let tally = || db.message(OWNER, PEER, "poll").unwrap().poll_tally.unwrap();
        assert_eq!(tally().counts, vec![0, 1]);
        record(&db, &ballot("plain", &["🍕"], 2, false), "received");
        assert_eq!(tally().counts, vec![0, 1]);
        record(
            &db,
            &ballot("invalid-single", &["🍕", "🍜"], 3, true),
            "received",
        );
        assert_eq!(tally().ballots.len(), 0);
        record(&db, &ballot("revote", &["🍕", "❤️"], 4, true), "received");
        assert_eq!(tally().counts, vec![1, 0]);
        record(&db, &ballot("withdraw", &["❤️"], 5, true), "received");
        assert_eq!(tally().ballots.len(), 0);
        record(&db, &ballot("vote", &["🍕"], 6, true), "received");
        let mut closed = poll();
        closed.closed = true;
        let mut close = event(
            "close",
            Action::Correct {
                target: "wire".into(),
            },
            true,
            7,
        );
        close.encrypted = true;
        close.poll = Some(closed);
        record(&db, &close, "sent");
        record(&db, &ballot("too-late", &["🍜"], 8, true), "received");
        assert_eq!(tally().counts, vec![1, 0]);
        close.id = "close-again".into();
        close.wire_id = close.id.clone();
        close.aliases = vec!["wire:close-again".into()];
        close.timestamp = "2026-11-10T10:00:09.000000+00:00".into();
        record(&db, &close, "sent");
        assert_eq!(tally().counts, vec![1, 0]);
        db.load(OWNER);
        assert_eq!(tally().counts, vec![1, 0]);
        assert!(
            db.message(OWNER, PEER, "poll")
                .unwrap()
                .poll
                .unwrap()
                .closed
        );
    }
    #[test]
    fn historical_cached_poll_votes_close_and_reload_without_cross_format_conversion() {
        let (db, mut state) = setup();
        let mut definition = poll();
        for (i, option) in definition.options.iter_mut().enumerate() {
            option.emoji = crate::legacy_polls::EMOJI[i].into();
        }
        let mut original = base("legacy", "wire", true);
        original.text = crate::legacy_polls::body(&definition).unwrap();
        // The old JSON has no poll metadata: loading it must recognize the canonical legacy body.
        save(&db, &mut state, original);
        assert_eq!(
            db.message(OWNER, PEER, "legacy").unwrap().poll_source(),
            crate::polls::Source::Legacy
        );
        record(
            &db,
            &ballot("vote", &[crate::legacy_polls::EMOJI[0]], 1, false),
            "received",
        );
        let mut closed = definition.clone();
        closed.closed = true;
        let mut correction = event(
            "wrong-format",
            Action::Correct {
                target: "wire".into(),
            },
            true,
            2,
        );
        correction.poll = Some(closed.clone());
        correction.text.clear();
        record(&db, &correction, "sent");
        assert!(
            !db.message(OWNER, PEER, "legacy")
                .unwrap()
                .poll
                .unwrap()
                .closed
        );
        correction.id = "legacy-close".into();
        correction.wire_id = correction.id.clone();
        correction.aliases = vec![format!("wire:{}", correction.id)];
        correction.poll = None;
        correction.text = crate::legacy_polls::body(&closed).unwrap();
        record(&db, &correction, "sent");
        record(
            &db,
            &ballot("late", &[crate::legacy_polls::EMOJI[1]], 3, false),
            "received",
        );
        db.load(OWNER);
        let restored = db.message(OWNER, PEER, "legacy").unwrap();
        assert_eq!(restored.poll_source(), crate::polls::Source::Legacy);
        assert!(restored.poll.as_ref().unwrap().closed);
        assert_eq!(restored.poll_tally.unwrap().counts, vec![1, 0]);
        assert_eq!(restored.text, crate::legacy_polls::body(&closed).unwrap());
        assert_eq!(
            db.action_base(OWNER, PEER, "legacy").unwrap().poll_source(),
            crate::polls::Source::Legacy
        );
    }
    #[test]
    fn changed_definition_and_foreign_closure_cannot_mutate_a_poll() {
        let (db, mut s) = setup();
        let mut original = base("poll", "wire", true);
        original.poll = Some(poll());
        save(&db, &mut s, original);
        let mut close = event(
            "bad-close",
            Action::Correct {
                target: "wire".into(),
            },
            true,
            1,
        );
        let mut definition = poll();
        definition.closed = true;
        definition.options[0].label = "Replaced".into();
        close.poll = Some(definition);
        record(&db, &close, "sent");
        assert!(
            !db.message(OWNER, PEER, "poll")
                .unwrap()
                .poll
                .unwrap()
                .closed
        );
        assert!(db.message(OWNER, PEER, "bad-close").unwrap().poll.is_none());
        close.id = "foreign".into();
        close.wire_id = close.id.clone();
        close.aliases = vec!["wire:foreign".into()];
        close.own = false;
        close.sender = PEER.into();
        close.poll.as_mut().unwrap().options[0].label = "Pizza".into();
        record(&db, &close, "received");
        assert!(
            !db.message(OWNER, PEER, "poll")
                .unwrap()
                .poll
                .unwrap()
                .closed
        );
    }
    #[test]
    fn bodyless_poll_id_collisions_are_not_deduplicated_by_empty_body() {
        let (db, mut s) = setup();
        let mut first = base("first", "same", true);
        first.poll = Some(poll());
        first.text.clear();
        first.sender = OWNER.into();
        save(&db, &mut s, first.clone());
        let mut different = first;
        different.id = "different".into();
        different.sender = format!("{OWNER}/other-resource");
        different.poll.as_mut().unwrap().question = "Different question".into();
        assert!(db.known_message(OWNER, PEER, &different).is_none());
        save(&db, &mut s, different);
        assert!(db.action_target(OWNER, PEER, "first", "correct").is_err());
    }
    #[test]
    fn own_encrypted_reaction_keeps_future_sends_protected_on_plain_original() {
        let (db, mut s) = setup();
        save(&db, &mut s, base("first", "wire", false));
        let mut event = ballot("own-protected", &["❤️"], 1, true);
        event.own = true;
        event.sender = OWNER.into();
        record(&db, &event, "sent");
        assert!(db.action_protected(OWNER, PEER, "first"));
        db.action_delivery(OWNER, PEER, "own-protected", "uncertain")
            .unwrap();
        assert!(db.action_protected(OWNER, PEER, "first"));
        db.action_delivery(OWNER, PEER, "own-protected", "failed")
            .unwrap();
        assert!(!db.action_protected(OWNER, PEER, "first"));
    }
    #[test]
    fn aliases_read_flags_and_pending_recovery_survive_reload() {
        let (db, mut s) = setup();
        let mut original = base("first", "wire", true);
        original.sender = OWNER.into();
        save(&db, &mut s, original.clone());
        let edit = event(
            "edit",
            Action::Correct {
                target: "late-alias".into(),
            },
            true,
            1,
        );
        record(&db, &edit, "sent");
        db.merge_aliases(OWNER, PEER, true, "first", &["wire:late-alias".into()])
            .unwrap();
        db.reconcile_actions(OWNER, PEER).unwrap();
        assert_eq!(db.message(OWNER, PEER, "first").unwrap().text, "corrected");
        let mut echo = original.clone();
        echo.sender = format!("{OWNER}/device");
        assert_eq!(db.known_message(OWNER, PEER, &echo), Some("first".into()));
        let pending = event(
            "pending",
            Action::Correct {
                target: "wire".into(),
            },
            true,
            2,
        );
        record(&db, &pending, "sending");
        db.load(OWNER);
        assert_eq!(
            db.failed_edit(OWNER, PEER, "wire"),
            Some("corrected".into())
        );
        assert_eq!(
            db.db
                .query_row(
                    "SELECT status FROM action_events WHERE local='pending'",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "uncertain"
        );
        let mut incoming = base("unread", "incoming", false);
        incoming.unread = true;
        save(&db, &mut s, incoming);
        db.mark_read(OWNER, PEER).unwrap();
        db.reconcile_actions(OWNER, PEER).unwrap();
        assert_eq!(db.unread_count(OWNER, PEER), 0);
    }
    #[test]
    fn failed_actions_and_pending_deletion_do_not_destroy_content() {
        let (db, mut s) = setup();
        save(&db, &mut s, base("first", "wire", true));
        let edit = event(
            "edit",
            Action::Correct {
                target: "wire".into(),
            },
            true,
            1,
        );
        record(&db, &edit, "sending");
        assert!(db.message(OWNER, PEER, "first").unwrap().edited);
        db.action_delivery(OWNER, PEER, "edit", "failed").unwrap();
        assert_eq!(db.message(OWNER, PEER, "first").unwrap().text, "original");
        assert_eq!(
            db.failed_edit(OWNER, PEER, "wire"),
            Some("corrected".into())
        );
        let delete = event(
            "delete",
            Action::Retract {
                target: "wire".into(),
                legacy: false,
            },
            true,
            2,
        );
        record(&db, &delete, "sending");
        assert!(!db.message(OWNER, PEER, "first").unwrap().retracted);
        db.action_delivery(OWNER, PEER, "delete", "sent").unwrap();
        assert!(db.message(OWNER, PEER, "first").unwrap().retracted);
        db.reconcile_actions(OWNER, PEER).unwrap();
        assert!(db.message(OWNER, PEER, "first").unwrap().text.is_empty());
        db.forget(OWNER).unwrap();
        assert_eq!(
            db.db
                .query_row("SELECT count(*) FROM action_events", [], |r| r
                    .get::<_, u32>(0))
                .unwrap(),
            0
        );
    }
}

#[cfg(test)]
mod event_bases_plan {
    use super::*;

    #[test]
    fn room_archive_aliases_are_looked_up_by_key() {
        let store = Store::open(true).unwrap();
        let mut query = store.db.prepare(&format!("EXPLAIN QUERY PLAN {EVENT_BASES}")).unwrap();
        let plan = query
            .query_map(params!["a", "p"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            plan.iter().any(|step| step.contains("sqlite_autoindex_aliases_1")
                && step.contains("own=? AND alias=?")),
            "{plan:#?}"
        );
    }
}

#[cfg(test)]
mod actions_touch_tests {
    use super::*;
    use crate::model::{Account, State};

    #[test]
    fn only_messages_that_actions_refer_to_need_reconciling() {
        let store = Store::open(true).unwrap();
        let (owner, peer) = ("alice@example.org", "bob@example.org");
        store
            .save_account(&Account { jid: owner.into(), host: String::new(), port: 5222, direct_tls: false })
            .unwrap();
        let from_peer = |id: &str| Message {
            id: id.into(),
            sender: peer.into(),
            timestamp: "2026-01-02T00:00:00Z".into(),
            ..Default::default()
        };
        // The actions arrive first, as they can in a history sync that runs newest first.
        let react = |id: &str, target: &str| Message {
            action: Some(Action::React { target: target.into(), emojis: ["x".to_string()].into() }),
            wire_id: id.into(),
            ..from_peer(id)
        };
        for event in [react("event-1", "by-wire"), react("event-2", "by-archive")] {
            store.record_action(owner, peer, &event, "received").unwrap();
        }
        let mut state = State::live(owner, vec![]);
        state.chat_for(peer).messages = vec![
            Message { wire_id: "by-wire".into(), ..from_peer("wire-target") },
            Message { aliases: vec!["room-archive:by-archive".into()], ..from_peer("archive-target") },
            Message { wire_id: "nobody".into(), aliases: vec!["origin:nobody".into()], ..from_peer("unrelated") },
        ];
        store.save(&state).unwrap();
        let mut query = store.db.prepare(EVENT_BASES).unwrap();
        let selected: Vec<Message> = query
            .query_map(params![owner, peer], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|body| Message::decode(&body.unwrap()).unwrap())
            .collect();
        for (id, expected) in [("wire-target", true), ("archive-target", true), ("unrelated", false)] {
            assert_eq!(store.actions_touch(owner, peer, id), expected, "{id}");
            assert_eq!(selected.iter().any(|message| message.id == id), expected, "{id}");
        }
        assert!(store.actions_touch(owner, peer, "event-1"), "a row that is itself an action");
        assert!(!store.actions_touch(owner, "carol@example.org", "wire-target"));
        // This runs for every incoming message, so each lookup must seek by the message.
        let plan = store
            .db
            .prepare(&format!("EXPLAIN QUERY PLAN {ACTIONS_TOUCH}"))
            .unwrap()
            .query_map(params![owner, peer, "unrelated"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        for seek in ["action_message (account=? AND peer=? AND message=?)", "own=? AND alias=?"] {
            assert!(plan.iter().any(|step| step.contains(seek)), "{plan:#?}");
        }
    }
}

