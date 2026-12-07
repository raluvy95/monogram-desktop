// SPDX-License-Identifier: GPL-3.0-or-later
//! Tracking-parameter rules downloaded from ClearURLs (`data.min.json`), added on top of the lists
//! built into `link_cleaner`, which stay in force when the download is off or unavailable.
//!
//! Only the parameter rules (`rules`, `referralMarketing`) are used, each limited to the links its
//! provider's `urlPattern` matches and skipped when an `exceptions` pattern matches. Providers that
//! block whole links (`completeProvider`), raw URL rewriting (`rawRules`) and redirections are
//! ignored: this module only ever removes query parameters. A rule written in a regex dialect the
//! Rust engine lacks is skipped on its own.
use crate::ui::Ui;
use gtk::glib;
use regex::{Regex, RegexBuilder};
use std::{
    rc::Rc,
    sync::{Arc, OnceLock, RwLock},
    time::Duration,
};

/// Preferences → Privacy switch; off until the user turns it on. Off means no request is made and
/// no downloaded list is read or compiled, so only the built-in rules apply.
pub const PREFERENCE: &str = "update_link_rules";

/// Whether the downloaded list may be fetched, stored rules read, or either used.
pub(crate) fn enabled(store: &crate::storage::Store) -> bool {
    store.pref(PREFERENCE, "false") == "true" && store.pref(crate::link_cleaner::PREFERENCE, "true") == "true"
}

/// Stops using a list that is already loaded, for when the switch is turned off.
pub(crate) fn forget() {
    if let Ok(mut current) = CURRENT.write() {
        *current = None;
    }
}
pub const SOURCE: &str = "https://rules2.clearurls.xyz/data.min.json";
const CACHE_KEY: &str = "link_rules_json";
const FETCHED_KEY: &str = "link_rules_fetched";
const REFRESH_SECONDS: i64 = 24 * 3600;
const MAX_BYTES: u64 = 8 * 1024 * 1024;

struct Provider {
    url: Regex,
    exceptions: Vec<Regex>,
    rules: Vec<Regex>,
}

#[derive(Default)]
pub struct Rules {
    providers: Vec<Provider>,
}

static CURRENT: RwLock<Option<Arc<Rules>>> = RwLock::new(None);

fn compile(pattern: &str, anchored: bool) -> Option<Regex> {
    let pattern = if anchored { format!("^(?:{pattern})$") } else { pattern.to_owned() };
    RegexBuilder::new(&pattern).case_insensitive(true).size_limit(1 << 20).build().ok()
}

impl Rules {
    /// `None` when the document is not ClearURLs rule data at all.
    pub fn parse(json: &str) -> Option<Rules> {
        let document: serde_json::Value = serde_json::from_str(json).ok()?;
        let providers = document.get("providers")?.as_object()?;
        let list = |value: Option<&serde_json::Value>, anchored: bool| -> Vec<Regex> {
            value
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .filter_map(|pattern| compile(pattern, anchored))
                .collect()
        };
        let mut out = Vec::new();
        for provider in providers.values() {
            let Some(url) = provider.get("urlPattern").and_then(|v| v.as_str()).and_then(|p| compile(p, false)) else {
                continue;
            };
            let mut rules = list(provider.get("rules"), true);
            rules.extend(list(provider.get("referralMarketing"), true));
            if rules.is_empty() {
                continue;
            }
            out.push(Provider { url, exceptions: list(provider.get("exceptions"), false), rules });
        }
        (!out.is_empty()).then_some(Rules { providers: out })
    }

    /// Whether some provider that covers `link` lists the parameter `name` as tracking.
    pub fn strips(&self, link: &str, name: &str) -> bool {
        self.providers.iter().any(|provider| {
            provider.url.is_match(link)
                && !provider.exceptions.iter().any(|exception| exception.is_match(link))
                && provider.rules.iter().any(|rule| rule.is_match(name))
        })
    }
}

/// Used by `link_cleaner` next to its built-in lists.
pub fn downloaded_strips(link: &str, name: &str) -> bool {
    let rules = CURRENT.read().ok().and_then(|current| current.clone());
    rules.is_some_and(|rules| rules.strips(link, name))
}

fn install(rules: Rules) {
    if let Ok(mut current) = CURRENT.write() {
        *current = Some(Arc::new(rules));
    }
}

fn executor() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("monogram-link-rules")
            .enable_all()
            .build()
            .expect("link rules executor")
    })
}

