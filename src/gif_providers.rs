// SPDX-License-Identifier: GPL-3.0-or-later
//! Unified GIF provider layer: request building, response parsing and URL policy for GIPHY,
//! KLIPY and Gifbox. Pure functions only (no GTK, no network, no storage) so every rule that
//! protects the client is unit-testable. `gifs.rs` performs the I/O.
//!
//! Security model: provider responses are untrusted. Every asset URL must pass [`asset_url`]
//! (https, no credentials/port/fragment, host on the allowlist, no key-like query pairs), text is
//! stripped of control characters and length-capped, and counts and sizes are bounded.
use crate::gifs::{GifAsset, GifItem, Page};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_PAGE_ITEMS: usize = 25;
pub const MAX_TAGS: usize = 12;
const MAX_TAG_CHARS: usize = 32;
const MAX_URL_BYTES: usize = 2048;
/// Hosts whose own domain and every subdomain may serve GIFs.
const SUFFIX_HOSTS: &[&str] = &[
    "giphy.com",
    "tenor.com",
    "gfycat.com",
    "klipy.com",
    "klipy.co",
    "gifbox.me",
    "imgur.com",
];
/// Hosts allowed exactly, because their parent domains also serve non-media content.
const EXACT_HOSTS: &[&str] = &["cdn.discordapp.com", "media.discordapp.net"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Giphy,
    Klipy,
    Gifbox,
}
impl Provider {
    pub const ALL: [Provider; 3] = [Provider::Giphy, Provider::Klipy, Provider::Gifbox];
    pub fn name(self) -> &'static str {
        match self {
            Self::Giphy => "GIPHY",
            Self::Klipy => "KLIPY",
            Self::Gifbox => "Gifbox",
        }
    }
    /// Secret Service entry name; `giphy` keeps keys saved before multi-provider support.
    pub fn service(self) -> &'static str {
        match self {
            Self::Giphy => "giphy",
            Self::Klipy => "klipy",
            Self::Gifbox => "gifbox",
        }
    }
    pub fn from_service(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.service() == value)
    }
    /// Where the user creates a key; shown next to the key field.
    pub fn key_url(self) -> &'static str {
        match self {
            Self::Giphy => "https://developers.giphy.com/dashboard/",
            Self::Klipy => "https://partner.klipy.com/",
            Self::Gifbox => "https://gifbox.me/settings",
        }
    }
    pub fn id_prefix(self) -> &'static str {
        match self {
            Self::Giphy => "giphy-",
            Self::Klipy => "klipy-",
            Self::Gifbox => "gifbox-",
        }
    }
    pub fn of_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| id.starts_with(p.id_prefix()))
    }
    /// Highest page cursor we follow, so a hostile `next` can never loop forever.
    fn max_depth(self, trending: bool) -> u32 {
        match (self, trending) {
            (Self::Giphy, true) => 499,
            (Self::Giphy, false) => 4999,
            _ => 200,
        }
    }
}

/// A key is a single token of URL-safe characters. KLIPY keys travel in a URL *path*, so this
/// check is also what prevents path injection (`/`, `?`, `..`, `%`).
pub fn valid_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn allowed_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    EXACT_HOSTS.contains(&host.as_str())
        || SUFFIX_HOSTS.iter().any(|root| {
            host == *root
                || host
                    .strip_suffix(root)
                    .and_then(|rest| rest.strip_suffix('.'))
                    .is_some_and(|prefix| prefix.split('.').all(|label| !label.is_empty()))
        })
}

