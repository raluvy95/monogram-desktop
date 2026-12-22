// SPDX-License-Identifier: GPL-3.0-or-later
use crate::storage::Store;
use reqwest::Url;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Action {
    Allow,
    Ask,
    Block,
}

// Keep in sync with gif_providers; the regression below checks asset_url's policy.
const GIF_SUFFIXES: &[&str] = &[
    "giphy.com", "tenor.com", "gfycat.com", "klipy.com", "klipy.co", "gifbox.me", "imgur.com",
];
const GIF_EXACT: &[&str] = &["cdn.discordapp.com", "media.discordapp.net"];
const SOCIAL: &[&str] = &[
    "youtube.com", "youtu.be", "x.com", "twitter.com", "facebook.com", "github.com",
    "linkedin.com", "instagram.com",
    // First-party image/video hosts, not generic third-party thumbnail services.
    "ytimg.com", "ggpht.com", "googlevideo.com", "twimg.com", "cdninstagram.com",
    "fbcdn.net", "fbsbx.com", "githubusercontent.com", "githubassets.com", "licdn.com",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rules {
    entries: BTreeMap<String, Action>,
    #[serde(default)]
    fail_closed: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            entries: SOCIAL.iter().chain(GIF_SUFFIXES).chain(GIF_EXACT)
                .map(|domain| ((*domain).into(), Action::Allow)).collect(),
            fail_closed: false,
        }
    }
}

/// Parse a domain, not a URL authority. In particular, do not let URL parsing silently
/// discard credentials, normalize empty labels, map lookalike dots, or accept numeric IPs.
fn domain(input: &str) -> Result<String, String> {
    let invalid = || "Enter a domain name without a URL, path, port or IP address".to_owned();
    if input.is_empty()
        || input.chars().any(|c| !c.is_alphanumeric() && !matches!(c, '.' | '-'))
        || input.split('.').any(|label| label.is_empty())
    {
        return Err(invalid());
    }
    let url = Url::parse(&format!("https://{input}/")).map_err(|_| invalid())?;
    let host = url.host_str().ok_or_else(invalid)?;
    if host.len() > 253 || !host.contains('.') || host.parse::<std::net::IpAddr>().is_ok() {
        return Err(invalid());
    }
    for (original, label) in input.split('.').zip(host.split('.')) {
        if label.is_empty() || label.len() > 63
            || label.starts_with('-') || label.ends_with('-')
            || !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            // IDN labels must remain distinct punycode, not turn full-width/compatibility
            // lookalikes into an existing ASCII allowlisted domain.
            || (!original.is_ascii() && !label.starts_with("xn--"))
        {
            return Err(invalid());
        }
    }
    Ok(host.to_owned())
}

impl Rules {
    pub fn action(&self, address: &str) -> Action {
        if self.fail_closed {
            return Action::Block;
        }
        let Ok(url) = crate::link_previews::safe_url(address) else {
            return Action::Block;
        };
        let Some(host) = url.host_str().and_then(|host| domain(host).ok()) else {
            return Action::Block;
        };
        let mut selected = (0, Action::Ask);
        for (root, action) in &self.entries {
            let matches = host == *root
                || (*action == Action::Block || !GIF_EXACT.contains(&root.as_str()))
                    && host.strip_suffix(root.as_str()).is_some_and(|prefix| prefix.ends_with('.'));
            if matches {
                if *action == Action::Block {
                    return Action::Block;
                }
                if root.len() > selected.0 {
                    selected = (root.len(), *action);
                }
            }
        }
        selected.1
    }

    pub fn entries(&self) -> Vec<(String, Action)> {
        self.entries.iter().map(|(domain, action)| (domain.clone(), *action)).collect()
    }

    pub fn set(&mut self, input: &str, action: Action) -> Result<(), String> {
        self.entries.insert(domain(input)?, action);
        Ok(())
    }

    pub fn remove(&mut self, input: &str) {
        if let Ok(domain) = domain(input) {
            self.entries.remove(&domain);
        }
    }

    pub fn load(store: &Store, owner: &str) -> Self {
        let closed = || Self { entries: BTreeMap::new(), fail_closed: true };
        // Store::pref deliberately swallows DB errors; here only an absent row may
        // seed permissive defaults, never a read error or a malformed saved value.
        let raw = store.db.query_row(
            "SELECT value FROM preferences WHERE key=?",
            [format!("link-previews-sources:{owner}")],
            |row| row.get::<_, String>(0),
        ).optional();
        let raw = match raw {
            Ok(None) => return Self::default(),
            Ok(Some(raw)) => raw,
            Err(_) => return closed(),
        };
        let Ok(saved) = serde_json::from_str::<Self>(&raw) else {
            return closed();
        };
        let mut normalized = BTreeMap::new();
        for (input, action) in saved.entries {
            let Ok(domain) = domain(&input) else { return closed(); };
            if normalized.insert(domain, action).is_some() {
                return closed();
            }
        }
        Self { entries: normalized, fail_closed: saved.fail_closed }
    }

