// SPDX-License-Identifier: GPL-3.0-or-later
//! Removes tracking from links in pasted text.
//!
//! Only the query string is edited, in place: the scheme, host, path, fragment, the order of the
//! remaining parameters and their exact spelling are left as they were, so a cleaned link never
//! changes meaning because of re-encoding. A parameter is removed only when it is known to be
//! tracking, never because it merely looks unfamiliar.
use adw::prelude::*;
use gtk::glib;
use std::{cell::Cell, rc::Rc};

pub const PREFERENCE: &str = "clean_pasted_links";

/// Removed on every site.
const EVERYWHERE: &[&str] = &[
    "fbclid", "gclid", "gclsrc", "dclid", "gbraid", "wbraid", "gad_source", "gad_campaignid",
    "srsltid", "msclkid", "yclid", "twclid", "ttclid", "li_fat_id", "mc_eid", "mc_cid", "igshid",
    "mkt_tok", "_hsenc", "_hsmi", "hsctatracking", "vero_id", "vero_conv", "oly_enc_id",
    "oly_anon_id", "rb_clickid", "s_cid", "wickedid", "ref_src", "ref_url", "_ga", "_gl",
    "mibextid", "__tn__", "__cft__[0]",
];
/// Removed on every site when the name starts with one of these.
const PREFIXES: &[&str] = &["utm_", "pk_", "mtm_", "piwik_", "hsa_"];

/// Removed only on the listed hosts (and their subdomains), where the name is also used for
/// something else elsewhere.
const PER_SITE: &[(&[&str], &[&str])] = &[
    (&["youtube.com", "youtu.be"], &["si", "feature", "pp"]),
    (&["spotify.com"], &["si", "nd", "dlsi"]),
    (&["twitter.com", "x.com"], &["s", "t"]),
    (&["instagram.com"], &["igsh"]),
    (&["reddit.com", "redd.it"], &["share_id", "rdt"]),
    (
        &["tiktok.com"],
        &[
            "_t", "_r", "is_from_webapp", "sender_device", "sender_web_id", "share_app_id",
            "share_link_id", "tt_from", "u_code", "user_id", "timestamp",
        ],
    ),
    (
        &["amazon.com", "amazon.de", "amazon.co.uk", "amazon.fr", "amazon.it", "amazon.es",
          "amazon.ca", "amazon.co.jp", "amazon.nl", "amazon.pl", "amzn.to"],
        &["tag", "ref", "ref_", "linkcode", "linkid", "qid", "sr", "dib", "dib_tag", "content-id"],
    ),
];
const PER_SITE_PREFIXES: &[(&[&str], &[&str])] =
    &[(&["amazon.com", "amazon.de", "amazon.co.uk", "amazon.fr", "amazon.it", "amazon.es",
         "amazon.ca", "amazon.co.jp", "amazon.nl", "amazon.pl"], &["pf_rd_", "pd_rd_"])];

fn on_host(host: &str, hosts: &[&str]) -> bool {
    hosts
        .iter()
        .any(|site| host == *site || host.strip_suffix(site).is_some_and(|rest| rest.ends_with('.')))
}

fn tracking(link: &str, host: &str, name: &str) -> bool {
    crate::link_rules::downloaded_strips(link, name) || built_in(host, name)
}

fn built_in(host: &str, name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    EVERYWHERE.contains(&name.as_str())
        || PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        || PER_SITE
            .iter()
            .any(|(hosts, names)| on_host(host, hosts) && names.contains(&name.as_str()))
        || PER_SITE_PREFIXES.iter().any(|(hosts, prefixes)| {
            on_host(host, hosts) && prefixes.iter().any(|prefix| name.starts_with(prefix))
        })
}

fn host_of(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    // A link with credentials is left alone: it is not an ordinary shared link.
    if authority.contains('@') {
        return None;
    }
    let host = authority.rsplit_once(':').map_or(authority, |(host, port)| {
        if port.bytes().all(|b| b.is_ascii_digit()) { host } else { authority }
    });
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// One link without trailing punctuation. `None` when nothing was removed.
fn clean_link(link: &str) -> Option<String> {
    let host = host_of(link)?;
    let (before_fragment, fragment) = match link.split_once('#') {
        Some((before, fragment)) => (before, Some(fragment)),
        None => (link, None),
    };
    let (base, query) = before_fragment.split_once('?')?;
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let name = pair.split('=').next().unwrap_or("");
            let decoded = percent_encoding::percent_decode_str(name).decode_utf8_lossy();
            pair.is_empty() || !tracking(link, &host, &decoded)
        })
        .filter(|pair| !pair.is_empty())
        .collect();
    if kept.len() == query.split('&').filter(|pair| !pair.is_empty()).count() {
        return None;
    }
    let mut cleaned = base.to_owned();
    if !kept.is_empty() {
        cleaned.push('?');
        cleaned.push_str(&kept.join("&"));
    }
    if let Some(fragment) = fragment {
        cleaned.push('#');
        cleaned.push_str(fragment);
    }
    Some(cleaned)
}

