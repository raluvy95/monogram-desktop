//! TextView completion using GTK's shipped emoji data and native emoji chooser.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::OnceLock,
};

#[derive(Clone)]
pub struct EmojiEntry {
    pub id: String,
    pub text: String,
    pub name: String,
    pub group: u32,
    terms: Vec<String>,
}
static EMOJI: OnceLock<Vec<EmojiEntry>> = OnceLock::new();
static BY_ID: OnceLock<HashMap<String, usize>> = OnceLock::new();

fn normalized(value: &str) -> String {
    value.to_lowercase().replace(['_', '-'], " ")
}
fn index() -> &'static Vec<EmojiEntry> {
    EMOJI.get_or_init(|| {
        // GTK 4's gtkemojichooser.c defines this resource and its GVariant schema.
        let Ok(bytes) = gio::resources_lookup_data(
            "/org/gtk/libgtk/emoji/en.data",
            gio::ResourceLookupFlags::NONE,
        ) else {
            return Vec::new();
        };
        type Item = (Vec<u32>, String, String, Vec<String>, Vec<String>, u32);
        let data = glib::Variant::from_bytes::<Vec<Item>>(&bytes);
        let Some(items) = data.get::<Vec<Item>>() else {
            return Vec::new();
        };
        items
            .into_iter()
            .filter_map(|(codes, name, translation, keywords, annotations, group)| {
                let text: String = codes
                    .into_iter()
                    .filter_map(|code| match code {
                        0 => Some('\u{fe0f}'),
                        0x1f3fb => None,
                        code => char::from_u32(code),
                    })
                    .collect();
                if text.is_empty() {
                    return None;
                }
                let terms = std::iter::once(name.as_str())
                    .chain(std::iter::once(translation.as_str()))
                    .chain(keywords.iter().map(String::as_str))
                    .chain(annotations.iter().map(String::as_str))
                    .map(normalized)
                    .collect();
                Some(EmojiEntry {
                    id: emoji_id(&text),
                    text,
                    name,
                    group,
                    terms,
                })
            })
            .collect()
    })
}

pub fn catalog() -> &'static [EmojiEntry] {
    index().as_slice()
}

pub fn canonical(value: &str) -> String {
    crate::message_actions::canonical_emoji(value).unwrap_or_else(|| value.into())
}

/// Stable picker identity, independent of font and text/emoji presentation.
pub fn emoji_id(value: &str) -> String {
    let points = canonical(value)
        .chars()
        .filter(|c| !matches!(c, '\u{fe0e}' | '\u{fe0f}'))
        .map(|c| format!("{:x}", c as u32))
        .collect::<Vec<_>>()
        .join("-");
    format!("u:{points}")
}

pub fn catalog_entry(value: &str) -> Option<&'static EmojiEntry> {
    let key = emoji_id(value);
    let lookup = BY_ID.get_or_init(|| {
        index()
            .iter()
            .enumerate()
            .map(|(position, entry)| (entry.id.clone(), position))
            .collect()
    });
    lookup.get(&key).and_then(|position| index().get(*position))
}

/// Orders `(match tier, catalog index)` pairs. Usage comes first: the emoji the user has used most
/// leads, even over an exact name (`rank` is its position in their usage list, smaller is more
/// used, `usize::MAX` if never used). Emoji with the same usage keep the usual order: exact name,
/// prefix, then catalog order.
fn order_matches(matches: &mut [(u8, usize)], rank: impl Fn(usize) -> usize) {
    matches.sort_by_cached_key(|&(tier, index)| (rank(index), tier, index));
}

pub fn search(query: &str) -> Vec<EmojiEntry> {
    let query = normalized(query);
    let words: Vec<_> = query.split_whitespace().collect();
    index()
        .iter()
        .filter(|emoji| {
            words.iter().all(|word| {
                emoji.terms.iter().any(|term| term.contains(word)) || emoji.text.contains(word)
            })
        })
        .cloned()
        .collect()
}

/// Discord-style completion: two characters before suggesting, Enter accepts, and a
/// cursor inside a word suppresses suggestions so Enter sends the text as typed.
static DISCORD_STYLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn set_discord_style(enabled: bool) {
    DISCORD_STYLE.store(enabled, std::sync::atomic::Ordering::Relaxed);
}
pub fn discord_style() -> bool {
    DISCORD_STYLE.load(std::sync::atomic::Ordering::Relaxed)
}
fn emoji_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '+')
}