/// Validate and normalize an asset address from a provider response, a saved item or a pasted
/// link. Rejects anything that is not a plain https address on the allowlist.
pub fn asset_url(address: &str) -> Option<Url> {
    if address.contains('#') || address.len() > MAX_URL_BYTES {
        return None;
    }
    let url = crate::link_previews::safe_url(address).ok()?;
    if url.port().is_some() || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    if !allowed_host(url.host_str()?) {
        return None;
    }
    // Provider credentials must never ride along inside a stored or fetched asset address.
    let secretive = |key: &str| {
        let key = key.to_ascii_lowercase();
        matches!(
            key.as_str(),
            "api_key" | "apikey" | "key" | "token" | "access_token" | "client_key" | "app_key"
        )
    };
    if url.query_pairs().any(|(key, _)| secretive(&key)) {
        return None;
    }
    Some(url)
}

/// A user-pasted link must additionally name a GIF file directly: nothing is scraped from pages.
pub fn sanitize_link(input: &str) -> Option<Url> {
    let url = asset_url(input.trim())?;
    let path = url.path().to_ascii_lowercase();
    path.ends_with(".gif").then_some(url)
}

fn clean_text(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Tags are search metadata: lowercase, single-line, short, de-duplicated and bounded.
pub fn clean_tags<'a>(raw: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for tag in raw {
        let tag = clean_text(tag, MAX_TAG_CHARS).to_lowercase();
        let tag = tag.trim_start_matches('#').trim().to_owned();
        if tag.is_empty() || tags.contains(&tag) {
            continue;
        }
        tags.push(tag);
        if tags.len() == MAX_TAGS {
            break;
        }
    }
    tags
}

fn number(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}
fn asset_from(url: &Value, width: Option<u64>, height: Option<u64>, size: Option<u64>) -> Option<GifAsset> {
    let url = asset_url(url.as_str()?)?;
    let width = u32::try_from(width?).ok()?;
    let height = u32::try_from(height?).ok()?;
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return None;
    }
    Some(GifAsset {
        url: Some(url.to_string()),
        path: None,
        width,
        height,
        size: size.unwrap_or(0),
        sha256: None,
    })
}
fn item_id(provider: Provider, raw: &Value) -> Option<String> {
    let id = match raw {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    let valid = !id.is_empty()
        && id.encode_utf16().count() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    valid.then(|| format!("{}{id}", provider.id_prefix()))
}
fn tags_of(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|tags| clean_tags(tags.iter().filter_map(Value::as_str)))
        .unwrap_or_default()
}

fn parse_giphy(response: &Value, trending: bool) -> Option<Page> {
    let data = response.get("data")?.as_array()?;
    let mut page = Page::default();
    for gif in data.iter().take(MAX_PAGE_ITEMS) {
        let (Some(id), Some(images)) = (item_id(Provider::Giphy, gif.get("id")?), gif.get("images"))
        else {
            continue;
        };
        let asset = |value: &Value| {
            asset_from(
                value.get("url")?,
                number(value.get("width")),
                number(value.get("height")),
                number(value.get("size")),
            )
        };
        let Some(original) = images.get("original").and_then(asset) else {
            continue;
        };
        let preview = images
            .get("fixed_width")
            .and_then(asset)
            .unwrap_or_else(|| original.clone());
        page.items.push(GifItem {
            id,
            title: clean_text(gif.get("title").and_then(Value::as_str).unwrap_or_default(), 256),
            tags: tags_of(gif.get("tags")),
            original,
            preview,
            ..Default::default()
        });
    }
    if let Some(pagination) = response.get("pagination") {
        let offset = number(pagination.get("offset")).unwrap_or(0);
        let count = number(pagination.get("count")).unwrap_or(data.len() as u64);
        if let Some(next) = offset.checked_add(count) {
            let total = number(pagination.get("total_count")).unwrap_or(next);
            if !data.is_empty()
                && next > offset
                && next < total
                && next <= u64::from(Provider::Giphy.max_depth(trending))
            {
                page.next = Some(next.to_string());
            }
        }
    }
    Some(page)
}