/// Characters that end a sentence or close a bracket around a link, not part of it.
fn trailing(link: &str) -> usize {
    let mut end = link.len();
    while let Some(last) = link[..end].chars().next_back() {
        let drop = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '>' | ']' | '}' => true,
            ')' => link[..end].matches('(').count() < link[..end].matches(')').count(),
            _ => false,
        };
        if !drop {
            break;
        }
        end -= last.len_utf8();
    }
    end
}

/// `text` with the tracking removed from every http(s) link in it; the rest is unchanged.
/// Returns `None` when there was nothing to remove.
pub fn clean_text(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    let mut word_start = 0;
    let mut flush = |out: &mut String, word: &str| {
        // A link may follow an opening bracket or quote: `(https://…)`, `<https://…>`.
        let lead = word
            .find("http://")
            .into_iter()
            .chain(word.find("https://"))
            .min()
            .filter(|at| word[..*at].chars().all(|c| matches!(c, '(' | '<' | '[' | '"' | '\'')))
            .unwrap_or(usize::MAX);
        if lead == usize::MAX {
            out.push_str(word);
            return;
        }
        let (head, rest) = word.split_at(lead);
        let end = trailing(rest);
        let (link, tail) = rest.split_at(end);
        out.push_str(head);
        match clean_link(link) {
            Some(cleaned) => {
                out.push_str(&cleaned);
                changed = true;
            }
            None => out.push_str(link),
        }
        out.push_str(tail);
    };
    for (index, c) in text.char_indices() {
        if c.is_whitespace() {
            flush(&mut out, &text[word_start..index]);
            out.push(c);
            word_start = index + c.len_utf8();
        }
    }
    flush(&mut out, &text[word_start..]);
    changed.then_some(out)
}