#[derive(Clone, PartialEq, Eq)]
struct Token {
    start: i32,
    end: i32,
    query: String,
    mention: bool,
}
fn token(view: &gtk::TextView) -> Option<Token> {
    let buffer = view.buffer();
    if buffer.selection_bounds().is_some() {
        return None;
    }
    let end = buffer.cursor_position();
    let first = (end - 64).max(0);
    let text = buffer.text(
        &buffer.iter_at_offset(first),
        &buffer.iter_at_offset(end),
        false,
    );
    let colon = text.rfind(':')?;
    let before = &text[..colon];
    if before
        .chars()
        .next_back()
        .is_some_and(|c| c.is_alphanumeric() || matches!(c, ':' | '/' | '_'))
    {
        return None;
    }
    if colon == 0 && first != 0 {
        return None;
    }
    let query = &text[colon + 1..];
    if query.is_empty() || !query.chars().all(emoji_name_char) {
        return None;
    }
    if discord_style() {
        // `:3` and `:P` stay plain text, and a cursor before the last letter bypasses.
        if query.chars().count() < 2 || emoji_name_char(buffer.iter_at_offset(end).char()) {
            return None;
        }
    }
    Some(Token {
        start: first + before.chars().count() as i32,
        end,
        query: normalized(query),
        mention: false,
    })
}

fn mention_token(view: &gtk::TextView) -> Option<Token> {
    let buffer = view.buffer();
    if buffer.selection_bounds().is_some() { return None; }
    let end = buffer.cursor_position();
    let first = (end - 128).max(0);
    let text = buffer.text(&buffer.iter_at_offset(first), &buffer.iter_at_offset(end), false);
    let at = text.rfind('@')?;
    let before = &text[..at];
    if (at == 0 && first != 0) || before.chars().next_back().is_some_and(|c|
        !c.is_whitespace() && !matches!(c, '(' | '[' | '{' | '\'' | '"')) { return None; }
    let query = &text[at + 1..];
    if query.chars().any(char::is_control) { return None; }
    Some(Token { start: first + before.chars().count() as i32, end, query: query.to_lowercase(), mention: true })
}

#[derive(Clone)]
enum Suggestion {
    Emoji(usize),
    Mention(String),
}