/// KLIPY nests files as `file.{hd,md,sm,xs}.{gif,webp,mp4,...}.{url,width,height,size}`.
fn parse_klipy(response: &Value, trending: bool) -> Option<Page> {
    if response.get("result").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let body = response.get("data")?;
    let list = body.get("data").unwrap_or(body).as_array()?;
    let mut page = Page::default();
    for gif in list.iter().take(MAX_PAGE_ITEMS) {
        let Some(id) = gif.get("id").and_then(|id| item_id(Provider::Klipy, id)) else {
            continue;
        };
        let file = gif.get("file");
        let tier = |names: &[&str]| {
            names.iter().find_map(|name| {
                let gif = file?.get(name)?.get("gif")?;
                asset_from(
                    gif.get("url")?,
                    number(gif.get("width")),
                    number(gif.get("height")),
                    number(gif.get("size")),
                )
            })
        };
        let Some(original) = tier(&["hd", "md", "sm"]) else {
            continue;
        };
        let preview = tier(&["sm", "xs", "md"]).unwrap_or_else(|| original.clone());
        page.items.push(GifItem {
            id,
            title: clean_text(gif.get("title").and_then(Value::as_str).unwrap_or_default(), 256),
            tags: tags_of(gif.get("tags")),
            original,
            preview,
            ..Default::default()
        });
    }
    let current = number(body.get("current_page")).unwrap_or(1);
    if body.get("has_next").and_then(Value::as_bool) == Some(true)
        && !list.is_empty()
        && let Some(next) = current.checked_add(1)
        && next <= u64::from(Provider::Klipy.max_depth(trending))
    {
        page.next = Some(next.to_string());
    }
    Some(page)
}

/// Gifbox's compatibility API follows the Tenor v2 schema: `results[].media_formats.<name>`
/// with `url`, `dims` and `size`, and an opaque `next` cursor.
fn parse_gifbox(response: &Value, _trending: bool) -> Option<Page> {
    let results = response.get("results")?.as_array()?;
    let mut page = Page::default();
    for gif in results.iter().take(MAX_PAGE_ITEMS) {
        let Some(id) = gif.get("id").and_then(|id| item_id(Provider::Gifbox, id)) else {
            continue;
        };
        let formats = gif.get("media_formats");
        let format = |names: &[&str]| {
            names.iter().find_map(|name| {
                let media = formats?.get(name)?;
                let dims = media.get("dims")?.as_array()?;
                asset_from(
                    media.get("url")?,
                    number(dims.first()),
                    number(dims.get(1)),
                    number(media.get("size")),
                )
            })
        };
        let Some(original) = format(&["gif", "mediumgif"]) else {
            continue;
        };
        let preview = format(&["tinygif", "nanogif", "mediumgif"]).unwrap_or_else(|| original.clone());
        let title = gif
            .get("content_description")
            .or_else(|| gif.get("title"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        page.items.push(GifItem {
            id,
            title: clean_text(title, 256),
            tags: tags_of(gif.get("tags")),
            original,
            preview,
            ..Default::default()
        });
    }
    page.next = response
        .get("next")
        .and_then(Value::as_str)
        .filter(|cursor| {
            !results.is_empty()
                && !cursor.is_empty()
                && cursor.len() <= 128
                && cursor.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'='))
        })
        .map(str::to_owned);
    Some(page)
}

pub fn parse_page(provider: Provider, bytes: &[u8], trending: bool) -> Option<Page> {
    let response: Value = serde_json::from_slice(bytes).ok()?;
    match provider {
        Provider::Giphy => parse_giphy(&response, trending),
        Provider::Klipy => parse_klipy(&response, trending),
        Provider::Gifbox => parse_gifbox(&response, trending),
    }
}

/// A page cursor is the provider's own continuation token. Numeric cursors are bounded.
pub fn valid_cursor(provider: Provider, trending: bool, cursor: &str) -> bool {
    match provider {
        Provider::Gifbox => {
            !cursor.is_empty()
                && cursor.len() <= 128
                && cursor.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'='))
        }
        _ => cursor
            .parse::<u32>()
            .is_ok_and(|n| n <= provider.max_depth(trending)),
    }
}

