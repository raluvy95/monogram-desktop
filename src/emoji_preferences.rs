//! Device-wide emoji preferences, shared by composition and reactions as on mobile.
use crate::{message_actions::canonical_emoji, storage::Store};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;

pub(crate) fn picker_import_allowed(db:&Connection,stamp:Option<u64>)->rusqlite::Result<bool>{
    let current:Option<String>=db.query_row("SELECT value FROM preferences WHERE key='picker:user-revision'",[],|r|r.get(0)).optional()?;
    Ok(stamp.is_none_or(|stamp|current.and_then(|v|v.parse::<u64>().ok()).unwrap_or(0)<=stamp))
}
pub(crate) fn touch_picker(db:&Connection)->rusqlite::Result<()> {
    let now=chrono::Utc::now().timestamp_millis().max(1);
    db.execute("INSERT INTO preferences(key,value) VALUES('picker:user-revision',MAX(?1,(SELECT COALESCE(MAX(CAST(value AS INTEGER)),0)+1 FROM preferences WHERE key='picker:observed-revision'))) ON CONFLICT(key) DO UPDATE SET value=MAX(CAST(value AS INTEGER)+1,CAST(excluded.value AS INTEGER),(SELECT COALESCE(MAX(CAST(value AS INTEGER)),0)+1 FROM preferences WHERE key='picker:observed-revision'))",[now])?;Ok(())
}