pub struct Completion {
    view: glib::WeakRef<gtk::TextView>,
    popover: gtk::Popover,
    list: gtk::ListBox,
    token: RefCell<Option<Token>>,
    matches: RefCell<Vec<Suggestion>>,
    selected: Cell<usize>,
    mentions: Option<Box<dyn Fn() -> Vec<String>>>,
    /// Present in a chat: ranks suggestions by use and counts an accepted emoji as a use.
    ui: Option<std::rc::Weak<crate::ui::Ui>>,
}
impl Completion {
    fn current_token(&self, view: &gtk::TextView) -> Option<Token> {
        if self.mentions.is_some() {
            if let Some(token) = mention_token(view).filter(|token|
                self.mentions.as_ref().is_some_and(|get|
                    get().iter().any(|nick| nick.to_lowercase().starts_with(&token.query)))) {
                return Some(token);
            }
        }
        token(view)
    }
    fn hide(&self) {
        self.popover.popdown();
        self.token.borrow_mut().take();
    }
    fn update(&self) {
        let Some(view) = self.view.upgrade().filter(|view| view.has_focus()) else {
            self.hide();
            return;
        };
        let Some(token) = self.current_token(&view) else {
            self.hide();
            return;
        };
        if self.token.borrow().as_ref() == Some(&token) && self.popover.is_mapped() {
            return;
        }
        let matches = if token.mention {
            let mut names = self.mentions.as_ref().map(|get| get()).unwrap_or_default();
            names.retain(|name| name.to_lowercase().starts_with(&token.query));
            names.sort_by_cached_key(|name| name.to_lowercase());
            names.dedup();
            names.truncate(6);
            names.into_iter().map(Suggestion::Mention).collect::<Vec<_>>()
        } else {
        let Some(data) = EMOJI.get() else {
            self.hide();
            return;
        };
        let mut matches: Vec<_> = data
            .iter()
            .enumerate()
            .filter_map(|(index, emoji)| {
                let name = &emoji.terms[0];
                let score = if name == &token.query {
                    0
                } else if name.starts_with(&token.query) {
                    1
                } else if emoji
                    .terms
                    .iter()
                    .any(|term| term.starts_with(&token.query))
                {
                    2
                } else if emoji.terms.iter().any(|term| {
                    term.split_whitespace()
                        .any(|word| word.starts_with(&token.query))
                }) {
                    3
                } else {
                    return None;
                };
                Some((score, index))
            })
            .collect();
        // Most used first, using the device-wide usage list the picker also keeps.
        let used: std::collections::HashMap<String, usize> = self
            .ui
            .as_ref()
            .and_then(|ui| ui.upgrade())
            .and_then(|ui| ui.store.emoji_preferences().ok())
            .map(|prefs| prefs.recent.into_iter().enumerate().map(|(rank, emoji)| (emoji, rank)).collect())
            .unwrap_or_default();
        order_matches(&mut matches, |index| {
            used.get(&canonical(&data[index].text)).copied().unwrap_or(usize::MAX)
        });
        matches.truncate(6);
        matches.into_iter().map(|(_, index)| Suggestion::Emoji(index)).collect()
        };
        if matches.is_empty() {
            self.hide();
            return;
        }
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        for suggestion in &matches {
            let (icon, name) = match suggestion {
                Suggestion::Emoji(index) => {
                    let emoji = &EMOJI.get().unwrap()[*index];
                    (emoji.text.clone(), emoji.name.clone())
                }
                Suggestion::Mention(nick) => ("@".into(), crate::text_safety::display_nick(nick, false)),
            };
            let row = gtk::ListBoxRow::builder()
                .focusable(false)
                .focus_on_click(false)
                .build();
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            for (value, class) in [(&icon, "title-2"), (&name, "")] {
                let label = gtk::Label::new(Some(value));
                label.set_xalign(0.);
                if token.mention && class.is_empty() {
                    label.set_max_width_chars(32);
                    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                }
                if !class.is_empty() {
                    label.add_css_class(class);
                }
                line.append(&label);
            }
            line.set_margin_top(5);
            line.set_margin_bottom(5);
            line.set_margin_start(10);
            line.set_margin_end(10);
            row.set_child(Some(&line));
            self.list.append(&row);
        }
        self.matches.replace(matches);
        self.selected.set(0);
        self.list.select_row(self.list.row_at_index(0).as_ref());
        let location = view.iter_location(&view.buffer().iter_at_offset(token.end));
        let (x, y) =
            view.buffer_to_window_coords(gtk::TextWindowType::Widget, location.x(), location.y());
        if self.popover.parent().is_none() {
            self.popover.set_parent(&view);
        }
        self.popover.set_pointing_to(Some(&gdk::Rectangle::new(
            x,
            y,
            1,
            location.height().max(1),
        )));
        self.token.replace(Some(token));
        self.popover.popup();
    }
    fn activate(&self, row: usize) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let Some(expected) = self.token.borrow().clone() else {
            return;
        };
        if self.current_token(&view).as_ref() != Some(&expected) {
            self.hide();
            return;
        }
        let Some(suggestion) = self.matches.borrow().get(row).cloned() else {
            return;
        };
        let text = match suggestion {
            Suggestion::Emoji(index) => {
                let Some(emoji) = EMOJI.get().and_then(|data| data.get(index)) else { return; };
                if let Some(ui) = self.ui.as_ref().and_then(|ui| ui.upgrade()) {
                    let used = emoji.text.clone();
                    glib::spawn_future_local(async move {
                        let saved = ui
                            .store
                            .write_snapshot(move |store| store.record_emoji_recent(&used))
                            .await;
                        if saved.is_ok() {
                            crate::emoji_picker_ui::mark_recent_stale(&ui);
                        }
                    });
                }
                emoji.text.clone()
            }
            Suggestion::Mention(nick) => {
                if !self.mentions.as_ref().is_some_and(|get| get().contains(&nick)) {
                    self.hide();
                    return;
                }
                format!("@{nick} ")
            }
        };
        self.hide();
        let buffer = view.buffer();
        buffer.begin_user_action();
        let mut start = buffer.iter_at_offset(expected.start);
        let mut end = buffer.iter_at_offset(expected.end);
        if expected.mention && end.char() == ' ' { end.forward_char(); }
        buffer.delete(&mut start, &mut end);
        buffer.insert(&mut start, &text);
        buffer.end_user_action();
        view.grab_focus();
    }
    pub fn key(&self, key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
        if modifiers.contains(gdk::ModifierType::CONTROL_MASK) && key == gdk::Key::semicolon {
            self.hide();
            if let Some(view) = self.view.upgrade() {
                let _ = view.activate_action("misc.insert-emoji", None);
            }
            return true;
        }
        if !self.popover.is_mapped() || self.token.borrow().is_none() {
            return false;
        }
        match key {
            gdk::Key::Up | gdk::Key::Down => {
                let count = self.matches.borrow().len();
                let next = if key == gdk::Key::Up {
                    (self.selected.get() + count - 1) % count
                } else {
                    (self.selected.get() + 1) % count
                };
                self.selected.set(next);
                self.list
                    .select_row(self.list.row_at_index(next as i32).as_ref());
            }
            gdk::Key::Tab => self.activate(self.selected.get()),
            gdk::Key::Return | gdk::Key::KP_Enter
                if !self.token.borrow().as_ref().is_some_and(|token| token.mention)
                    && discord_style() && !modifiers.contains(gdk::ModifierType::SHIFT_MASK) =>
            {
                self.activate(self.selected.get())
            }
            gdk::Key::Escape => self.hide(),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
pub fn attach(view: &gtk::TextView) -> Rc<Completion> {
    attach_with_mentions(view, None, None)
}

pub fn attach_for_chat(view: &gtk::TextView, ui: &Rc<crate::ui::Ui>) -> Rc<Completion> {
    let weak = Rc::downgrade(ui);
    attach_with_mentions(view, Some(Box::new({ let weak = weak.clone(); move || {
        let Some(ui) = weak.upgrade() else { return Vec::new(); };
        let state = ui.state.borrow();
        let chat = state.current();
        if !chat.group { return Vec::new(); }
        ui.room_rosters.borrow().get(&chat.jid).into_iter().flatten()
            .filter(|member| !member.own && !member.nick.is_empty() && member.nick.chars().count() <= 128
                && crate::text_safety::visible(&member.nick, 128) == member.nick)
            .map(|member| member.nick.clone()).collect()
    }})), Some(weak))
}

fn attach_with_mentions(
    view: &gtk::TextView,
    mentions: Option<Box<dyn Fn() -> Vec<String>>>,
    ui: Option<std::rc::Weak<crate::ui::Ui>>,
) -> Rc<Completion> {
    view.set_input_hints(view.input_hints() | gtk::InputHints::EMOJI);
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .activate_on_single_click(true)
        .focusable(false)
        .build();
    list.add_css_class("emoji-completion-list");
    let popover = gtk::Popover::builder()
        .child(&list)
        .position(gtk::PositionType::Top)
        .autohide(false)
        .has_arrow(false)
        .build();
    popover.add_css_class("emoji-completion-popover");
    let completion = Rc::new(Completion {
        view: view.downgrade(),
        popover,
        list,
        token: RefCell::new(None),
        matches: RefCell::new(Vec::new()),
        selected: Cell::new(0),
        mentions,
        ui,
    });
    let state = completion.clone();
    view.buffer().connect_changed(move |_| state.update());
    let state = completion.clone();
    view.buffer()
        .connect_cursor_position_notify(move |_| state.update());
    let weak = Rc::downgrade(&completion);
    completion.list.connect_row_activated(move |_, row| {
        if let Some(state) = weak.upgrade() {
            state.activate(row.index() as usize);
        }
    });
    let focus = gtk::EventControllerFocus::new();
    let state = completion.clone();
    focus.connect_enter(move |_| state.update());
    let state = completion.clone();
    focus.connect_leave(move |_| state.hide());
    view.add_controller(focus);
    let mapped = Rc::downgrade(&completion);
    view.connect_map(move |_| {
        let mapped = mapped.clone();
        glib::idle_add_local_once(move || {
            if let Some(state) = mapped.upgrade() {
                state.update();
            }
        });
    });
    let popup = completion.popover.downgrade();
    view.connect_unmap(move |_| {
        if let Some(popup) = popup.upgrade() {
            popup.popdown();
            if popup.parent().is_some() {
                popup.unparent();
            }
        }
    });
    if EMOJI.get().is_none() {
        let weak = Rc::downgrade(&completion);
        glib::MainContext::default().spawn_local(async move {
            let _ = gio::spawn_blocking(index).await;
            if let Some(state) = weak.upgrade() {
                state.update();
            }
        });
    }
    completion
}

pub(crate) fn only_emojis(body: &str) -> bool {
    static SEQUENCES: OnceLock<std::collections::HashMap<char, Vec<String>>> = OnceLock::new();
    fn normalized_emoji(text: &str) -> String {
        text.chars()
            .filter(|character| {
                !character.is_whitespace()
                    && *character != '\u{fe0f}'
                    && !('\u{1f3fb}'..='\u{1f3ff}').contains(character)
            })
            .collect()
    }
    let sequences = SEQUENCES.get_or_init(|| {
        let mut by_start = std::collections::HashMap::<char, Vec<String>>::new();
        for entry in catalog() {
            let text = normalized_emoji(&entry.text);
            if let Some(first) = text.chars().next() {
                by_start.entry(first).or_default().push(text);
            }
        }
        for values in by_start.values_mut() {
            values.sort_by_key(|value| std::cmp::Reverse(value.len()));
            values.dedup();
        }
        by_start
    });
    let normalized = normalized_emoji(body);
    if normalized.is_empty() {
        return false;
    }
    let mut rest = normalized.as_str();
    while let Some(first) = rest.chars().next() {
        let Some(matched) = sequences
            .get(&first)
            .and_then(|values| values.iter().find(|value| rest.starts_with(value.as_str())))
        else {
            return false;
        };
        rest = &rest[matched.len()..];
    }
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn most_used_first_even_over_an_exact_name() {
        // (tier, index): index 7 is an exact name, 2 and 5 and 9 are prefix matches.
        let mut matches = vec![(1, 2), (0, 7), (1, 5), (2, 9)];
        // The user has used 9 most, then 5; 2 and 7 never.
        let rank = |index: usize| match index { 9 => 0, 5 => 1, _ => usize::MAX };
        super::order_matches(&mut matches, rank);
        assert_eq!(matches, [(2, 9), (1, 5), (0, 7), (1, 2)]);
        // Nothing used: exact name, prefix, then catalog order.
        super::order_matches(&mut matches, |_| usize::MAX);
        assert_eq!(matches, [(0, 7), (1, 2), (1, 5), (2, 9)]);
    }

    #[test]
    fn stable_ids_ignore_emoji_presentation_and_keep_sequences_distinct() {
        assert_eq!(super::emoji_id("☠"), "u:2620");
        assert_eq!(super::emoji_id("☠"), super::emoji_id("☠️"));
        assert_eq!(super::emoji_id("☠︎"), super::emoji_id("☠️"));
        assert_eq!(super::emoji_id("🏴‍☠"), super::emoji_id("🏴‍☠️"));
        assert_ne!(super::emoji_id("☠"), super::emoji_id("💀"));
        assert_ne!(super::emoji_id("☠"), super::emoji_id("🏴‍☠️"));
    }

    #[test]
    #[ignore = "requires a private native GTK display"]
    fn colon_completion_uses_tab_and_leaves_enter_for_sending() {
        use super::*;
        gtk::init().unwrap();let _=catalog();
        let view=gtk::TextView::new();let completion=attach(&view);
        let window=gtk::Window::builder().default_width(420).default_height(220).child(&view).build();window.present();view.grab_focus();
        glib::MainContext::default().block_on(async {
            glib::timeout_future(std::time::Duration::from_millis(80)).await;
            for value in [":3",":smile"] {
                view.buffer().set_text(value);view.buffer().place_cursor(&view.buffer().end_iter());completion.update();
                glib::timeout_future(std::time::Duration::from_millis(40)).await;
                if value==":smile"{assert!(completion.popover.is_mapped(),"no active suggestion popup");}
                for key in [gdk::Key::Return,gdk::Key::KP_Enter] {
                    assert!(!completion.key(key,gdk::ModifierType::empty()),"Enter consumed by completion");
                    assert_eq!(view.buffer().text(&view.buffer().start_iter(),&view.buffer().end_iter(),false).as_str(),value);
                }
            }
            assert!(completion.key(gdk::Key::Tab,gdk::ModifierType::empty()));
            let value=view.buffer().text(&view.buffer().start_iter(),&view.buffer().end_iter(),false);assert_ne!(value.as_str(),":smile");assert!(!value.is_empty());
        });window.destroy();
    }

    #[test]
    #[ignore = "requires a private native GTK display"]
    fn discord_style_needs_two_characters_accepts_with_enter_and_bypasses_inside_words() {
        use super::*;
        /// The mode is process-global; always restore it, even when an assertion fails.
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                set_discord_style(false);
            }
        }
        gtk::init().unwrap();let _=catalog();
        let _restore=Restore;set_discord_style(true);
        let view=gtk::TextView::new();let completion=attach(&view);
        let window=gtk::Window::builder().default_width(420).default_height(220).child(&view).build();window.present();view.grab_focus();
        let text=|| view.buffer().text(&view.buffer().start_iter(),&view.buffer().end_iter(),false).to_string();
        glib::MainContext::default().block_on(async {
            glib::timeout_future(std::time::Duration::from_millis(80)).await;
            // One character (`:3`, `:s`) stays plain text and Enter is left for sending.
            for value in [":3",":s"] {
                view.buffer().set_text(value);view.buffer().place_cursor(&view.buffer().end_iter());completion.update();
                glib::timeout_future(std::time::Duration::from_millis(40)).await;
                assert!(!completion.popover.is_mapped(),"{value}: suggestion shown before two characters");
                assert!(!completion.key(gdk::Key::Return,gdk::ModifierType::empty()),"{value}: Enter consumed");
                assert_eq!(text(),value);
            }
            // With the cursor before the last letter, Enter sends the text as typed.
            view.buffer().set_text(":smile");
            view.buffer().place_cursor(&view.buffer().iter_at_offset(5));completion.update();
            glib::timeout_future(std::time::Duration::from_millis(40)).await;
            assert!(!completion.popover.is_mapped(),"suggestion shown while the cursor is inside a word");
            assert!(!completion.key(gdk::Key::Return,gdk::ModifierType::empty()),"Enter consumed inside a word");
            assert_eq!(text(),":smile");
            // Two characters at the end of a word: suggest. Shift+Enter is still left alone.
            view.buffer().set_text(":sm");view.buffer().place_cursor(&view.buffer().end_iter());completion.update();
            glib::timeout_future(std::time::Duration::from_millis(40)).await;
            assert!(completion.popover.is_mapped(),"no suggestion after two characters");
            assert!(!completion.key(gdk::Key::Return,gdk::ModifierType::SHIFT_MASK),"Shift+Enter consumed");
            assert_eq!(text(),":sm");
            // Enter accepts the selected suggestion and replaces the token.
            assert!(completion.key(gdk::Key::Return,gdk::ModifierType::empty()),"Enter did not accept");
            let value=text();assert_ne!(value,":sm");assert!(!value.is_empty());assert!(!value.starts_with(':'),"token not replaced: {value:?}");
            // Tab still accepts in this mode too.
            view.buffer().set_text(":smi");view.buffer().place_cursor(&view.buffer().end_iter());completion.update();
            glib::timeout_future(std::time::Duration::from_millis(40)).await;
            assert!(completion.key(gdk::Key::Tab,gdk::ModifierType::empty()),"Tab did not accept");
            assert!(!text().starts_with(':'));
        });window.destroy();
    }

    #[test]
    #[ignore = "requires a native GTK display for its emoji resource"]
    fn emoji_only_matches_sequences_without_matching_text() {
        gtk::init().unwrap();
        for body in ["😅✌️", "👍🏽\n❤️", "👨‍👩‍👧‍👦", "🇵🇱", "1️⃣"]
        {
            assert!(super::only_emojis(body), "{body:?}");
        }
        for body in ["", "  ", "hi 😅", "123", "#", "🏽", "/me 😅"] {
            assert!(!super::only_emojis(body), "{body:?}");
        }
    }
}
