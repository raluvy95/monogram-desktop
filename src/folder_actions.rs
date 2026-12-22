use crate::model::{Folder, NEW_FOLDER_NAME};
use crate::ui::Ui;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

/// New index after moving `position` by `delta` in a list of `len`, or `None` when
/// that would leave the list or `delta` is 0.
pub(crate) fn moved_index(position: usize, len: usize, delta: i32) -> Option<usize> {
    if delta == 0 || position >= len {
        return None;
    }
    let target = i64::try_from(position).ok()? + i64::from(delta);
    (0..i64::try_from(len).ok()?)
        .contains(&target)
        .then_some(target as usize)
}

impl Ui {
    /// Moves a visible tab by `delta` places (-1 = left/up). False when it cannot move.
    pub fn move_folder(self: &Rc<Self>, name: &str, delta: i32) -> bool {
        let visible = self.state.borrow().visible_folder_names();
        let Some(position) = visible.iter().position(|n| n == name) else { return false };
        let Some(target) = moved_index(position, visible.len(), delta) else { return false };
        self.reorder_visible_folder(name, target)
    }
    pub fn reorder_visible_folder(self: &Rc<Self>, name: &str, index: usize) -> bool {
        let order = self.state.borrow().folder_order.clone();
        if !self.state.borrow_mut().reorder_visible(name, index) {
            return false;
        }
        if !self.persist() {
            self.state.borrow_mut().folder_order = order;
            return false;
        }
        self.rebuild_folders();
        true
    }
    fn folder_snapshot(&self) -> (std::collections::BTreeMap<String, Folder>, Vec<String>, String) {
        let state = self.state.borrow();
        (state.folders.clone(), state.folder_order.clone(), state.folder.clone())
    }
    fn folder_restore(&self, snapshot: (std::collections::BTreeMap<String, Folder>, Vec<String>, String)) {
        let mut state = self.state.borrow_mut();
        state.folders = snapshot.0;
        state.folder_order = snapshot.1;
        state.folder = snapshot.2;
    }
    pub fn create_folder(self: &Rc<Self>) -> Option<String> {
        let snapshot = self.folder_snapshot();
        let added = {
            let mut state = self.state.borrow_mut();
            let wanted = state.unique_folder_name(NEW_FOLDER_NAME);
            state.add_folder(&wanted).inspect(|name| state.folder = name.clone())
        };
        let name = match added {
            Ok(name) => name,
            Err(message) => {
                self.folder_restore(snapshot);
                self.notice(&message);
                return None;
            }
        };
        if !self.persist() {
            self.folder_restore(snapshot);
            return None;
        }
        self.rebuild_folders();
        self.refresh_chats(None);
        self.begin_folder_rename(&name);
        Some(name)
    }
    pub fn rename_folder(self: &Rc<Self>, old: &str, new: &str) -> bool {
        let snapshot = self.folder_snapshot();
        let result = self.state.borrow_mut().rename_folder(old, new);
        if let Err(message) = result {
            self.notice(&message);
            return false;
        }
        if !self.persist() {
            self.folder_restore(snapshot);
            return false;
        }
        self.rebuild_folders();
        self.refresh_chats(None);
        true
    }
    pub fn update_folder(self: &Rc<Self>, name: &str, change: impl FnOnce(&mut Folder)) -> bool {
        let Some(previous) = self.state.borrow().folders.get(name).cloned() else {
            return false;
        };
        let mut folder = previous.clone();
        change(&mut folder);
        if let Some(message) = Folder::regex_error(&folder.regex) {
            self.notice(&message);
            return false;
        }
        self.state.borrow_mut().folders.insert(name.to_owned(), folder);
        if !self.persist() {
            self.state.borrow_mut().folders.insert(name.to_owned(), previous);
            return false;
        }
        self.rebuild_folders();
        self.refresh_chats(None);
        true
    }
    /// Puts a conversation into a custom group. The open folder view may now include or exclude
    /// chats, so only the chat list is refreshed.
    pub fn add_chat_to_folder(self: &Rc<Self>, folder: &str, chat_id: &str) -> bool {
        let previous = self.state.borrow().folders.clone();
        let result = self.state.borrow_mut().add_chat_to_folder(folder, chat_id);
        if let Err(message) = result {
            self.notice(&message);
            return false;
        }
        if !self.persist() {
            self.state.borrow_mut().folders = previous;
            return false;
        }
        self.refresh_chats(None);
        self.notice(&format!("Added to \u{201c}{folder}\u{201d}"));
        true
    }
    /// Creates the group "<chat title> group" and puts the conversation in it.
    pub fn add_chat_to_new_folder(self: &Rc<Self>, chat_id: &str) -> Option<String> {
        let snapshot = self.folder_snapshot();
        let result = {
            let mut state = self.state.borrow_mut();
            let Some(title) = state.chats.iter().find(|c| c.id == chat_id).map(|c| c.display_name().to_owned()) else {
                drop(state);
                self.notice("Conversation not found");
                return None;
            };
            let wanted = state.new_group_name_for(&title);
            state
                .add_folder(&wanted)
                .and_then(|name| state.add_chat_to_folder(&name, chat_id).map(|()| name))
        };
        let name = match result {
            Ok(name) => name,
            Err(message) => {
                self.folder_restore(snapshot);
                self.notice(&message);
                return None;
            }
        };
        if !self.persist() {
            self.folder_restore(snapshot);
            return None;
        }
        self.rebuild_folders();
        self.refresh_chats(None);
        self.notice(&format!("Added to new group \u{201c}{name}\u{201d}"));
        Some(name)
    }
    pub fn begin_folder_rename(self: &Rc<Self>, name: &str) {
        let weak = Rc::downgrade(self);
        let name = name.to_owned();
        // High priority, so it runs right after the action that created the group. At the
        // default priority the frame clock can starve it, and the tab would start editing late,
        // after a dialog was dismissed or the bar was rebuilt again.
        let work = move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut child = ui.folder_bar.first_child();
            let mut found = None;
            while let Some(widget) = child {
                child = widget.next_sibling();
                if let Ok(button) = widget.downcast::<gtk::ToggleButton>() {
                    if button.widget_name() == name.as_str() {
                        found = Some(button);
                        break;
                    }
                }
            }
            let Some(button) = found else { return };
            // A dialog traps the keyboard focus, and moving it out to the tab makes GTK print
            // critical warnings. With the preferences open (their "Add Group" also calls
            // `create_folder`) the new group keeps its default name and is renamed on that page.
            if ui.window.visible_dialog().is_some() {
                return;
            }
            let weak = Rc::downgrade(&ui);
            let old = name.clone();
            ui.folder_bar.begin_rename(&button, &name, move |result| {
                if let (Some(ui), Some(new)) = (weak.upgrade(), result) {
                    ui.rename_folder(&old, &new);
                }
            });
        };
        let mut work = Some(work);
        glib::idle_add_local_full(glib::Priority::HIGH, move || {
            if let Some(work) = work.take() {
                work();
            }
            glib::ControlFlow::Break
        });
    }
    pub fn set_all_folder_hidden(self: &Rc<Self>, hidden: bool) -> bool {
        let mut state = self.state.borrow_mut();
        if state.all_folder_hidden == hidden {
            return true;
        }
        if hidden && state.visible_folder_names().len() <= 1 {
            drop(state);
            self.notice("Keep at least one folder visible");
            return false;
        }
        let previous = state.all_folder_hidden;
        let selected = state.folder.clone();
        state.all_folder_hidden = hidden;
        if !state.folder_visible(&state.folder) {
            state.folder = state.visible_folder_names()[0].clone();
        }
        drop(state);
        if !self.persist() {
            let mut state = self.state.borrow_mut();
            state.all_folder_hidden = previous;
            state.folder = selected;
            return false;
        }
        self.rebuild_folders();
        self.refresh_chats(None);
        true
    }
    pub fn delete_custom_folder(self: &Rc<Self>, name: &str) -> bool {
        let mut state = self.state.borrow_mut();
        if name == "All" || !state.folders.contains_key(name) {
            return false;
        }
        let folders = state.folders.clone();
        let order = state.folder_order.clone();
        let selected = state.folder.clone();
        let hidden = state.all_folder_hidden;
        state.folders.remove(name);
        state.folder_order.retain(|folder| folder != name);
        if state.visible_folder_names().is_empty() {
            state.all_folder_hidden = false;
        }
        if !state.folder_visible(&state.folder) {
            state.folder = state.visible_folder_names()[0].clone();
        }
        drop(state);
        if !self.persist() {
            let mut state = self.state.borrow_mut();
            state.folders = folders;
            state.folder_order = order;
            state.folder = selected;
            state.all_folder_hidden = hidden;
            return false;
        }
        self.rebuild_folders();
        self.refresh_chats(None);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Chat;

    fn fixture(id: &str) -> Rc<Ui> {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id(format!("com.negzero.MonogramDesktop.{id}"))
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        Ui::new(&app, true)
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn create_folder_adds_numbered_selected_groups_and_add_button() {
        let ui = fixture("FolderCreateFixture");
        assert_eq!(ui.create_folder().as_deref(), Some("New Group"));
        assert_eq!(ui.create_folder().as_deref(), Some("New Group 2"));
        {
            let state = ui.state.borrow();
            assert!(state.folders.contains_key("New Group"));
            assert!(state.folders.contains_key("New Group 2"));
            assert_eq!(state.folder, "New Group 2");
        }
        let last = ui.folder_bar.last_child().unwrap();
        assert!(last.has_css_class("folder-add"));
        assert!(last.is::<gtk::Button>());
    }

    fn settle() {
        let main = gtk::glib::MainContext::default();
        let until = std::time::Instant::now() + std::time::Duration::from_millis(400);
        while std::time::Instant::now() < until {
            main.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn tab(ui: &Rc<Ui>, name: &str) -> gtk::ToggleButton {
        let mut child = ui.folder_bar.first_child();
        while let Some(widget) = child {
            if widget.widget_name() == name {
                return widget.downcast::<gtk::ToggleButton>().unwrap();
            }
            child = widget.next_sibling();
        }
        panic!("no tab named {name}");
    }

    fn descendants(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
        let mut child = root.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            descendants(&widget, out);
            out.push(widget);
        }
    }

    fn parts_of(button: &gtk::ToggleButton) -> (bool, bool) {
        let name = button.widget_name().to_string();
        let mut all = vec![];
        if let Some(child) = button.child() {
            descendants(&child, &mut all);
            all.push(child);
        }
        let image = all.iter().any(|w| w.is::<gtk::Image>());
        let text = all.iter().any(|w| w.downcast_ref::<gtk::Label>().is_some_and(|l| l.text() == name.as_str()));
        (image, text)
    }

    fn styled(ui: &Rc<Ui>, value: &str) {
        ui.store.set_pref(crate::folder_tab_style::PREF_KEY, value).unwrap();
        ui.rebuild_folders();
        settle();
    }

    /// The real control: the "Chat Group Tabs" row in Preferences > Appearance saves the choice and
    /// the tab bar follows at once, with no restart.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn the_preferences_row_switches_the_tabs_and_is_saved() {
        use crate::folder_tab_style::{TabStyle, PREF_KEY};
        let ui = fixture("FolderTabStyleRowFixture");
        ui.window.present();
        settle();
        let name = ui.create_folder().unwrap();
        ui.update_folder(&name, |f| f.icon_name = "starred-symbolic".into());
        ui.preferences();
        settle();
        let dialog = ui
            .dialogs
            .borrow()
            .iter()
            .rev()
            .find_map(|d| d.clone().downcast::<adw::PreferencesDialog>().ok())
            .expect("the preferences dialog");
        let mut all = vec![];
        descendants(dialog.upcast_ref(), &mut all);
        let row = all
            .iter()
            .filter_map(|w| w.downcast_ref::<adw::ComboRow>())
            .find(|r| r.title() == "Chat Group Tabs")
            .expect("the Chat Group Tabs row")
            .clone();
        // The three choices, in the HIG's title case, starting on what is stored (the default).
        let titles: Vec<String> = (0..row.model().unwrap().n_items())
            .map(|i| row.model().unwrap().item(i).and_downcast::<gtk::StringObject>().unwrap().string().to_string())
            .collect();
        assert_eq!(titles, ["Icons and Text", "Icons Only", "Text Only"]);
        assert_eq!(row.selected(), TabStyle::IconAndText.index());
        for (style, expect) in [
            (TabStyle::IconOnly, (true, false)),
            (TabStyle::TextOnly, (false, true)),
            (TabStyle::IconAndText, (true, true)),
        ] {
            row.set_selected(style.index());
            settle();
            assert_eq!(ui.store.pref(PREF_KEY, "both"), style.key(), "{style:?} is saved");
            assert_eq!(parts_of(&tab(&ui, &name)), expect, "{style:?} redraws the tab at once");
        }
        dialog.force_close();
        settle();
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn tab_style_controls_icon_and_text() {
        let ui = fixture("FolderTabStyleFixture");
        ui.window.present();
        settle();
        let name = ui.create_folder().unwrap();
        assert!(ui.update_folder(&name, |f| f.icon_name = "starred-symbolic".into()));
        settle();
        styled(&ui, "both");
        assert_eq!(parts_of(&tab(&ui, &name)), (true, true));
        styled(&ui, "icon");
        let button = tab(&ui, &name);
        assert_eq!(parts_of(&button), (true, false));
        assert_eq!(button.tooltip_text().as_deref(), Some(name.as_str()));
        styled(&ui, "text");
        assert_eq!(parts_of(&tab(&ui, &name)), (false, true));
        // "All" has no icon, so it keeps its text even in icon mode.
        styled(&ui, "icon");
        let (image, text) = parts_of(&tab(&ui, "All"));
        assert!(text && !image);
        // An unknown stored value falls back to icon and text.
        styled(&ui, "bogus");
        assert_eq!(parts_of(&tab(&ui, &name)), (true, true));
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn renaming_an_icon_only_tab_is_clean() {
        let ui = fixture("FolderTabStyleRenameFixture");
        ui.window.present();
        settle();
        let name = ui.create_folder().unwrap();
        assert!(ui.update_folder(&name, |f| f.icon_name = "starred-symbolic".into()));
        styled(&ui, "icon");
        ui.begin_folder_rename(&name);
        settle();
        styled(&ui, "both");
        assert!(ui.state.borrow().folders.contains_key(&name));
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn plus_opens_an_editable_selected_title_and_enter_commits_it() {
        let ui = fixture("FolderInlineEditFixture");
        ui.window.present();
        settle();
        // The "+" button is what the user clicks.
        let plus = ui.folder_bar.last_child().unwrap().downcast::<gtk::Button>().unwrap();
        assert!(plus.has_css_class("folder-add"));
        plus.emit_clicked();
        settle();
        let entry = tab(&ui, "New Group").child().and_downcast::<gtk::Entry>().expect("the new tab's title is editable");
        assert_eq!(entry.text(), "New Group");
        assert_eq!(entry.selection_bounds(), Some((0, "New Group".chars().count() as i32)), "all of it is selected");
        // Typing replaces the selection; Enter takes effect.
        entry.set_text("Family");
        entry.emit_activate();
        settle();
        let state = ui.state.borrow();
        assert!(state.folders.contains_key("Family") && !state.folders.contains_key("New Group"));
        assert_eq!(state.folder, "Family");
    }

    /// Pressing "+" again while the first new title is still being edited rebuilds the bar under
    /// the focused entry. That used to make GTK print `gtk_widget_get_parent: assertion
    /// 'GTK_IS_WIDGET (widget)' failed` in an endless loop; run with `G_DEBUG=fatal-criticals`.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn pressing_plus_again_while_editing_is_clean() {
        let ui = fixture("FolderPlusTwiceFixture");
        ui.window.present();
        settle();
        let plus = || ui.folder_bar.last_child().unwrap().downcast::<gtk::Button>().unwrap();
        plus().emit_clicked();
        settle();
        plus().emit_clicked();
        settle();
        plus().emit_clicked();
        settle();
        let state = ui.state.borrow();
        for name in ["New Group", "New Group 2", "New Group 3"] {
            assert!(state.folders.contains_key(name), "{name} exists");
        }
        drop(state);
        // The bar is still alive and has exactly one "+".
        let mut pluses = 0;
        let mut child = ui.folder_bar.first_child();
        while let Some(widget) = child {
            pluses += widget.has_css_class("folder-add") as i32;
            child = widget.next_sibling();
        }
        assert_eq!(pluses, 1);
    }

    /// "New folder…" in a tab's right-click menu rebuilds the tab bar, destroying the tab the menu
    /// is attached to. That used to abort the app (`instance_of::<Self>(ptr)` in a callback that
    /// cannot unwind). Run with `G_DEBUG=fatal-criticals`.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn new_folder_from_a_tabs_context_menu_survives_the_rebuild() {
        let ui = fixture("FolderContextMenuFixture");
        ui.window.present();
        settle();
        for name in ["All", "Unread"] {
            let anchor = tab(&ui, name);
            let menu = ui.open_context_menu(
                anchor.upcast_ref(),
                &[("New folder…".to_string(), "folder-new".to_string())],
                &[],
                4.0,
                4.0,
            );
            settle();
            // As in the app, nothing but the bar keeps the tab alive: it is freed by the rebuild.
            drop(anchor);
            menu.activate_action("context.activate", Some(&"folder-new".to_variant())).unwrap();
            settle();
            settle();
        }
        let state = ui.state.borrow();
        assert!(state.folders.contains_key("New Group") && state.folders.contains_key("New Group 2"));
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn deselecting_the_title_takes_effect() {
        let ui = fixture("FolderInlineFocusFixture");
        ui.window.present();
        settle();
        ui.create_folder();
        settle();
        let entry = tab(&ui, "New Group").child().and_downcast::<gtk::Entry>().expect("editable title");
        entry.set_text("Friends");
        // Clicking elsewhere (focus moves to the "+" button) is the same as pressing Enter.
        ui.folder_bar.last_child().unwrap().grab_focus();
        settle();
        let state = ui.state.borrow();
        assert!(state.folders.contains_key("Friends") && !state.folders.contains_key("New Group"));
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn rename_folder_updates_selection_and_rejects_bad_names() {
        let ui = fixture("FolderRenameFixture");
        let first = ui.create_folder().unwrap();
        let second = ui.create_folder().unwrap();
        let position = ui.state.borrow().folder_order.iter().position(|n| n == &second).unwrap();
        assert!(ui.rename_folder(&second, "Work"));
        {
            let state = ui.state.borrow();
            assert!(state.folders.contains_key("Work"));
            assert!(!state.folders.contains_key(&second));
            assert_eq!(state.folder, "Work");
            assert_eq!(state.folder_order[position], "Work");
        }
        let before = {
            let state = ui.state.borrow();
            (state.folders.keys().cloned().collect::<Vec<_>>(), state.folder_order.clone(), state.folder.clone())
        };
        assert!(!ui.rename_folder("Work", "All"));
        assert!(!ui.rename_folder("Work", &first));
        assert!(!ui.rename_folder("All", "Everything"));
        let state = ui.state.borrow();
        assert_eq!(
            before,
            (state.folders.keys().cloned().collect::<Vec<_>>(), state.folder_order.clone(), state.folder.clone())
        );
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn update_folder_validates_regex_and_filters_chats() {
        let ui = fixture("FolderUpdateFixture");
        let name = ui.create_folder().unwrap();
        ui.state.borrow_mut().chats.push(Chat {
            id: "zebra-fixture".into(),
            jid: "zebra@fixture.invalid".into(),
            name: "Zebra Fixture".into(),
            ..Default::default()
        });
        assert!(!ui.update_folder(&name, |f| f.regex = "(".into()));
        assert!(ui.state.borrow().folders[&name].regex.is_empty());
        assert!(ui.update_folder(&name, |f| f.regex = "^zebra".into()));
        assert_eq!(ui.state.borrow().folders[&name].regex, "^zebra");
        let state = ui.state.borrow();
        assert!(state.filtered("").iter().any(|c| c.id == "zebra-fixture"));
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn delete_custom_folder_works_after_rename() {
        let ui = fixture("FolderDeleteFixture");
        let name = ui.create_folder().unwrap();
        assert!(ui.rename_folder(&name, "Renamed"));
        assert!(ui.delete_custom_folder("Renamed"));
        let state = ui.state.borrow();
        assert!(!state.folders.contains_key("Renamed"));
        assert!(!state.folder_order.iter().any(|n| n == "Renamed"));
        assert_ne!(state.folder, "Renamed");
    }

    /// The demo data ships its own custom groups ("Unread", "Groups", ...); tests of what the menu
    /// offers start from only the built-in "All" so they decide exactly which groups exist.
    fn only_all(ui: &Rc<Ui>) {
        {
            let mut state = ui.state.borrow_mut();
            state.folders.clear();
            state.folder_order.retain(|n| n == "All");
            state.folder = "All".into();
        }
        ui.rebuild_folders();
    }

    fn menu_chat(id: &str) -> Chat {
        Chat {
            id: id.into(),
            jid: format!("{id}@fixture.invalid"),
            name: format!("Menu {id}"),
            ..Default::default()
        }
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn chat_menu_lists_only_groups_the_chat_is_not_in() {
        let ui = fixture("FolderChatMenuFixture");
        only_all(&ui);
        let chat = menu_chat("menu-chat");
        ui.state.borrow_mut().chats.push(chat.clone());
        let (items, submenus) = ui.chat_menu(&chat);
        assert_eq!(items.len(), 5);
        assert_eq!(items[0], ("Open".to_string(), "chat-open:menu-chat".to_string()));
        assert_eq!(submenus[0].1.len(), 1, "only Add to new group without any group");
        assert_eq!(submenus[0].1[0].1, "chat-newgroup:menu-chat");
        let first = ui.create_folder().unwrap();
        let second = ui.create_folder().unwrap();
        let (items, submenus) = ui.chat_menu(&chat);
        assert_eq!(items.len(), 5);
        assert_eq!(submenus.len(), 1);
        assert_eq!(submenus[0].0, "Add to Group");
        assert_eq!(
            submenus[0].1,
            vec![
                (first.clone(), format!("chat-addgroup:menu-chat\u{1f}{first}"), String::new()),
                (second.clone(), format!("chat-addgroup:menu-chat\u{1f}{second}"), String::new()),
                ("Add to new group".to_string(), "chat-newgroup:menu-chat".to_string(), "list-add-symbolic".to_string()),
            ]
        );
        assert!(ui.add_chat_to_folder(&first, "menu-chat"));
        let (_, submenus) = ui.chat_menu(&chat);
        assert_eq!(submenus[0].1.iter().map(|(n, _, _)| n.as_str()).collect::<Vec<_>>(), [second.as_str(), "Add to new group"]);
        // A group whose type rules already show the chat is not offered.
        assert!(ui.update_folder(&second, |f| f.regex = "^menu".into()));
        let (_, submenus) = ui.chat_menu(&chat);
        assert_eq!(submenus[0].1.len(), 1, "only Add to new group is left");
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn add_chat_to_folder_adds_and_rejects_unknown_groups() {
        let ui = fixture("FolderAddChatFixture");
        ui.state.borrow_mut().chats.push(menu_chat("added-chat"));
        let name = ui.create_folder().unwrap();
        assert!(!ui.state.borrow().filtered("").iter().any(|c| c.id == "added-chat"));
        assert!(ui.add_chat_to_folder(&name, "added-chat"));
        settle();
        let state = ui.state.borrow();
        assert!(state.folders[&name].include.contains("added-chat"));
        assert!(state.filtered("").iter().any(|c| c.id == "added-chat"));
        drop(state);
        let before = ui.state.borrow().folders.clone();
        assert!(!ui.add_chat_to_folder("All", "added-chat"));
        assert!(!ui.add_chat_to_folder("No Such Group", "added-chat"));
        assert_eq!(format!("{:?}", ui.state.borrow().folders), format!("{before:?}"));
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn add_to_group_submenu_in_the_real_menu_adds_the_chat() {
        let ui = fixture("FolderAddMenuFixture");
        ui.window.present();
        settle();
        only_all(&ui);
        ui.state.borrow_mut().chats.push(menu_chat("real-menu-chat"));
        let first = ui.create_folder().unwrap();
        let second = ui.create_folder().unwrap();
        settle();
        let chat = menu_chat("real-menu-chat");
        let (items, submenus) = ui.chat_menu(&chat);
        let anchor = tab(&ui, "All");
        let menu = ui.open_context_menu(anchor.upcast_ref(), &items, &submenus, 4.0, 4.0);
        settle();
        let model = menu.menu_model().unwrap();
        let mut groups = vec![];
        for i in 0..model.n_items() {
            let label = model.item_attribute_value(i, "label", None).and_then(|v| v.get::<String>());
            if label.as_deref() == Some("Add to Group") {
                let sub = model.item_link(i, "submenu").expect("Add to Group is a submenu");
                for j in 0..sub.n_items() {
                    groups.push(sub.item_attribute_value(j, "label", None).unwrap().get::<String>().unwrap());
                }
            }
        }
        assert_eq!(groups, vec![first.clone(), second.clone(), "Add to new group".to_string()]);
        let key = submenus[0].1[0].1.clone();
        menu.activate_action("context.activate", Some(&key.to_variant())).unwrap();
        settle();
        settle();
        let state = ui.state.borrow();
        assert!(state.folders[&first].include.contains("real-menu-chat"));
        assert!(!state.folders[&second].include.contains("real-menu-chat"));
    }

    /// Fires each way a context menu opens on `widget`: 0 right-click, 1 long-press, 2 Menu key,
    /// 3 Shift+F10, by emitting the signal of the controller the component installed.
    fn open_by(widget: &gtk::Widget, route: usize) {
        let controllers = widget.observe_controllers();
        for i in 0..controllers.n_items() {
            let Some(controller) = controllers.item(i).and_downcast::<gtk::EventController>() else { continue };
            match route {
                0 => {
                    if let Some(click) = controller.downcast_ref::<gtk::GestureClick>().filter(|c| c.button() == 3) {
                        click.emit_by_name::<()>("pressed", &[&1i32, &5.0f64, &5.0f64]);
                    }
                }
                1 => {
                    if controller.is::<gtk::GestureLongPress>() {
                        controller.emit_by_name::<()>("pressed", &[&5.0f64, &5.0f64]);
                    }
                }
                _ => {
                    if controller.is::<gtk::EventControllerKey>() {
                        let (key, state) = if route == 2 {
                            (gtk::gdk::Key::Menu, gtk::gdk::ModifierType::empty())
                        } else {
                            (gtk::gdk::Key::F10, gtk::gdk::ModifierType::SHIFT_MASK)
                        };
                        controller.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &state]);
                    }
                }
            }
        }
    }

    fn open_menus(widget: &gtk::Widget) -> Vec<gtk::PopoverMenu> {
        let mut all = vec![];
        descendants(widget, &mut all);
        all.into_iter()
            .filter_map(|w| w.downcast::<gtk::PopoverMenu>().ok())
            .filter(|p| p.is_visible())
            .collect()
    }

    fn labels(model: &gtk::gio::MenuModel) -> (Vec<String>, Vec<(String, Vec<String>)>) {
        let (mut flat, mut subs) = (vec![], vec![]);
        for i in 0..model.n_items() {
            let label = model.item_attribute_value(i, "label", None).and_then(|v| v.get::<String>()).unwrap_or_default();
            if let Some(sub) = model.item_link(i, "submenu") {
                let inner = (0..sub.n_items())
                    .filter_map(|j| sub.item_attribute_value(j, "label", None).and_then(|v| v.get::<String>()))
                    .collect();
                subs.push((label, inner));
            } else {
                flat.push(label);
            }
        }
        (flat, subs)
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn a_chat_row_opens_its_menu_by_right_click_long_press_and_keyboard() {
        let ui = fixture("ChatRowMenuRoutesFixture");
        ui.window.present();
        settle();
        only_all(&ui);
        ui.state.borrow_mut().chats.push(menu_chat("route-chat"));
        let group = ui.create_folder().unwrap();
        // The new group is selected and empty; the chat row is listed under "All".
        ui.set_folder("All");
        ui.refresh_chats(None);
        settle();
        let mut all = vec![];
        descendants(ui.window.upcast_ref(), &mut all);
        let row = all
            .into_iter()
            .find(|w| w.is::<gtk::ListBoxRow>() && w.widget_name() == "route-chat")
            .expect("the chat row");
        for route in 0..4 {
            open_by(&row, route);
            settle();
            let menus = open_menus(&row);
            assert_eq!(menus.len(), 1, "route {route} opens exactly one menu");
            let (flat, subs) = labels(&menus[0].menu_model().unwrap());
            assert_eq!(flat.len(), 5, "route {route}: {flat:?}");
            assert_eq!(subs, vec![("Add to Group".to_string(), vec![group.clone(), "Add to new group".to_string()])], "route {route}");
            menus[0].popdown();
            settle();
            assert!(open_menus(&row).is_empty(), "route {route} closes");
        }
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn a_folder_tab_opens_its_menu_by_every_route_and_new_folder_survives() {
        let ui = fixture("TabMenuRoutesFixture");
        ui.window.present();
        settle();
        for route in 0..4 {
            let anchor = tab(&ui, "All");
            open_by(anchor.upcast_ref(), route);
            settle();
            let menus = open_menus(anchor.upcast_ref());
            assert_eq!(menus.len(), 1, "route {route} opens exactly one menu");
            let (flat, _) = labels(&menus[0].menu_model().unwrap());
            assert!(flat.iter().any(|l| l == "New folder…"), "route {route}: {flat:?}");
            menus[0].popdown();
            settle();
        }
        let anchor = tab(&ui, "All");
        open_by(anchor.upcast_ref(), 2);
        settle();
        let menu = open_menus(anchor.upcast_ref()).pop().expect("the keyboard menu");
        // As in the app, nothing but the bar keeps the tab alive: it is freed by the rebuild.
        drop(anchor);
        menu.activate_action("context.activate", Some(&"folder-new".to_variant())).unwrap();
        settle();
        settle();
        assert!(ui.state.borrow().folders.contains_key("New Group"));
    }

    #[test]
    fn moved_index_cases() {
        assert_eq!(moved_index(2, 5, -1), Some(1));
        assert_eq!(moved_index(2, 5, 1), Some(3));
        assert_eq!(moved_index(0, 5, -1), None);
        assert_eq!(moved_index(4, 5, 1), None);
        assert_eq!(moved_index(2, 5, 0), None);
        assert_eq!(moved_index(0, 0, 1), None);
        assert_eq!(moved_index(0, 1, 1), None);
        assert_eq!(moved_index(0, 1, -1), None);
        assert_eq!(moved_index(1, 5, -2), None);
        assert_eq!(moved_index(1, 5, 3), Some(4));
        assert_eq!(moved_index(1, 5, 4), None);
        assert_eq!(moved_index(3, 5, i32::MIN), None);
        assert_eq!(moved_index(3, 5, i32::MAX), None);
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn move_folder_reorders_tabs_including_all() {
        let ui = fixture("FolderMoveFixture");
        ui.window.present();
        settle();
        let first = ui.create_folder().unwrap();
        let second = ui.create_folder().unwrap();
        settle();
        let names = || ui.state.borrow().visible_folder_names();
        let bar = || {
            let mut out = vec![];
            let mut child = ui.folder_bar.first_child();
            while let Some(w) = child {
                if !w.has_css_class("folder-add") {
                    out.push(w.widget_name().to_string());
                }
                child = w.next_sibling();
            }
            out
        };
        let selected = ui.state.borrow().folder.clone();
        let start = names();
        let all = start.iter().position(|n| n == "All").expect("All visible");
        let at = start.iter().position(|n| n == &first).unwrap();
        assert!(at > all);
        // Move a custom group left until it passes All.
        for _ in 0..(at - all + 1).min(at) {
            assert!(ui.move_folder(&first, -1));
        }
        let now = names();
        assert!(now.iter().position(|n| n == &first) < now.iter().position(|n| n == "All"));
        // Move All itself right.
        let before = now.iter().position(|n| n == "All").unwrap();
        assert!(ui.move_folder("All", 1));
        assert_eq!(names().iter().position(|n| n == "All"), Some(before + 1));
        settle();
        assert_eq!(bar(), names());
        // Ends do not move.
        let head = names()[0].clone();
        assert!(!ui.move_folder(&head, -1));
        let tail = names().last().unwrap().clone();
        assert!(!ui.move_folder(&tail, 1));
        assert!(!ui.move_folder("No Such Group", 1));
        let _ = &second;
        settle();
        assert_eq!(bar(), names());
        assert_eq!(ui.state.borrow().folder, selected);
    }

    // ---- live checks that the "Chat Group Tabs" setting applies to the running app ----

    use crate::folder_tab_style::{TabStyle, PREF_KEY};

    /// Opens Preferences and returns the dialog with its real "Chat Group Tabs" row.
    fn open_style_row(ui: &Rc<Ui>) -> (adw::PreferencesDialog, adw::ComboRow) {
        ui.preferences();
        settle();
        let dialog = ui
            .dialogs
            .borrow()
            .iter()
            .rev()
            .find_map(|d| d.clone().downcast::<adw::PreferencesDialog>().ok())
            .expect("the preferences dialog");
        let mut all = vec![];
        descendants(dialog.upcast_ref(), &mut all);
        let row = all
            .iter()
            .filter_map(|w| w.downcast_ref::<adw::ComboRow>())
            .find(|r| r.title() == "Chat Group Tabs")
            .expect("the Chat Group Tabs row")
            .clone();
        (dialog, row)
    }

    /// Picks a style through the real row and lets the bar redraw.
    fn choose(row: &adw::ComboRow, style: TabStyle) {
        row.set_selected(style.index());
        settle();
    }

    /// A custom group with the given symbolic icon and legacy emoji key (either may be empty).
    fn group(ui: &Rc<Ui>, icon_name: &str, legacy: &str) -> String {
        let name = ui.create_folder().unwrap();
        assert!(ui.update_folder(&name, |f| {
            f.icon_name = icon_name.into();
            f.icon = legacy.into();
        }));
        settle();
        name
    }

    /// Whether the group has an icon of its own, judged from its stored rule.
    fn has_icon(ui: &Rc<Ui>, name: &str) -> bool {
        ui.state
            .borrow()
            .folders
            .get(name)
            .is_some_and(|f| !f.icon_name.is_empty() || crate::folders::icon(&f.icon).is_some())
    }

    /// What a tab actually draws: (icon, text, anything). An icon is an Image or a glyph label;
    /// text is a label showing the group name.
    fn shown(button: &gtk::ToggleButton) -> (bool, bool, bool) {
        let name = button.widget_name().to_string();
        let mut all = vec![];
        if let Some(child) = button.child() {
            descendants(&child, &mut all);
            all.push(child);
        }
        let mut icon = false;
        let mut text = false;
        for w in &all {
            if w.is::<gtk::Image>() {
                icon = true;
            } else if let Some(l) = w.downcast_ref::<gtk::Label>() {
                if l.text() == name.as_str() {
                    text = true;
                } else if !l.text().is_empty() {
                    icon = true;
                }
            }
        }
        let any = all.iter().any(|w| w.is::<gtk::Image>() || w.is::<gtk::Label>());
        (icon, text, any)
    }

    /// Tab names in bar order, the names of the active tabs, and the number of "+" buttons.
    fn bar(ui: &Rc<Ui>) -> (Vec<String>, Vec<String>, usize) {
        let (mut names, mut active, mut pluses) = (vec![], vec![], 0);
        let mut child = ui.folder_bar.first_child();
        while let Some(w) = child {
            if w.has_css_class("folder-add") {
                pluses += 1;
            } else {
                names.push(w.widget_name().to_string());
                if w.downcast_ref::<gtk::ToggleButton>().is_some_and(|b| b.is_active()) {
                    active.push(w.widget_name().to_string());
                }
            }
            child = w.next_sibling();
        }
        (names, active, pluses)
    }

    fn visible(ui: &Rc<Ui>) -> Vec<String> {
        ui.state.borrow().visible_folder_names()
    }

    fn natural_width(ui: &Rc<Ui>, name: &str) -> i32 {
        tab(ui, name).measure(gtk::Orientation::Horizontal, -1).1
    }

    /// Every kind of tab follows the setting at once, each drawing exactly what it must.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn every_tab_follows_the_setting_at_once() {
        let ui = fixture("FolderTabStyleEveryTabFixture");
        ui.window.present();
        settle();
        let symbolic = group(&ui, "starred-symbolic", "");
        let emoji = group(&ui, "", "cat");
        let plain = group(&ui, "", "");
        assert!(has_icon(&ui, &symbolic) && has_icon(&ui, &emoji) && !has_icon(&ui, &plain));
        let names = visible(&ui);
        for n in ["All", symbolic.as_str(), emoji.as_str(), plain.as_str()] {
            assert!(names.iter().any(|v| v == n), "{n} is visible");
        }
        assert!(names.len() > 4, "built-in folders are shown too: {names:?}");
        let (dialog, row) = open_style_row(&ui);
        for style in [
            TabStyle::IconOnly,
            TabStyle::TextOnly,
            TabStyle::IconAndText,
            TabStyle::TextOnly,
            TabStyle::IconOnly,
        ] {
            choose(&row, style);
            assert_eq!(ui.folder_tab_style(), style);
            assert_eq!(visible(&ui), bar(&ui).0);
            for name in &names {
                let button = tab(&ui, name);
                let parts = style.parts(has_icon(&ui, name));
                let (icon, text, any) = shown(&button);
                assert!(any, "{name} is never empty in {style:?}");
                assert_eq!((icon, text), (parts.icon, parts.text), "{name} in {style:?}");
                if style == TabStyle::IconOnly && parts.icon {
                    assert_eq!(button.tooltip_text().as_deref(), Some(name.as_str()), "{name} keeps a tooltip");
                }
            }
            // The three kinds, spelled out.
            let (icon, text, _) = shown(&tab(&ui, &plain));
            assert_eq!((icon, text), (false, true), "a group without an icon always shows text");
            let (icon, text, _) = shown(&tab(&ui, "All"));
            assert_eq!(text, style != TabStyle::IconOnly || !has_icon(&ui, "All"));
            assert_eq!(icon, style.parts(has_icon(&ui, "All")).icon);
            for custom in [&symbolic, &emoji] {
                let (icon, text, _) = shown(&tab(&ui, custom));
                match style {
                    TabStyle::IconAndText => assert_eq!((icon, text), (true, true)),
                    TabStyle::IconOnly => assert_eq!((icon, text), (true, false)),
                    TabStyle::TextOnly => assert_eq!((icon, text), (false, true)),
                }
            }
        }
        dialog.force_close();
        settle();
    }

    /// Order, selection and the "+" button are untouched by any number of style switches.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn switching_keeps_order_selection_and_the_plus_button() {
        let ui = fixture("FolderTabStyleKeepsFixture");
        ui.window.present();
        settle();
        group(&ui, "starred-symbolic", "");
        group(&ui, "", "cat");
        group(&ui, "", "");
        let names = visible(&ui);
        assert!(names.len() >= 4);
        let middle = names[names.len() / 2].clone();
        ui.set_folder(&middle);
        settle();
        assert!(tab(&ui, &middle).is_active());
        let selected = ui.state.borrow().folder.clone();
        assert_eq!(selected, middle);
        let (dialog, row) = open_style_row(&ui);
        for _ in 0..3 {
            for style in [TabStyle::IconOnly, TabStyle::TextOnly, TabStyle::IconAndText] {
                choose(&row, style);
                let (order, active, pluses) = bar(&ui);
                assert_eq!(order, names, "order after {style:?}");
                assert_eq!(visible(&ui), names);
                let mut unique = order.clone();
                unique.sort();
                unique.dedup();
                assert_eq!(unique.len(), order.len(), "no duplicate tabs in {style:?}");
                assert_eq!(active, [middle.clone()], "exactly the same tab is active in {style:?}");
                assert!(tab(&ui, &middle).is_active());
                assert_eq!(ui.state.borrow().folder, selected);
                assert_eq!(pluses, 1);
                assert!(ui.folder_bar.last_child().unwrap().has_css_class("folder-add"));
            }
        }
        dialog.force_close();
        settle();
    }

    /// Icon-only tabs really take less room; a tab without an icon looks the same in both
    /// text-showing modes.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn icon_only_tabs_really_shrink() {
        let ui = fixture("FolderTabStyleWidthFixture");
        ui.window.present();
        settle();
        let symbolic = group(&ui, "starred-symbolic", "");
        let emoji = group(&ui, "", "cat");
        let plain = group(&ui, "", "");
        let (dialog, row) = open_style_row(&ui);
        let widths = |style: TabStyle| {
            choose(&row, style);
            [&symbolic, &emoji, &plain].map(|n| natural_width(&ui, n))
        };
        let both = widths(TabStyle::IconAndText);
        let icon = widths(TabStyle::IconOnly);
        let text = widths(TabStyle::TextOnly);
        for i in 0..2 {
            assert!(icon[i] < both[i], "icon only is strictly narrower: {icon:?} vs {both:?}");
            assert!(text[i] <= both[i], "text only is not wider: {text:?} vs {both:?}");
        }
        assert_eq!(icon[2], text[2], "no icon: icon only equals text only");
        assert_eq!(both[2], text[2], "no icon: icons and text equals text only");
        dialog.force_close();
        settle();
    }

    /// Switching with Preferences open and a tab mid-rename neither crashes nor loses anything.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn switching_while_the_dialog_is_open_or_a_tab_is_being_renamed_is_clean() {
        let ui = fixture("FolderTabStyleBusyFixture");
        ui.window.present();
        settle();
        let name = group(&ui, "starred-symbolic", "");
        let (dialog, row) = open_style_row(&ui);
        assert!(dialog.is_visible());
        ui.begin_folder_rename(&name);
        settle();
        for style in [TabStyle::IconOnly, TabStyle::TextOnly, TabStyle::IconAndText, TabStyle::IconOnly] {
            choose(&row, style);
            assert!(dialog.is_visible(), "the dialog stays open after {style:?}");
            assert!(ui.state.borrow().folders.contains_key(&name), "{name} survives {style:?}");
            assert_eq!(bar(&ui).2, 1, "exactly one + after {style:?}");
        }
        assert!(ui.state.borrow().folders.contains_key(&name));
        dialog.force_close();
        settle();
        assert_eq!(bar(&ui).2, 1);
    }

    /// Icon-only tabs are still fully usable: select, reorder, double-click to rename.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn tabs_still_work_in_icon_only_mode() {
        let ui = fixture("FolderTabStyleUsableFixture");
        ui.window.present();
        settle();
        let first = group(&ui, "starred-symbolic", "");
        let second = group(&ui, "", "cat");
        let (dialog, row) = open_style_row(&ui);
        choose(&row, TabStyle::IconOnly);
        // Clicking a tab selects it.
        ui.set_folder("All");
        settle();
        assert_eq!(ui.state.borrow().folder, "All");
        tab(&ui, &first).set_active(true);
        settle();
        assert_eq!(ui.state.borrow().folder, first);
        assert_eq!(bar(&ui).1, [first.clone()]);
        // Moving a tab reorders the bar.
        let before = visible(&ui);
        assert!(ui.move_folder(&second, -1));
        settle();
        let after = visible(&ui);
        assert_ne!(before, after);
        assert_eq!(bar(&ui).0, after);
        assert_eq!(bar(&ui).2, 1);
        dialog.force_close();
        settle();
        // A double-click opens the title editor on a custom tab, and does nothing on the built-in
        // "All" (it cannot be renamed).
        let double_click = |name: &str| {
            let button = tab(&ui, name);
            let controllers = button.observe_controllers();
            for i in 0..controllers.n_items() {
                if let Some(click) = controllers.item(i).and_downcast::<gtk::GestureClick>() {
                    click.emit_by_name::<()>("pressed", &[&2i32, &4.0f64, &4.0f64]);
                }
            }
            settle();
            button.child().is_some_and(|c| c.is::<gtk::Entry>())
        };
        assert!(!double_click("All"), "All cannot be renamed");
        assert!(double_click(&first), "a custom tab opens its title editor in icon-only mode too");
        // Escape-free way out: pressing Enter on the unchanged text leaves the name alone.
        let entry = tab(&ui, &first).child().and_downcast::<gtk::Entry>().unwrap();
        entry.emit_activate();
        settle();
        assert!(ui.state.borrow().folders.contains_key(&first));
        assert!(tab(&ui, &first).child().is_some_and(|c| c.is::<gtk::Image>()), "back to the icon");
    }

    /// The choice is stored, not just drawn. A genuine second `Ui` cannot share this one's store
    /// without changing product code (`Ui::new` opens its own store), so a new session is
    /// approximated by a rebuild from the stored value and a freshly opened Preferences dialog,
    /// which reads the stored value back.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn the_choice_survives_a_rebuild_and_a_new_session() {
        let ui = fixture("FolderTabStyleSessionFixture");
        ui.window.present();
        settle();
        let name = group(&ui, "starred-symbolic", "");
        let (dialog, row) = open_style_row(&ui);
        choose(&row, TabStyle::IconOnly);
        assert_eq!(ui.store.pref(PREF_KEY, "both"), "icon");
        dialog.force_close();
        settle();
        ui.rebuild_folders();
        settle();
        assert_eq!(ui.folder_tab_style(), TabStyle::IconOnly);
        assert_eq!(shown(&tab(&ui, &name)).0, true);
        assert_eq!(shown(&tab(&ui, &name)).1, false);
        // A fresh Preferences dialog starts on the stored choice.
        let (dialog, row) = open_style_row(&ui);
        assert_eq!(row.selected(), TabStyle::IconOnly.index());
        dialog.force_close();
        settle();
    }
}