    pub fn save(&self, store: &Store, owner: &str) -> Result<(), String> {
        let value = serde_json::to_string(self).map_err(|error| error.to_string())?;
        store.set_pref(&format!("link-previews-sources:{owner}"), &value)
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_allow_social_and_first_party_images_but_not_helpers() {
        let rules = Rules::default();
        for host in ["youtube.com", "youtu.be", "x.com", "twitter.com", "facebook.com",
            "github.com", "linkedin.com", "instagram.com", "i.ytimg.com", "pbs.twimg.com",
            "video.twimg.com", "scontent.cdninstagram.com", "scontent.fbcdn.net",
            "avatars.githubusercontent.com", "media.licdn.com"] {
            assert_eq!(rules.action(&format!("https://{host}/photo")), Action::Allow, "{host}");
        }
        for host in ["unknown.example", "d.fxtwitter.com", "youtube.com.evil.example",
            "evilgithub.com", "thumbnail.example"] {
            assert_eq!(rules.action(&format!("https://{host}/")), Action::Ask, "{host}");
        }
        for url in ["not a url", "http://youtube.com/", "https://user@youtube.com/",
            "https://127.0.0.1/", "https://bad..example/"] {
            assert_eq!(rules.action(url), Action::Block, "{url}");
        }
    }

    #[test]
    fn gif_defaults_match_asset_policy_without_expanding_it() {
        let mut rules = Rules::default();
        for root in ["giphy.com", "tenor.com", "gfycat.com", "klipy.com", "klipy.co",
            "gifbox.me", "imgur.com", "cdn.discordapp.com", "media.discordapp.net"] {
            for host in [root.to_owned(), format!("sub.{root}")] {
                let url = format!("https://{host}/a.gif");
                let allowed = crate::gif_providers::asset_url(&url).is_some();
                assert_eq!(rules.action(&url) == Action::Allow, allowed, "{url}");
            }
        }
        rules.set("custom.example", Action::Allow).unwrap();
        assert!(crate::gif_providers::asset_url("https://custom.example/a.gif").is_none());
    }

    #[test]
    fn most_specific_rule_wins_except_parent_blocks() {
        let mut rules = Rules::default();
        rules.set("example.org", Action::Allow).unwrap();
        rules.set("private.example.org", Action::Ask).unwrap();
        assert_eq!(rules.action("https://private.example.org/a"), Action::Ask);
        rules.set("example.org", Action::Block).unwrap();
        rules.set("private.example.org", Action::Allow).unwrap();
        assert_eq!(rules.action("https://private.example.org/a"), Action::Block);
        rules.remove("EXAMPLE.ORG");
        assert_eq!(rules.action("https://private.example.org/a"), Action::Allow);
        rules.set("cdn.discordapp.com", Action::Block).unwrap();
        rules.set("sub.cdn.discordapp.com", Action::Allow).unwrap();
        assert_eq!(rules.action("https://sub.cdn.discordapp.com/a.gif"), Action::Block);
    }

    #[test]
    fn domain_input_is_normalized_and_rejects_authority_tricks() {
        let mut rules = Rules::default();
        rules.set("BÜCHER.Example", Action::Allow).unwrap();
        assert_eq!(rules.action("https://xn--bcher-kva.example/a"), Action::Allow);
        for domain in ["", " example.com", "https://example.com", "user@example.com",
            "example.com/path", "example.com:443", "127.0.0.1", "[::1]", "0x7f000001",
            "example..com", ".example.com", "example.com.", "-bad.example",
            "bad-.example", "bad_name.example", "example。com", "ｅxample.com", "example.com?x",
            "example.com#x", "exam\u{200b}ple.com", "localhost"] {
            assert!(rules.set(domain, Action::Allow).is_err(), "{domain}");
        }
        let entries = rules.entries();
        assert!(entries.windows(2).all(|pair| pair[0].0 < pair[1].0));
    }

    #[test]
    fn persisted_rules_are_account_scoped_and_corruption_fails_closed() {
        let store = crate::storage::Store::open(true).unwrap();
        let mut rules = Rules::load(&store, "alice");
        rules.set("youtube.com", Action::Block).unwrap();
        rules.set("custom.example", Action::Allow).unwrap();
        rules.save(&store, "alice").unwrap();
        let restored = Rules::load(&store, "alice");
        assert_eq!(restored.action("https://youtube.com/"), Action::Block);
        assert_eq!(restored.action("https://custom.example/"), Action::Allow);
        assert_eq!(Rules::load(&store, "bob").action("https://youtube.com/"), Action::Allow);
        for raw in ["", "{bad", "null", r#"{"example..com":"Allow"}"#,
            r#"{"entries":{"example..com":"Allow"}}"#,
            r#"{"entries":{"youtube.com":"unexpected"}}"#,
            r#"{"entries":{"YOUTUBE.COM":"Block","youtube.com":"Allow"}}"#] {
            store.set_pref("link-previews-sources:alice", raw).unwrap();
            let closed = Rules::load(&store, "alice");
            assert_eq!(closed.action("https://youtube.com/"), Action::Block, "{raw}");
            assert_eq!(closed.action("https://custom.example/"), Action::Block, "{raw}");
            closed.save(&store, "alice").unwrap();
            assert_eq!(Rules::load(&store, "alice").action("https://youtube.com/"), Action::Block);
        }
    }

    #[test]
    fn database_read_failure_is_not_treated_as_missing_preferences() {
        let store = crate::storage::Store::open(true).unwrap();
        store.db.execute("DROP TABLE preferences", []).unwrap();
        assert_eq!(Rules::load(&store, "alice").action("https://youtube.com/"), Action::Block);
    }
}