/// Build the request URL. The key is only ever placed where the provider's API expects it;
/// `customer` is an opaque per-install identifier for KLIPY (never the account address).
pub fn request_url(
    provider: Provider,
    key: &str,
    query: &str,
    cursor: Option<&str>,
    customer: &str,
) -> Option<Url> {
    if !valid_key(key) {
        return None;
    }
    let trending = query.is_empty();
    if let Some(cursor) = cursor
        && !valid_cursor(provider, trending, cursor)
    {
        return None;
    }
    let mut url = match provider {
        Provider::Giphy => Url::parse(&format!(
            "https://api.giphy.com/v1/gifs/{}",
            if trending { "trending" } else { "search" }
        )),
        Provider::Klipy => Url::parse(&format!(
            "https://api.klipy.com/api/v1/{key}/gifs/{}",
            if trending { "trending" } else { "search" }
        )),
        Provider::Gifbox => Url::parse(&format!(
            "https://compat.gifbox.me/v2/{}",
            if trending { "featured" } else { "search" }
        )),
    }
    .ok()?;
    {
        let mut values = url.query_pairs_mut();
        match provider {
            Provider::Giphy => {
                values
                    .append_pair("api_key", key)
                    .append_pair("limit", "25")
                    .append_pair("offset", cursor.unwrap_or("0"))
                    .append_pair("rating", "r");
            }
            Provider::Klipy => {
                values
                    .append_pair("per_page", "24")
                    .append_pair("page", cursor.unwrap_or("1"))
                    .append_pair("customer_id", customer)
                    .append_pair("content_filter", "medium")
                    .append_pair("format_filter", "gif");
            }
            Provider::Gifbox => {
                values
                    .append_pair("key", key)
                    .append_pair("limit", "24")
                    .append_pair("media_filter", "gif,tinygif,mediumgif");
                if let Some(cursor) = cursor {
                    values.append_pair("pos", cursor);
                }
            }
        }
        if !trending {
            values.append_pair("q", query);
        }
    }
    Some(url)
}

/// Favorites are organised by one user-chosen category each. Tags only *suggest* categories:
/// a tag is offered once at least `MIN_SUPPORT` favorites share it, and at most `MAX_SUGGESTIONS`
/// are shown, so the list can never grow into dozens of near-empty groups.
pub const MIN_SUPPORT: usize = 3;
pub const MAX_SUGGESTIONS: usize = 6;
pub const MAX_CATEGORIES: usize = 24;