/// One HTTPS GET with no cookies, referrer or redirects and a size cap; the body or `None`.
async fn download() -> Option<String> {
    executor()
        .spawn(async {
            let client = crate::downloads::https_client_builder().timeout(Duration::from_secs(30)).build().ok()?;
            let response = client.get(SOURCE).send().await.ok()?.error_for_status().ok()?;
            if response.content_length().is_some_and(|length| length > MAX_BYTES) {
                return None;
            }
            let body = response.bytes().await.ok()?;
            if body.len() as u64 > MAX_BYTES {
                return None;
            }
            String::from_utf8(body.to_vec()).ok()
        })
        .await
        .ok()?
}

fn now() -> i64 {
    glib::real_time() / 1_000_000
}

impl Ui {
    /// Loads the cached rules, then refreshes them when they are older than a day. The check
    /// repeats every six hours while the app runs.
    pub(crate) fn start_link_rule_updates(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if let Some(ui) = weak.upgrade() {
                ui.load_cached_link_rules().await;
                ui.refresh_link_rules().await;
            }
        });
        let weak = Rc::downgrade(self);
        glib::timeout_add_seconds_local(6 * 3600, move || {
            let Some(ui) = weak.upgrade() else { return glib::ControlFlow::Break };
            glib::spawn_future_local(async move { ui.refresh_link_rules().await });
            glib::ControlFlow::Continue
        });
    }

    async fn load_cached_link_rules(&self) {
        let cached = self
            .store
            .read_snapshot(|store| Ok(if enabled(store) { store.pref(CACHE_KEY, "") } else { String::new() }))
            .await
            .unwrap_or_default();
        if cached.is_empty() {
            return;
        }
        // Compiling thousands of patterns takes a moment: keep it off the UI thread.
        if let Ok(Some(rules)) = gtk::gio::spawn_blocking(move || Rules::parse(&cached)).await {
            install(rules);
        }
    }

    async fn refresh_link_rules(&self) {
        let (enabled, fetched) = self
            .store
            .read_snapshot(|store| {
                Ok((enabled(store), store.pref(FETCHED_KEY, "0").parse::<i64>().unwrap_or(0)))
            })
            .await
            .unwrap_or((false, 0));
        if !enabled || now() - fetched < REFRESH_SECONDS {
            return;
        }
        let Some(body) = download().await else { return };
        let check = body.clone();
        // Only data that parses into rules replaces what is stored.
        let Ok(Some(rules)) = gtk::gio::spawn_blocking(move || Rules::parse(&check)).await else { return };
        install(rules);
        let stamp = now().to_string();
        let _ = self
            .store
            .write_snapshot(move |store| {
                store.set_pref(CACHE_KEY, &body)?;
                store.set_pref(FETCHED_KEY, &stamp)
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"providers":{
        "globalRules":{"urlPattern":".*","rules":["utm_[a-z]+","fbclid"],"referralMarketing":["ref_"],"exceptions":[]},
        "shop":{"urlPattern":"^https?://(?:[a-z0-9-]+\\.)*?shop\\.example","rules":["tag","(?<=a)b"],"exceptions":["^https://shop\\.example/keep"]},
        "blocked":{"urlPattern":"^https?://evil\\.example","completeProvider":true,"rules":[]}}}"#;

    #[test]
    fn a_new_account_neither_downloads_nor_reads_a_rule_list() {
        let store = crate::storage::Store::open(true).unwrap();
        assert!(!enabled(&store), "off until the user opts in");
        store.set_pref(PREFERENCE, "true").unwrap();
        assert!(enabled(&store));
        store.set_pref(crate::link_cleaner::PREFERENCE, "false").unwrap();
        assert!(!enabled(&store), "cleaning links off turns the list off too");
    }

    #[test]
    fn rules_apply_only_to_their_provider_and_whole_names() {
        let rules = Rules::parse(SAMPLE).unwrap();
        assert!(rules.strips("https://news.example/a?utm_x=1", "utm_source"));
        assert!(rules.strips("https://news.example/a", "ref_"));
        assert!(!rules.strips("https://news.example/a", "utm_source1"), "rules match the whole name");
        assert!(rules.strips("https://shop.example/item", "tag"));
        assert!(!rules.strips("https://news.example/item", "tag"), "provider rules stay on their site");
    }

    #[test]
    fn exceptions_skip_a_provider_and_unsupported_patterns_are_dropped() {
        let rules = Rules::parse(SAMPLE).unwrap();
        assert!(!rules.strips("https://shop.example/keep?tag=1", "tag"));
        assert!(!rules.strips("https://shop.example/item", "b"), "a lookbehind rule is skipped, not guessed");
    }

    #[test]
    fn data_that_is_not_rule_data_is_refused() {
        assert!(Rules::parse("not json").is_none());
        assert!(Rules::parse("{\"providers\":{}}").is_none());
        assert!(Rules::parse("{\"other\":1}").is_none());
    }
}