/// Pasting text into the composer inserts it with the tracking removed from its links, when the
/// preference is on. Anything else (images, files, other text) pastes exactly as before.
pub fn attach(ui: &Rc<crate::ui::Ui>) {
    ui.start_link_rule_updates();
    let weak = Rc::downgrade(ui);
    // Set while the default paste is replayed, so that one is not intercepted again.
    let replay = Rc::new(Cell::new(false));
    ui.composer.connect_paste_clipboard(move |view| {
        if replay.get() {
            return;
        }
        let Some(ui) = weak.upgrade() else { return };
        let clipboard = view.clipboard();
        let formats = clipboard.formats();
        if !view.is_editable()
            || !formats.contain_mime_type("text/plain;charset=utf-8") && !formats.contains_type(String::static_type())
            || formats.contains_type(gtk::gdk::FileList::static_type())
            || formats.contains_type(gtk::gdk::Texture::static_type())
            || formats.mime_types().iter().any(|mime| mime.starts_with("image/"))
            || ui.store.pref(PREFERENCE, "true") != "true"
        {
            return;
        }
        view.stop_signal_emission_by_name("paste-clipboard");
        let notice = Rc::downgrade(&ui);
        let view = view.downgrade();
        let replay = replay.clone();
        glib::spawn_future_local(async move {
            let text = glib::future_with_timeout(
                std::time::Duration::from_secs(5),
                clipboard.read_text_future(),
            )
            .await;
            let Some(view) = view.upgrade() else { return };
            let text = match text {
                Ok(Ok(Some(text))) => text,
                // Could not read it as text: let GTK paste it the way it always did.
                _ => {
                    replay.set(true);
                    view.emit_by_name::<()>("paste-clipboard", &[]);
                    replay.set(false);
                    return;
                }
            };
            let cleaned = clean_text(&text);
            let buffer = view.buffer();
            buffer.begin_user_action();
            buffer.delete_selection(true, view.is_editable());
            buffer.insert_at_cursor(cleaned.as_deref().unwrap_or(&text));
            buffer.end_user_action();
            view.scroll_mark_onscreen(&buffer.get_insert());
            if cleaned.is_some() {
                if let Some(ui) = notice.upgrade() {
                    ui.notice("Removed tracking from the pasted link");
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(text: &str) -> String {
        clean_text(text).unwrap_or_else(|| text.to_owned())
    }

    #[test]
    fn removes_known_tracking_and_keeps_everything_else_byte_for_byte() {
        assert_eq!(
            clean("https://example.org/a/b?id=7&utm_source=x&utm_medium=y&page=2#top"),
            "https://example.org/a/b?id=7&page=2#top"
        );
        // Spelling, order and encoding of the kept parameters are untouched.
        assert_eq!(
            clean("https://example.org/s?q=a%20b+c&fbclid=abc&z=%E2%9C%93&A=1"),
            "https://example.org/s?q=a%20b+c&z=%E2%9C%93&A=1"
        );
        // The question mark goes when nothing is left; the fragment stays.
        assert_eq!(clean("https://example.org/p?utm_campaign=x&gclid=1#frag"), "https://example.org/p#frag");
        assert_eq!(clean("http://example.org?fbclid=1"), "http://example.org");
        // Case of the name does not matter, a value-less flag still counts.
        assert_eq!(clean("https://example.org/?UTM_Source=x&keep"), "https://example.org/?keep");
    }

    #[test]
    fn leaves_clean_and_unknown_links_alone() {
        for link in [
            "https://example.org/",
            "https://example.org/?id=1&ref=home&source=mail",
            "https://example.org/?utmx=1&mutm_source=1",
            "https://example.org/a#utm_source=kept-in-fragment",
            "ftp://example.org/?utm_source=x",
            "https://user:pw@example.org/?utm_source=x",
            "not a link ?utm_source=x",
        ] {
            assert_eq!(clean_text(link), None, "{link}");
        }
    }

    #[test]
    fn site_specific_parameters_only_on_their_sites() {
        assert_eq!(clean("https://youtu.be/abc?si=xyz&t=42"), "https://youtu.be/abc?t=42");
        assert_eq!(
            clean("https://www.youtube.com/watch?v=abc&si=xyz&feature=shared"),
            "https://www.youtube.com/watch?v=abc"
        );
        assert_eq!(clean("https://open.spotify.com/track/1?si=abc"), "https://open.spotify.com/track/1");
        assert_eq!(clean("https://x.com/u/status/1?s=20&t=abc"), "https://x.com/u/status/1");
        assert_eq!(
            clean("https://www.amazon.com/dp/B0?tag=aff-20&pd_rd_w=1&th=1&psc=1"),
            "https://www.amazon.com/dp/B0?th=1&psc=1"
        );
        // The same names mean something else on other sites, and a lookalike host is not the site.
        assert_eq!(clean_text("https://example.org/?si=1&s=2&t=3&tag=x&ref=y"), None);
        assert_eq!(clean_text("https://notyoutube.com/?si=1"), None);
        assert_eq!(clean_text("https://youtube.com.evil.org/?si=1"), None);
    }

    #[test]
    fn only_links_in_the_text_change_and_surroundings_are_kept() {
        assert_eq!(
            clean("look:  https://example.org/?utm_source=x.\nand (https://example.org/p?a=1&fbclid=2), <https://example.org/?gclid=3>!"),
            "look:  https://example.org/.\nand (https://example.org/p?a=1), <https://example.org/>!"
        );
        // A bracket that belongs to the link stays.
        assert_eq!(
            clean("https://en.wikipedia.org/wiki/Rust_(language)?utm_source=x"),
            "https://en.wikipedia.org/wiki/Rust_(language)"
        );
        assert_eq!(clean("no links, just text\twith\ttabs"), "no links, just text\twith\ttabs");
        assert_eq!(clean_text(""), None);
        assert_eq!(clean("a  b\n\n"), "a  b\n\n");
    }
}

#[cfg(test)]
mod paste_tests {
    use super::*;
    use gtk::gio;
    use std::time::{Duration, Instant};

    async fn paste(ui: &Rc<crate::ui::Ui>, text: &str, expect: &str) {
        ui.window.clipboard().set_text(text);
        ui.composer.emit_by_name::<()>("paste-clipboard", &[]);
        let end = Instant::now() + Duration::from_secs(5);
        while ui.composer_text() != expect {
            assert!(Instant::now() < end, "pasted {text:?}, composer holds {:?}", ui.composer_text());
            glib::timeout_future(Duration::from_millis(10)).await;
        }
    }

    #[test]
    #[ignore = "requires a private GTK display and clipboard"]
    fn pasting_cleans_links_inserts_at_the_cursor_and_the_switch_turns_it_off() {
        let app = adw::Application::builder()
            .application_id("com.negzero.LinkCleanerFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::ui::Ui::new(&app, true);
        ui.window.present();
        let buffer = ui.composer.buffer();
        glib::MainContext::default().block_on(async {
            paste(&ui, "https://example.org/a?id=1&utm_source=x&fbclid=2", "https://example.org/a?id=1").await;
            // Plain text and clean links paste unchanged.
            buffer.set_text("");
            paste(&ui, "just text\nsecond line", "just text\nsecond line").await;
            // A selection is replaced and the text goes in at the cursor.
            buffer.set_text("before SELECTED after");
            buffer.select_range(&buffer.iter_at_offset(7), &buffer.iter_at_offset(15));
            paste(&ui, "https://youtu.be/abc?si=zzz&t=5", "before https://youtu.be/abc?t=5 after").await;
            // Switched off: pasted exactly as copied.
            ui.store.set_pref(PREFERENCE, "false").unwrap();
            buffer.set_text("");
            paste(&ui, "https://example.org/?utm_source=x", "https://example.org/?utm_source=x").await;
            ui.window.close();
        });
    }
}