const FAVORITES: &str = "emoji:favorites";
const PINNED: &str = "emoji:pinned";
const USAGE: &str = "emoji:usage";
const REACTION_USAGE: &str = "emoji:reaction-usage";
const RECENT_LIMIT: usize = 48;
pub const DEFAULT_REACTIONS: [&str; 8] = ["👍", "❤️", "😂", "😮", "😢", "🙏", "🔥", "👎"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmojiPreferences {
    pub favorites: Vec<String>,
    pub pinned: Vec<String>,
    pub recent: Vec<String>,
    pub frequent_reactions: Vec<String>,
}
fn canonical_list(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter_map(|value| canonical_emoji(&value))
        .filter(|value| seen.insert(value.clone()))
        .collect()
}
fn read(db: &Connection, key: &str) -> rusqlite::Result<Vec<String>> {
    let value: Option<String> = db
        .query_row("SELECT value FROM preferences WHERE key=?", [key], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let values: Vec<String> =
        serde_json::from_str(&value).map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok(canonical_list(values))
}
fn usage(db: &Connection, key: &str) -> rusqlite::Result<Vec<(String, u64)>> {
    let raw: Option<String> = db
        .query_row(
            "SELECT value FROM preferences WHERE key=?",
            [key],
            |row| row.get(0),
        )
        .optional()?;
    let values: Vec<(String, u64)> = if let Some(raw) = raw {
        if raw.len() > 16 * 1024 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?
    } else if key == USAGE {
        let defaults: Vec<String> = serde_json::from_str(include_str!(
            "../assets/icons/mobile-emoji/default-recent.json"
        ))
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let count = defaults.len();
        defaults
            .into_iter()
            .enumerate()
            .map(|(i, emoji)| (emoji, (count - i) as u64))
            .collect()
    } else {
        Vec::new()
    };
    let mut seen = HashSet::new();
    let mut result: Vec<_> = values
        .into_iter()
        .filter_map(|(emoji, count)| canonical_emoji(&emoji).map(|emoji| (emoji, count)))
        .filter(|(emoji, _)| seen.insert(emoji.clone()))
        .collect();
    result.sort_by(|a, b| b.1.cmp(&a.1));
    result.truncate(RECENT_LIMIT);
    Ok(result)
}
impl EmojiPreferences {
    pub fn quick_reactions(&self, current: &[String]) -> Vec<String> {
        canonical_list(
            self.pinned
                .iter()
                .chain(&self.favorites)
                .chain(&self.frequent_reactions)
                .cloned()
                .chain(DEFAULT_REACTIONS.iter().map(|value| (*value).to_owned()))
                .chain(
                    current
                        .iter()
                        .filter_map(|value| value.split_whitespace().next())
                        .map(str::to_owned),
                ),
        )
    }
}
impl Store {
    pub fn emoji_preferences(&self) -> rusqlite::Result<EmojiPreferences> {
        Ok(EmojiPreferences {
            favorites: read(&self.db, FAVORITES)?,
            pinned: read(&self.db, PINNED)?,
            frequent_reactions: usage(&self.db, REACTION_USAGE)?.into_iter().map(|(emoji, _)| emoji).collect(),
            recent: usage(&self.db, USAGE)?
                .into_iter()
                .map(|(emoji, _)| emoji)
                .collect(),
        })
    }
    #[cfg(test)]
    pub(crate) fn import_synced_emoji_preferences(&self,value:&serde_json::Value)->rusqlite::Result<()> {self.import_synced_emoji_preferences_at(value,None).map(|_|())}
    pub(crate) fn import_synced_emoji_preferences_at(&self,value:&serde_json::Value,stamp:Option<u64>)->rusqlite::Result<bool> {
        let tx=rusqlite::Transaction::new_unchecked(&self.db,rusqlite::TransactionBehavior::Immediate)?;
        if !picker_import_allowed(&tx,stamp)?{return Ok(false);}
        for(field,key)in [("emoji_favorites",FAVORITES),("emoji_pinned",PINNED)] {
            if let Some(items)=value[field].as_array(){let entries=canonical_list(items.iter().filter_map(|v|v.as_str().map(str::to_owned)));let json=serde_json::to_string(&entries).map_err(|_|rusqlite::Error::InvalidQuery)?;tx.execute("INSERT INTO preferences(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,json])?;}
        }
        if let Some(items)=value["emoji_recent"].as_array(){let entries=canonical_list(items.iter().filter_map(|v|v.as_str().map(str::to_owned)));let count=entries.len();let entries=entries.into_iter().enumerate().map(|(i,v)|(v,(count-i)as u64)).collect::<Vec<_>>();let json=serde_json::to_string(&entries).map_err(|_|rusqlite::Error::InvalidQuery)?;tx.execute("INSERT INTO preferences(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![USAGE,json])?;}
        tx.commit()?;Ok(true)
    }
    pub(crate) fn import_picker_recent_order(&self,keys:&[String],stamp:u64)->rusqlite::Result<bool>{
        let tx=rusqlite::Transaction::new_unchecked(&self.db,rusqlite::TransactionBehavior::Immediate)?;if !picker_import_allowed(&tx,Some(stamp))?{return Ok(false);}
        tx.execute("INSERT INTO preferences(key,value) VALUES('picker:recent:emoji',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[serde_json::to_string(keys).map_err(|_|rusqlite::Error::InvalidQuery)?])?;tx.commit()?;Ok(true)
    }
    pub(crate) fn record_picker_recent(&self,key:&str)->rusqlite::Result<()> {
        let raw=self.pref("picker:recent:emoji","[]");let mut keys:Vec<String>=serde_json::from_str(&raw).unwrap_or_default();keys.retain(|old|old!=key);keys.insert(0,key.into());keys.truncate(512);
        let tx=self.db.unchecked_transaction()?;tx.execute("INSERT INTO preferences(key,value) VALUES('picker:recent:emoji',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[serde_json::to_string(&keys).map_err(|_|rusqlite::Error::InvalidQuery)?])?;touch_picker(&tx)?;tx.commit()
    }
    pub fn record_emoji_recent(&self, emoji: &str) -> rusqlite::Result<()> {
        self.record_emoji_usage(emoji, USAGE)?;
        self.record_picker_recent(&format!("emoji:{emoji}"))
    }
    pub fn record_reaction_recent(&self, emoji: &str) -> rusqlite::Result<()> {
        self.record_emoji_usage(emoji, REACTION_USAGE)
    }
    fn record_emoji_usage(&self, emoji: &str, key: &str) -> rusqlite::Result<()> {
        let emoji = canonical_emoji(emoji).ok_or(rusqlite::Error::InvalidQuery)?;
        let tx = self.db.unchecked_transaction()?;
        let mut entries = usage(&tx, key)?;
        let count = entries
            .iter()
            .find(|(value, _)| *value == emoji)
            .map(|(_, n)| *n)
            .unwrap_or(0)
            .saturating_add(1);
        entries.retain(|(value, _)| *value != emoji);
        if entries.len() == RECENT_LIMIT {
            entries.pop();
        }
        entries.insert(0, (emoji.clone(), count));
        entries.sort_by(|a, b| b.1.cmp(&a.1));
        let json = serde_json::to_string(&entries).map_err(|_| rusqlite::Error::InvalidQuery)?;
        tx.execute("INSERT INTO preferences(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,json])?;
        tx.commit()
    }
    pub fn set_emoji_favorite(&self, emoji: &str, favorite: bool) -> rusqlite::Result<()> {
        self.set_emoji_preference(FAVORITES, emoji, favorite)
    }
    pub fn set_emoji_pinned(&self, emoji: &str, pinned: bool) -> rusqlite::Result<()> {
        self.set_emoji_preference(PINNED, emoji, pinned)
    }
    fn set_emoji_preference(&self, key: &str, emoji: &str, enabled: bool) -> rusqlite::Result<()> {
        let emoji = canonical_emoji(emoji).ok_or(rusqlite::Error::InvalidQuery)?;
        let transaction = self.db.unchecked_transaction()?;
        let mut values = read(&transaction, key)?;
        if enabled {
            if !values.contains(&emoji) {
                values.push(emoji);
            }
        } else {
            values.retain(|value| value != &emoji);
        }
        let value = serde_json::to_string(&values).map_err(|_| rusqlite::Error::InvalidQuery)?;
        transaction.execute("INSERT INTO preferences(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key,value])?;
        touch_picker(&transaction)?;
        transaction.commit()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quick_reactions_rank_use_separately_from_composed_emoji() {
        let store=Store::open(true).unwrap();
        store.set_emoji_pinned("🐢",true).unwrap();
        let composer=store.emoji_preferences().unwrap().recent;
        store.record_reaction_recent("🔥").unwrap();store.record_reaction_recent("🔥").unwrap();store.record_reaction_recent("🦊").unwrap();
        let prefs=store.emoji_preferences().unwrap();
        assert_eq!(prefs.recent,composer);
        assert_eq!(&prefs.quick_reactions(&[])[..3],["🐢","🔥","🦊"]);
    }
    #[test]
    fn only_user_changes_advance_picker_revision_above_observed_imports(){
        let store=Store::open(true).unwrap();let seen=chrono::Utc::now().timestamp_millis()+1000;
        store.set_pref("picker:observed-revision",&seen.to_string()).unwrap();
        store.import_synced_emoji_preferences(&serde_json::json!({"emoji_favorites":["🔥"]})).unwrap();assert_eq!(store.pref("picker:user-revision","0"),"0");
        store.set_emoji_favorite("❤️",true).unwrap();let changed=store.pref("picker:user-revision","0").parse::<i64>().unwrap();assert!(changed>seen);
        assert!(!store.import_synced_emoji_preferences_at(&serde_json::json!({"emoji_favorites":["😂"]}),Some((changed-1)as u64)).unwrap());assert!(store.emoji_preferences().unwrap().favorites.contains(&"❤️".to_string()));
        assert!(store.import_synced_emoji_preferences_at(&serde_json::json!({"emoji_favorites":["😂"]}),Some((changed+1)as u64)).unwrap());assert_eq!(store.pref("picker:user-revision","0"),changed.to_string());
    }
    #[test]
    fn synced_preferences_preserve_order_and_optional_fields() {
        let store=Store::open(true).unwrap();store.set_emoji_pinned("🔥",true).unwrap();
        store.import_synced_emoji_preferences(&serde_json::json!({"emoji_favorites":["☠️","❤"],"emoji_recent":["🐢","😂"]})).unwrap();
        let prefs=store.emoji_preferences().unwrap();assert_eq!(prefs.favorites,["☠","❤️"]);assert_eq!(prefs.recent,["🐢","😂"]);assert_eq!(prefs.pinned,["🔥"]);
        store.record_picker_recent("pack:me@example.invalid:123").unwrap();store.record_emoji_recent("🔥").unwrap();
        let mixed:Vec<String>=serde_json::from_str(&store.pref("picker:recent:emoji","[]")).unwrap();assert_eq!(&mixed[..2],["emoji:🔥","pack:me@example.invalid:123"]);
        let before=store.emoji_preferences().unwrap().recent;store.import_synced_emoji_preferences(&serde_json::json!({"emoji_favorites":[]})).unwrap();let prefs=store.emoji_preferences().unwrap();assert!(prefs.favorites.is_empty());assert_eq!(prefs.pinned,["🔥"]);assert_eq!(prefs.recent,before);
    }
    #[test]
    fn global_preferences_canonical_order_and_independent_pin_favorite_updates() {
        let db = Store::open(true).unwrap();
        db.set_emoji_favorite("❤", true).unwrap();
        db.set_emoji_favorite("❤️", true).unwrap();
        db.set_emoji_favorite("🐢", true).unwrap();
        db.set_emoji_pinned("🔥", true).unwrap();
        assert!(db.set_emoji_favorite("not an emoji", true).is_err());
        let default_recent = db.emoji_preferences().unwrap().recent;
        assert_eq!(default_recent.first().map(String::as_str), Some("😂"));
        for _ in 0..40 {
            db.record_emoji_recent("🔥").unwrap();
        }
        assert_eq!(
            db.emoji_preferences()
                .unwrap()
                .recent
                .first()
                .map(String::as_str),
            Some("🔥")
        );
        assert!(db.record_emoji_recent("not an emoji").is_err());
        for value in 0x1f600..0x1f660 {
            if let Some(value) = char::from_u32(value) {
                let _ = db.record_emoji_recent(&value.to_string());
            }
        }
        assert_eq!(db.emoji_preferences().unwrap().recent.len(), 48);
        let preferences = db.emoji_preferences().unwrap();
        assert_eq!(preferences.favorites, ["❤️", "🐢"]);
        let quick = preferences.quick_reactions(&["🦊 2".into(), "❤ 3".into()]);
        assert_eq!(&quick[..3], ["🔥", "❤️", "🐢"]);
        assert_eq!(
            quick.iter().filter(|emoji| emoji.as_str() == "❤️").count(),
            1
        );
        assert_eq!(quick.last().unwrap(), "🦊");
        db.set_emoji_favorite("❤️", false).unwrap();
        assert_eq!(db.emoji_preferences().unwrap().pinned, ["🔥"]);
        assert_eq!(db.emoji_preferences().unwrap().favorites, ["🐢"]);
        db.save_account(&crate::model::Account {
            jid: "owner@example.org".into(),
            host: String::new(),
            port: 5222,
            direct_tls: false,
        })
        .unwrap();
        db.forget("owner@example.org").unwrap();
        assert_eq!(db.emoji_preferences().unwrap().favorites, ["🐢"]);
    }
}