pub fn suggest_categories(favorites: &[GifItem]) -> Vec<(String, usize)> {
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for item in favorites {
        for tag in &item.tags {
            *counts.entry(tag).or_default() += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = counts
        .into_iter()
        .filter(|(_, n)| *n >= MIN_SUPPORT)
        .map(|(tag, n)| (tag.to_owned(), n))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(MAX_SUGGESTIONS);
    ranked
}

pub fn clean_category(name: &str) -> Option<String> {
    let name = clean_text(name, 32);
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_accepts_gif_hosts_and_rejects_lookalikes_and_secrets() {
        for ok in [
            "https://media.giphy.com/media/a/giphy.gif",
            "https://media.tenor.com/x/y.gif",
            "https://i.gfycat.com/a.gif",
            "https://static.klipy.com/a.gif",
            "https://media.gifbox.me/a.gif",
            "https://i.imgur.com/AbC123.gif",
            "https://cdn.discordapp.com/attachments/1/2/a.gif?ex=1&is=2&hm=3",
            "https://media.discordapp.net/attachments/1/2/a.gif",
        ] {
            assert!(asset_url(ok).is_some(), "{ok}");
        }
        for bad in [
            "http://media.giphy.com/a.gif",
            "https://giphy.com.evil.org/a.gif",
            "https://evilgiphy.com/a.gif",
            "https://notklipy.com/a.gif",
            "https://fakeimgur.com/a.gif",
            "https://imgur.com.evil.org/a.gif",
            "https://user@media.giphy.com/a.gif",
            "https://media.giphy.com:444/a.gif",
            "https://media.giphy.com/a.gif#x",
            "https://media.giphy.com/a.gif?api_key=k",
            "https://media.giphy.com/a.gif?Token=k",
            "https://discordapp.com/a.gif",
            "https://attacker.discordapp.com/a.gif",
            "https://127.0.0.1/a.gif",
            "https://.giphy.com/a.gif",
            "https://a..giphy.com/a.gif",
            "javascript:alert(1)",
            "file:///etc/passwd",
        ] {
            assert!(asset_url(bad).is_none(), "{bad}");
        }
        assert!(asset_url(&format!("https://media.giphy.com/{}.gif", "a".repeat(3000))).is_none());
    }

    #[test]
    fn pasted_links_must_be_direct_gif_files() {
        assert!(sanitize_link(" https://media.tenor.com/a/b.gif ").is_some());
        assert!(sanitize_link("https://media.tenor.com/a/b.GIF").is_some());
        assert!(sanitize_link("https://tenor.com/view/funny-cat-12345").is_none());
        assert!(sanitize_link("https://media.tenor.com/a/b.mp4").is_none());
        assert!(sanitize_link("https://evil.example/b.gif").is_none());
        assert!(sanitize_link("https://media.tenor.com/b.gif\n.evil").is_none());
    }

    #[test]
    fn keys_cannot_inject_into_klipy_paths() {
        for bad in ["", "a/b", "a?b", "..", "a%2fb", "a b", "a#b"] {
            assert!(!valid_key(bad), "{bad}");
            assert!(request_url(Provider::Klipy, bad, "", None, "c").is_none());
        }
        let url = request_url(Provider::Klipy, "key_1-x", "cat", Some("2"), "install").unwrap();
        assert_eq!(url.host_str(), Some("api.klipy.com"));
        assert!(url.path().starts_with("/api/v1/key_1-x/gifs/search"));
        assert!(url.query_pairs().any(|(k, v)| k == "q" && v == "cat"));
        assert!(request_url(Provider::Klipy, "k", "", Some("9999"), "c").is_none());
        assert!(request_url(Provider::Giphy, "k", "", Some("-1"), "c").is_none());
        assert!(request_url(Provider::Gifbox, "k", "", Some("a b"), "c").is_none());
    }

    #[test]
    fn query_text_is_encoded_not_interpreted() {
        let url = request_url(Provider::Giphy, "k", "a&api_key=evil#x", None, "c").unwrap();
        let keys: Vec<_> = url.query_pairs().filter(|(k, _)| k == "api_key").collect();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].1, "k");
        assert!(url.fragment().is_none());
    }

    #[test]
    fn giphy_page_keeps_tags_and_drops_bad_items() {
        let body = br##"{"data":[
          {"id":"ok","title":"A\u0007 cat","tags":["Cat","#cat","  funny ",7],"images":{"original":{"url":"https://media.giphy.com/a.gif","width":"2","height":"2","size":"9"}}},
          {"id":"evil","images":{"original":{"url":"https://evil.example/a.gif","width":"2","height":"2"}}},
          {"id":"../x","images":{"original":{"url":"https://media.giphy.com/b.gif","width":"2","height":"2"}}},
          {"id":"big","images":{"original":{"url":"https://media.giphy.com/b.gif","width":"99999","height":"2"}}}],
          "pagination":{"offset":0,"count":4,"total_count":100}}"##;
        let page = parse_page(Provider::Giphy, body, false).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, "giphy-ok");
        assert_eq!(page.items[0].title, "A cat");
        assert_eq!(page.items[0].tags, ["cat", "funny"]);
        assert_eq!(page.next.as_deref(), Some("4"));
    }

    #[test]
    fn klipy_page_parses_nested_files_and_page_cursor() {
        let body = br#"{"result":true,"data":{"data":[{"id":123,"title":"Hi","tags":["wave"],
          "file":{"hd":{"gif":{"url":"https://static.klipy.com/h.gif","width":400,"height":300,"size":5000}},
                  "sm":{"gif":{"url":"https://static.klipy.com/s.gif","width":200,"height":150,"size":900}}}},
          {"id":124,"file":{"hd":{"gif":{"url":"https://evil.example/h.gif","width":4,"height":3}}}}],
          "current_page":1,"per_page":24,"has_next":true}}"#;
        let page = parse_page(Provider::Klipy, body, true).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, "klipy-123");
        assert_eq!(page.items[0].preview.width, 200);
        assert_eq!(page.next.as_deref(), Some("2"));
        assert!(parse_page(Provider::Klipy, br#"{"result":false,"data":{}}"#, true).is_none());
    }

    #[test]
    fn gifbox_page_follows_the_tenor_v2_schema() {
        let body = br#"{"results":[{"id":"77","content_description":"Dance","tags":["dance"],
          "media_formats":{"gif":{"url":"https://media.gifbox.me/g.gif","dims":[320,240],"size":1000},
                           "tinygif":{"url":"https://media.gifbox.me/t.gif","dims":[160,120],"size":100}}}],
          "next":"CAoS"}"#;
        let page = parse_page(Provider::Gifbox, body, false).unwrap();
        assert_eq!(page.items[0].id, "gifbox-77");
        assert_eq!(page.items[0].preview.height, 120);
        assert_eq!(page.next.as_deref(), Some("CAoS"));
        let hostile = br#"{"results":[{"id":"1","media_formats":{}}],"next":"a b/../"}"#;
        assert!(parse_page(Provider::Gifbox, hostile, false).unwrap().next.is_none());
    }

    #[test]
    fn malformed_and_oversized_responses_never_panic() {
        for provider in Provider::ALL {
            for body in [&b""[..], b"null", b"[]", b"{\"data\":5}", b"{\"results\":{}}"] {
                let _ = parse_page(provider, body, false);
            }
        }
        let many: String = (0..100)
            .map(|i| format!(r#"{{"id":"{i}","images":{{"original":{{"url":"https://media.giphy.com/{i}.gif","width":1,"height":1}}}}}}"#))
            .collect::<Vec<_>>()
            .join(",");
        let page = parse_page(Provider::Giphy, format!(r#"{{"data":[{many}]}}"#).as_bytes(), false).unwrap();
        assert_eq!(page.items.len(), MAX_PAGE_ITEMS);
    }

    #[test]
    fn tag_suggestions_stay_few_and_need_support() {
        let item = |tags: &[&str]| GifItem {
            tags: tags.iter().map(|t| t.to_string()).collect(),
            ..Default::default()
        };
        let mut items = vec![];
        for _ in 0..3 {
            items.push(item(&["cat", "funny"]));
        }
        items.push(item(&["rare"]));
        assert_eq!(
            suggest_categories(&items),
            [("cat".to_string(), 3), ("funny".to_string(), 3)]
        );
        let many: Vec<_> = (0..40)
            .flat_map(|i| (0..3).map(move |_| item(&[&format!("t{i:02}")])))
            .collect();
        assert_eq!(suggest_categories(&many).len(), MAX_SUGGESTIONS);
    }

    #[test]
    fn tags_are_normalized_and_bounded() {
        let tags = clean_tags(["A\nB", "a b", &"x".repeat(100)].into_iter().chain((0..30).map(|_| "z")));
        assert_eq!(tags[0], "ab");
        assert_eq!(tags[1], "a b");
        assert_eq!(tags[2].chars().count(), 32);
        assert!(tags.len() <= MAX_TAGS);
        assert!(clean_category("  \u{7} ").is_none());
    }
}
