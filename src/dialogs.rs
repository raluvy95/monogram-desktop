use crate::{
    encryption_policy::{Mode, Preference},
    model::*,
    protocol,
    ui::Ui,
    wallet::WalletCard,
    widgets::*,
};
use adw::prelude::*;
use crate::components::{ContactRow, NavRow};
use gtk::{gio, glib};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};
fn set_switch(row: &adw::SwitchRow, changing: &Cell<bool>, active: bool) {
    changing.set(true);
    row.set_active(active);
    changing.set(false);
}
fn grouped_fingerprint(value: &str) -> String {
    value
        .as_bytes()
        .chunks(8)
        .enumerate()
        .map(|(index, chunk)| {
            let chunk = std::str::from_utf8(chunk).unwrap_or("");
            match index {
                0 => chunk.into(),
                index if index % 4 == 0 => format!("\n{chunk}"),
                _ => format!(" {chunk}"),
            }
        })
        .collect()
}
pub struct SecurityControls {
    generation: u64,
    room: bool,
    pub(crate) sending: adw::ComboRow,
    pub(crate) pq: DeviceControls,
    pub(crate) modern: DeviceControls,
    legacy: DeviceControls,
}
pub(crate) struct DeviceControls {
    row: adw::ActionRow,
    pub(crate) enable: gtk::Button,
    pub(crate) review: gtk::Button,
    fingerprint: gtk::Label,
}
impl Ui {
    pub fn update_crypto_controls(&self) {
        let widgets = self.security_widgets.borrow();
        let Some(w) = widgets.as_ref() else { return };
        if w.generation != self.generation.get() {
            return;
        }
        for (controls, status, supported) in [
            (&w.pq, self.pq_crypto.borrow(), true),
            (&w.modern, self.crypto.borrow(), !w.room),
            (&w.legacy, self.legacy_crypto.borrow(), true),
        ] {
            controls.row.set_subtitle(&status.text);
            controls
                .enable
                .set_label(if status.enabled { "Retry" } else { "Enable" });
            controls.enable.set_visible(!status.ready);
            controls
                .enable
                .set_sensitive(self.online.get() && !status.ready);
            controls
                .review
                .set_sensitive(supported && status.ready && self.online.get());
            let fingerprint = if status.fingerprint.is_empty() {
                "No local identity yet".into()
            } else {
                format!(
                    "Device {}\n{}",
                    status.device,
                    grouped_fingerprint(&status.fingerprint)
                )
            };
            controls.fingerprint.set_text(&fingerprint);
        }
    }
    fn fingerprint_group(
        self: &Rc<Self>,
        mode: Mode,
        peer: &str,
    ) -> (adw::PreferencesGroup, DeviceControls) {
        use crate::crypto::{legacy::service::Request as Legacy, service::Request as Modern};
        let group = adw::PreferencesGroup::builder().title(mode.name()).build();
        if mode == Mode::Omemo2 {
            group.set_description(Some(
                "Incoming Classic OMEMO2 messages and fingerprints remain available independently of the sending choice",
            ));
        }
        let row = adw::ActionRow::builder()
            .title("This Device")
            .use_markup(false)
            .build();
        let enable = gtk::Button::with_label("Enable");
        enable.set_valign(gtk::Align::Center);
        row.add_suffix(&enable);
        group.add(&row);
        let identity = adw::ExpanderRow::builder()
            .title("Local Fingerprint")
            .build();
        let fingerprint = wrap("No local identity yet", "monospace");
        fingerprint.set_selectable(true);
        margins(&fingerprint, 12);
        identity.add_row(&fingerprint);
        group.add(&identity);
        let devices = adw::ActionRow::builder()
            .title("Devices and Fingerprints")
            .subtitle(peer)
            .use_markup(false)
            .build();
        let review = gtk::Button::with_label("Review");
        review.set_valign(gtk::Align::Center);
        devices.add_suffix(&review);
        group.add(&devices);
        let generation = self.generation.get();
        let weak = Rc::downgrade(self);
        enable.connect_clicked(move |button| {
            if let Some(ui) = weak
                .upgrade()
                .filter(|ui| ui.generation.get() == generation)
            {
                button.set_sensitive(false);
                if mode == Mode::Pq {
                    button.set_child(Some(&gtk::Spinner::builder().spinning(true).build()));
                    button.set_tooltip_text(Some("Preparing OMEMO2…"));
                }
                ui.command(match mode {
                    Mode::Legacy => protocol::Command::Legacy(Legacy::Enable),
                    Mode::Omemo2 => protocol::Command::Crypto(Modern::Enable),
                    Mode::Pq => {
                        protocol::Command::PqCrypto(crate::crypto::pq::service::Request::Enable)
                    }
                    Mode::Plain => return,
                });
            }
        });
        let weak = Rc::downgrade(self);
        let target = peer.to_string();
        let room = self.state.borrow().current().group;
        review.connect_clicked(move |_| {
            if let Some(ui) = weak
                .upgrade()
                .filter(|ui| ui.generation.get() == generation)
            {
                ui.review_request.replace(Some((target.clone(), mode)));
                ui.notice(&format!("Looking up {} fingerprints…", mode.name()));
                ui.command(match mode {
                    Mode::Legacy if room => protocol::Command::ReviewRoom {
                        peer: target.clone(),
                    },
                    Mode::Legacy => protocol::Command::Legacy(Legacy::Review(target.clone())),
                    Mode::Omemo2 => protocol::Command::Crypto(Modern::Review(target.clone())),
                    Mode::Pq => protocol::Command::PqCrypto(
                        crate::crypto::pq::service::Request::Review(target.clone()),
                    ),
                    Mode::Plain => return,
                });
            }
        });
        (
            group,
            DeviceControls {
                row,
                enable,
                review,
                fingerprint,
            },
        )
    }
    pub fn live_security(self: &Rc<Self>) {
        let page = adw::PreferencesPage::new();
        let room = self.state.borrow().current().group;
        let peer = self.state.borrow().current().jid.clone();
        let generation = self.generation.get();
        let choices = adw::PreferencesGroup::builder()
            .title("This Conversation")
            .build();
        let sending = adw::ComboRow::builder()
            .title("Sending Encryption")
            .subtitle("Incoming messages use the version they were sent with")
            .model(&gtk::StringList::new(&[
                "Automatic",
                "OMEMO2",
                "Legacy OMEMO",
                "Unencrypted",
            ]))
            .build();
        let preference = self.state.borrow().current().encryption_preference();
        sending.set_selected(
            Preference::OPTIONS
                .iter()
                .position(|option| *option == preference)
                .unwrap_or_default() as u32,
        );
        choices.add(&sending);
        let owner = self.state.borrow().account.clone();
        if peer != owner && room {
            let trust = adw::SwitchRow::builder()
                .title("Automatically Trust Room Fingerprints")
                .subtitle("Trusts the first key seen for each member in this room. Changed keys always need review. Blocked fingerprints stay blocked.")
                .active(self.store.blind_trust(&owner, &peer).unwrap_or(false))
                .build();
            let weak = Rc::downgrade(self);
            let target = peer.clone();
            let owner = owner.clone();
            let setting = Rc::new(Cell::new(false));
            trust.connect_active_notify(move |row| {
                if setting.get() {
                    return;
                }
                let Some(ui) = weak
                    .upgrade()
                    .filter(|ui| ui.generation.get() == generation)
                else {
                    return;
                };
                let Ok(enabled) = ui.store.blind_trust(&owner, &target) else {
                    set_switch(row, &setting, !row.is_active());
                    ui.notice("Could not read the trust setting");
                    return;
                };
                if row.is_active() == enabled {
                    return;
                }
                if enabled {
                    if !ui.set_blind_trust(&owner, &target, false, true) {
                        set_switch(row, &setting, true);
                    }
                    return;
                }
                set_switch(row, &setting, false);
                let confirm = adw::AlertDialog::builder()
                    .heading("Automatically Trust Room Fingerprints?")
                    .body(format!("Trust the first key seen for each member device of {target} in Legacy OMEMO and OMEMO2, without fingerprint verification. This applies only to this room. Changed keys always need review. If blind trust is off for a contact, that contact is not trusted by this setting. Blocked fingerprints stay blocked."))
                    .build();
                confirm.add_responses(&[("cancel", "Cancel"), ("enable", "Enable Automatic Trust")]);
                confirm.set_default_response(Some("cancel"));
                confirm.set_response_appearance("enable", adw::ResponseAppearance::Destructive);
                let (owner, target, weak, row, setting) = (
                    owner.clone(),
                    target.clone(),
                    weak.clone(),
                    row.downgrade(),
                    setting.clone(),
                );
                confirm.connect_response(Some("enable"), move |_, _| {
                    if let (Some(ui), Some(row)) = (weak.upgrade(), row.upgrade()) {
                        if ui.generation.get() == generation
                            && ui.set_blind_trust(&owner, &target, true, true)
                        {
                            set_switch(&row, &setting, true);
                        }
                    }
                });
                confirm.present(Some(&ui.window));
            });
            choices.add(&trust);
        }
        if peer != owner && !self.state.borrow().current().group {
            let contact_access = crate::contact_access::valid_peer(&owner, &peer);
            let trust = adw::SwitchRow::builder()
                .title("Blindly Trust This Contact")
                .subtitle("Trusts the first key seen for each device of this contact in all OMEMO versions. Changed keys always need review.")
                .active(self.store.blind_trust(&owner, &peer).unwrap_or(false))
                .build();
            let weak = Rc::downgrade(self);
            let target = peer.clone();
            let setting = Rc::new(Cell::new(false));
            trust.connect_active_notify(move |row| {
                if setting.get() { return; }
                let Some(ui) = weak.upgrade().filter(|ui| ui.generation.get() == generation) else { return };
                let Ok(enabled) = ui.store.blind_trust(&owner, &target) else {
                    set_switch(row, &setting, !row.is_active());
                    ui.notice("Could not read the trust setting");
                    return;
                };
                if row.is_active() == enabled { return; }
                if enabled {
                    if !ui.set_blind_trust(&owner, &target, false, false) {
                        set_switch(row, &setting, true);
                    }
                    return;
                }
                set_switch(row, &setting, false);
                let confirm = adw::AlertDialog::builder()
                    .heading("Enable Blind Trust for This Conversation?")
                    .body(format!("Trust the first key seen for each device of {target} across all OMEMO versions, plus your own devices used in this conversation, without fingerprint verification. Changed keys always need review. After you approve any of {target}'s fingerprints by hand, their new devices need review too. Blocked devices stay blocked."))
                    .build();
                confirm.add_responses(&[("cancel", "Cancel"), ("enable", "Enable Blind Trust")]);
                confirm.set_default_response(Some("cancel"));
                confirm.set_response_appearance("enable", adw::ResponseAppearance::Destructive);
                let (owner, target, weak, row, setting) = (owner.clone(), target.clone(), weak.clone(), row.downgrade(), setting.clone());
                confirm.connect_response(Some("enable"), move |_, _| {
                    if let (Some(ui), Some(row)) = (weak.upgrade(), row.upgrade()) {
                        if ui.generation.get() == generation && ui.set_blind_trust(&owner, &target, true, false) {
                            set_switch(&row, &setting, true);
                        }
                    }
                });
                confirm.present(Some(&ui.window));
            });
            choices.add(&trust);
            if contact_access {
                let access = NavRow::new(
                    "changes-prevent-symbolic",
                    "Control Access",
                    Some("Presence subscriptions and contact-only profile data"),
                );
                let weak = Rc::downgrade(self);
                let target = peer.clone();
                access.connect_activated(move |_| {
                    if let Some(ui) = weak.upgrade() {
                        ui.contact_access(&target);
                    }
                });
                choices.add(&access);
            }
        }
        page.add(&choices);
        let (pq_group, pq) = self.fingerprint_group(Mode::Pq, &peer);
        let (classic_group, modern) = self.fingerprint_group(Mode::Omemo2, &peer);
        let (legacy_group, legacy) = self.fingerprint_group(Mode::Legacy, &peer);
        page.add(&pq_group);
        page.add(&classic_group);
        page.add(&legacy_group);
        let weak = Rc::downgrade(self);
        let target = peer;
        sending.connect_selected_notify(move |row| {
            let Some(ui) = weak
                .upgrade()
                .filter(|ui| ui.generation.get() == generation)
            else {
                return;
            };
            if let Some(preference) = Preference::OPTIONS.get(row.selected() as usize) {
                ui.set_sending_preference(&target, *preference);
            }
        });
        self.security_widgets.replace(Some(SecurityControls {
            generation,
            room,
            sending,
            pq,
            modern,
            legacy,
        }));
        self.update_crypto_controls();
        let (d, _) = self.dialog("Conversation Security", &page, 560, 520);
        let weak = Rc::downgrade(self);
        d.connect_closed(move |_| {
            if let Some(ui) = weak.upgrade() {
                if generation == ui.generation.get() {
                    ui.security_widgets.borrow_mut().take();
                }
            }
        });
    }
    fn set_blind_trust(&self, owner: &str, peer: &str, enabled: bool, room: bool) -> bool {
        if self.store.set_blind_trust(owner, peer, enabled).is_err() {
            self.notice("Could not save the trust setting");
            return false;
        }
        self.invalidate_sending_choice(peer);
        if enabled {
            if room {
                self.command(protocol::Command::ReviewRoom { peer: peer.into() });
                self.command(protocol::Command::PqCrypto(
                    crate::crypto::pq::service::Request::Review(peer.into()),
                ));
                return true;
            }
            self.command(protocol::Command::Legacy(
                crate::crypto::legacy::service::Request::RefreshTrust(peer.into()),
            ));
            self.command(protocol::Command::Crypto(
                crate::crypto::service::Request::RefreshTrust(peer.into()),
            ));
            self.command(protocol::Command::PqCrypto(
                crate::crypto::pq::service::Request::RefreshTrust(peer.into()),
            ));
        }
        true
    }
    pub fn handle_device_review(
        self: &Rc<Self>,
        peer: &str,
        mode: Mode,
        rows: Vec<crate::crypto::service::Review>,
        errors: Vec<String>,
    ) {
        if !self
            .review_request
            .borrow()
            .as_ref()
            .is_some_and(|(target, version)| target == peer && *version == mode)
        {
            return;
        }
        self.review_request.borrow_mut().take();
        use crate::crypto::{
            legacy::service::Request as Legacy, lifecycle::hex, service::Request as Modern,
        };
        use std::collections::BTreeMap;
        let page = adw::PreferencesPage::new();
        let group=adw::PreferencesGroup::builder().title("Devices and Fingerprints").description("Trust only fingerprints you have verified. Decisions apply to exactly the keys shown here; changed keys require a fresh review.").build();
        let mut keys: BTreeMap<String, BTreeMap<u32, [u8; 32]>> = BTreeMap::new();
        for row in rows {
            keys.entry(row.peer.clone())
                .or_default()
                .insert(row.device, row.key);
            let device = adw::ExpanderRow::builder()
                .title(&row.peer)
                .subtitle(format!("Device {} · {}", row.device, row.trust))
                .use_markup(false)
                .expanded(true)
                .build();
            let key = hex(&row.key);
            let label = wrap(
                &key.as_bytes()
                    .chunks(8)
                    .map(|c| std::str::from_utf8(c).unwrap())
                    .collect::<Vec<_>>()
                    .join(" "),
                "monospace",
            );
            label.set_selectable(true);
            margins(&label, 12);
            device.add_row(&label);
            group.add(&device);
        }
        if keys.is_empty() {
            group.add(&adw::ActionRow::builder().title("No Devices Found").build());
        }
        page.add(&group);
        if !errors.is_empty() {
            let group = adw::PreferencesGroup::builder()
                .title("Refresh Errors")
                .build();
            for error in errors {
                group.add(
                    &adw::ActionRow::builder()
                        .title(&error)
                        .use_markup(false)
                        .title_lines(0)
                        .build(),
                );
            }
            page.add(&group);
        }
        let (d, header) = self.dialog(&format!("{} Fingerprints", mode.name()), &page, 600, 600);
        let generation = self.generation.get();
        for (approve, title, style) in [
            (false, "Deny Shown", "destructive-action"),
            (true, "Trust Shown", "suggested-action"),
        ] {
            let button = gtk::Button::with_label(title);
            button.add_css_class(style);
            button.set_sensitive(!keys.is_empty());
            let weak = Rc::downgrade(self);
            let dialog = d.downgrade();
            let keys = keys.clone();
            let target = peer.to_string();
            button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if generation == ui.generation.get() {
                        ui.command(if mode == Mode::Legacy {
                            protocol::Command::Legacy(Legacy::Decide {
                                keys: keys.clone(),
                                approve,
                            })
                        } else {
                            protocol::Command::Crypto(Modern::Decide {
                                keys: keys.clone(),
                                approve,
                            })
                        });
                        ui.invalidate_sending_choice(&target);
                        if mode == Mode::Legacy
                            && ui.state.borrow().current().group
                            && ui.state.borrow().current().jid == target
                        {
                            ui.command(protocol::Command::ReviewRoom {
                                peer: target.clone(),
                            });
                        }
                    }
                    if let Some(d) = dialog.upgrade() {
                        d.close();
                    }
                }
            });
            if approve {
                header.pack_end(&button)
            } else {
                header.pack_start(&button)
            }
        }
    }
    pub(crate) fn track_dialog(self: &Rc<Self>, dialog: &impl IsA<adw::Dialog>) {
        let dialog = dialog.as_ref();
        self.dialogs.borrow_mut().push(dialog.clone());
        let weak = Rc::downgrade(self);
        dialog.connect_closed(move |dialog| {
            if let Some(ui) = weak.upgrade() {
                if let Ok(mut dialogs) = ui.dialogs.try_borrow_mut() {
                    dialogs.retain(|old| old != dialog);
                }
                // Closing a modal does not necessarily reactivate the application window.
                ui.mark_visible_chat_read();
                ui.schedule_history_maintenance();
            }
        });
    }
    pub fn dialog(
        self: &Rc<Self>,
        title: &str,
        child: &impl IsA<gtk::Widget>,
        width: i32,
        height: i32,
    ) -> (adw::Dialog, adw::HeaderBar) {
        let d = adw::Dialog::builder()
            .title(title)
            .content_width(width)
            .content_height(height)
            .build();
        let view = adw::ToolbarView::new();
        let header = adw::HeaderBar::builder()
            .title_widget(&adw::WindowTitle::new(title, ""))
            .build();
        view.add_top_bar(&header);
        view.set_content(Some(child));
        d.set_child(Some(&view));
        self.track_dialog(&d);
        d.present(Some(&self.window));
        (d, header)
    }
    pub fn context_actions(
        self: &Rc<Self>,
        widget: &impl IsA<gtk::Widget>,
        items: Vec<(String, String)>,
    ) {
        self.context_actions_with_submenus(widget, items, vec![]);
    }
    pub fn context_actions_with_submenus(
        self: &Rc<Self>,
        widget: &impl IsA<gtk::Widget>,
        items: Vec<(String, String)>,
        submenus: Vec<(String, Vec<(String, String, String)>)>,
    ) {
        let weak = Rc::downgrade(self);
        crate::context_menu::attach(
            widget,
            move || crate::context_menu::MenuSpec {
                items: items.clone(),
                submenus: submenus.clone(),
            },
            move |key| {
                if let Some(ui) = weak.upgrade() {
                    ui.context_action(key);
                }
            },
        );
    }
    /// Pops a context menu up on `parent`. Choosing an item may rebuild the very widget the menu
    /// hangs on (a new folder rebuilds the whole tab bar), so the menu lets go of it as soon as
    /// it is destroyed; see `widgets::attach_popover`.
    #[cfg(test)]
    pub(crate) fn open_context_menu(self: &Rc<Self>, parent: &gtk::Widget, items: &[(String, String)], submenus: &[(String, Vec<(String, String, String)>)], x: f64, y: f64) -> gtk::PopoverMenu {
        let weak = Rc::downgrade(self);
        let spec = crate::context_menu::MenuSpec { items: items.to_vec(), submenus: submenus.to_vec() };
        crate::context_menu::open(
            parent,
            &spec,
            move |key| {
                if let Some(ui) = weak.upgrade() {
                    ui.context_action(key);
                }
            },
            Some((x, y)),
        )
        .expect("a menu with entries")
    }
    fn context_action(self: &Rc<Self>, key: &str) {
        let (action, id) = key.split_once(':').unwrap_or((key, ""));
        match action {
            "story-new" => self.new_story(),
            "story-history" => self.show_story_history(),
            "folder-edit" => self.edit_folder(id),
            "folder-new" => {
                self.create_folder();
            }
            "folder-rename" => self.begin_folder_rename(id),
            "folder-hide-all" => {
                self.set_all_folder_hidden(true);
            }
            "folder-show-all" => {
                self.set_all_folder_hidden(false);
            }
            "folder-delete" => {
                let owner = self.state.borrow().account.clone();
                let generation = self.generation.get();
                let name = id.to_owned();
                let dialog = adw::AlertDialog::builder()
                    .heading("Delete Folder?")
                    .body(format!(
                        "Delete “{name}”? Chats in this folder will remain in Monogram."
                    ))
                    .build();
                dialog.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
                dialog.set_default_response(Some("cancel"));
                dialog.set_close_response("cancel");
                dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
                let weak = Rc::downgrade(self);
                dialog.connect_response(Some("delete"), move |_, _| {
                    let Some(ui) = weak.upgrade().filter(|ui| {
                        ui.generation.get() == generation && ui.state.borrow().account == owner
                    }) else {
                        return;
                    };
                    if !ui.delete_custom_folder(&name) {
                        ui.notice("The folder could not be deleted");
                    }
                });
                dialog.present(Some(&self.window));
            }
            "folder-left" | "folder-right" => {
                let index = self
                    .state
                    .borrow()
                    .folder_order
                    .iter()
                    .position(|n| n == id);
                if let Some(i) = index {
                    let target = if action == "folder-left" {
                        i.saturating_sub(1)
                    } else {
                        (i + 1).min(self.state.borrow().folder_order.len() - 1)
                    };
                    self.state.borrow_mut().reorder(id, target);
                    self.rebuild_folders();
                    self.persist();
                }
            }
            "chat-open" => self.select_chat(id),
            "chat-newgroup" => {
                self.add_chat_to_new_folder(id);
            }
            "chat-addgroup" => {
                if let Some((chat_id, folder)) = id.split_once('\u{1f}') {
                    self.add_chat_to_folder(folder, chat_id);
                }
            }
            "chat-pin" | "chat-unread" | "chat-archive" | "chat-mute" => {
                let mut s = self.state.borrow_mut();
                if let Some(c) = s.chats.iter_mut().find(|c| c.id == id) {
                    match action {
                        "chat-pin" => c.pinned = !c.pinned,
                        "chat-unread" => {
                            let unread = c.unread == 0 && !c.unread_mark;
                            c.unread = 0;
                            c.unread_mark = unread
                        }
                        "chat-archive" => c.archived = !c.archived,
                        _ => {
                            c.notifications = if c.notifications == "all" {
                                "forever"
                            } else {
                                "all"
                            }
                            .into()
                        }
                    }
                }
                drop(s);
                self.persist();
                self.refresh_chats(None)
            }
            _ => {}
        }
    }
    pub fn organize(self: &Rc<Self>, action: &str) {
        let mut s = self.state.borrow_mut();
        let c = s.current_mut();
        if action == "archive" {
            c.archived = !c.archived;
        }
        drop(s);
        self.persist();
        self.refresh_chats(None);
    }
    pub fn edit_folder(self: &Rc<Self>, name: &str) {
        let owner = self.state.borrow().account.clone();
        let rule = self
            .state
            .borrow()
            .folders
            .get(name)
            .cloned()
            .unwrap_or_default();
        let page = adw::PreferencesPage::new();
        let group = adw::PreferencesGroup::new();
        let entry = adw::EntryRow::builder()
            .title("Folder name")
            .text(name)
            .build();
        let chosen_icon = Rc::new(RefCell::new(rule.icon_name.clone()));
        let picker = {
            let chosen_icon = chosen_icon.clone();
            crate::chat_groups_ui::icon_picker_button(&rule.icon_name, move |icon| {
                *chosen_icon.borrow_mut() = icon;
            })
        };
        entry.add_prefix(&picker);
        group.add(&entry);
        page.add(&group);
        let include = adw::PreferencesGroup::builder()
            .title("Included Chats")
            .description("Matching chats are added automatically")
            .build();
        page.add(&include);
        let mut types = HashMap::new();
        for (key, title) in [
            ("contacts", "Contacts"),
            ("non_contacts", "Non-Contacts"),
            ("groups", "Groups"),
            ("channels", "Channels"),
        ] {
            let row = adw::SwitchRow::builder()
                .title(title)
                .active(rule.types.contains(key))
                .build();
            include.add(&row);
            types.insert(key.to_string(), row);
        }
        let exclude = adw::PreferencesGroup::builder()
            .title("Excluded Chats")
            .build();
        page.add(&exclude);
        let mut flags = HashMap::new();
        for (key, title, value) in [
            ("exclude_muted", "Muted Chats", rule.exclude_muted),
            ("exclude_read", "Read Chats", rule.exclude_read),
            ("exclude_archived", "Archived Chats", rule.exclude_archived),
        ] {
            let row = adw::SwitchRow::builder().title(title).active(value).build();
            exclude.add(&row);
            flags.insert(key, row);
        }
        let exceptions = adw::PreferencesGroup::builder()
            .title("Exceptions")
            .description("Chosen chats override the automatic rules")
            .build();
        page.add(&exceptions);
        let mut choices: HashMap<String, HashMap<String, gtk::CheckButton>> = HashMap::new();
        for (key, title, selected) in [
            ("include", "Always Include", &rule.include),
            ("exclude", "Never Include", &rule.exclude),
        ] {
            let e = adw::ExpanderRow::builder().title(title).build();
            for chat in &self.state.borrow().chats {
                let row = ContactRow::new(&chat.name, None, &avatar(chat, 32));
                let check = row.with_check(selected.contains(&chat.id));
                e.add_row(&row);
                choices
                    .entry(key.into())
                    .or_default()
                    .insert(chat.id.clone(), check);
            }
            exceptions.add(&e)
        }
        for (key, other) in [("include", "exclude"), ("exclude", "include")] {
            for (id, check) in &choices[key] {
                let opposite = choices[other][id].clone();
                check.connect_toggled(move |b| {
                    if b.is_active() {
                        opposite.set_active(false)
                    }
                });
            }
        }
        let (d, header) = self.dialog(
            if name.is_empty() {
                "New Folder"
            } else {
                "Edit Folder"
            },
            &page,
            520,
            560,
        );
        let save = gtk::Button::with_label("Save");
        save.add_css_class("suggested-action");
        header.pack_end(&save);
        let names = self
            .state
            .borrow()
            .folders
            .keys()
            .cloned()
            .collect::<HashSet<_>>();
        let old = name.to_string();
        let e = entry.clone();
        let b = save.clone();
        let n = old.clone();
        entry.connect_changed(move |_| {
            let v = e.text();
            b.set_sensitive(!v.trim().is_empty() && (v.trim() == n || !names.contains(v.trim())))
        });
        save.set_sensitive(!name.is_empty());
        let weak = Rc::downgrade(self);
        save.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                if ui.state.borrow().account != owner {
                    return;
                }
                let new = entry.text().trim().to_string();
                if new.is_empty() {
                    return;
                }
                let previous=ui.state.borrow().folders.get(&old).cloned().unwrap_or_default();
                let rule = Folder {
                    icon:previous.icon,pinned:previous.pinned,icon_name:chosen_icon.borrow().clone(),regex:previous.regex,
                    // Types this dialog has no switch for (a folder from another device or from
                    // the demo data may have "bots") are kept as they were.
                    types: previous
                        .types
                        .iter()
                        .filter(|kept| !types.contains_key(kept.as_str()))
                        .cloned()
                        .chain(types.iter().filter(|(_, r)| r.is_active()).map(|(k, _)| k.clone()))
                        .collect(),
                    exclude_muted: flags["exclude_muted"].is_active(),
                    exclude_read: flags["exclude_read"].is_active(),
                    exclude_archived: flags["exclude_archived"].is_active(),
                    include: choices["include"]
                        .iter()
                        .filter(|(_, c)| c.is_active())
                        .map(|(id, _)| id.clone())
                        .collect(),
                    exclude: choices["exclude"]
                        .iter()
                        .filter(|(_, c)| c.is_active())
                        .map(|(id, _)| id.clone())
                        .collect(),
                };
                let mut s = ui.state.borrow_mut();
                if old != new {
                    if let Some(i) = s.folder_order.iter().position(|n| n == &old) {
                        s.folder_order[i] = new.clone();
                        s.folders.remove(&old);
                    } else {
                        s.folder_order.push(new.clone());
                    }
                }
                s.folders.insert(new.clone(), rule);
                s.folder = new;
                drop(s);
                ui.rebuild_folders();
                ui.refresh_chats(Some(true));
                ui.persist();
                d.close();
            }
        });
    }
    pub fn accounts_dialog(self: &Rc<Self>) {
        let page = adw::PreferencesPage::new();
        let g = adw::PreferencesGroup::builder()
            .title("XMPP Accounts")
            .description("Saved sign-ins use the system keyring")
            .build();
        page.add(&g);
        for account in self.store.accounts() {
            let status = if self.state.borrow().account == account.jid {
                self.status.borrow().clone()
            } else {
                "Saved account".into()
            };
            let row = adw::ActionRow::builder()
                .title(&account.jid)
                .use_markup(false)
                .subtitle(&status)
                .build();
            let controls = bx(false, 6);
            controls.set_valign(gtk::Align::Center);
            let connect = gtk::Button::with_label("Connect");
            let config = account.clone();
            self.weak_button(&connect, move |s| s.login(Some(config.clone())));
            controls.append(&connect);
            let remove = icon_button("user-trash-symbolic", "Remove account");
            let owner = account.jid.clone();
            self.weak_button(&remove, move |s| s.remove_account(&owner));
            controls.append(&remove);
            let delete = icon_button("edit-delete-symbolic", "Delete account on server…");
            delete.add_css_class("destructive-action");
            let owner = account.jid.clone();
            self.weak_button(&delete, move |s| s.delete_account(&owner));
            controls.append(&delete);
            row.add_suffix(&controls);
            g.add(&row)
        }
        let options = adw::PreferencesGroup::builder().title("Connection").build();
        page.add(&options);
        let add = adw::ActionRow::builder()
            .title("Add Account…")
            .activatable(true)
            .build();
        let weak = Rc::downgrade(self);
        add.connect_activated(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.login(None)
            }
        });
        options.add(&add);
        if !self.state.borrow().account.is_empty() && self.online.get() {
            let server = adw::PreferencesGroup::builder()
                .title("Server")
                .description("For the account you are signed in to.")
                .build();
            let invite = NavRow::new(
                "emblem-shared-symbolic",
                "Create Invite Link",
                Some("Let someone create an account on this server and add you"),
            )
            .without_chevron();
            let weak = Rc::downgrade(self);
            invite.connect_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.create_invite_link();
                }
            });
            server.add(&invite);
            let commands = NavRow::new(
                "utilities-terminal-symbolic",
                "Server Commands…",
                Some("Run the commands your server offers"),
            );
            let weak = Rc::downgrade(self);
            commands.connect_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.server_commands();
                }
            });
            server.add(&commands);
            page.add(&server);
        }
        if !self.state.borrow().account.is_empty() {
            let row = adw::ActionRow::builder()
                .title("Disconnect")
                .subtitle("Keep local history and drafts")
                .activatable(true)
                .build();
            let weak = Rc::downgrade(self);
            row.connect_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.save_draft();
                    let owner = ui.state.borrow().account.clone();
                    let _ = ui.store.set_pref(&format!("auto-connect:{owner}"), "false");
                    ui.session.borrow_mut().take();
                    ui.generation.set(ui.generation.get() + 1);
                    ui.online.set(false);
                    ui.crypto.borrow_mut().ready = false;
                    ui.update_crypto_controls();
                    ui.status.replace("Disconnected".into());
                    ui.update_mode();
                }
            });
            options.add(&row)
        }
        let demo = adw::ActionRow::builder()
            .title("Open Offline Demo")
            .subtitle("Fictional data, separate from live accounts")
            .activatable(true)
            .build();
        let weak = Rc::downgrade(self);
        demo.connect_activated(move |_| {
            if let Some(ui) = weak.upgrade() {
                let state = ui.demo.borrow().clone();
                ui.activate_state(state);
                ui.show_main();
            }
        });
        options.add(&demo);
        self.dialog("Accounts", &page, 560, 480);
    }
    pub fn login(self: &Rc<Self>, config: Option<Account>) {
        let config = config.unwrap_or(Account {
            jid: String::new(),
            host: String::new(),
            port: 5222,
            direct_tls: false,
        });
        let page = adw::PreferencesPage::new();
        let group = adw::PreferencesGroup::new();
        let jid = adw::EntryRow::builder()
            .title("XMPP address")
            .text(&config.jid)
            .build();
        let password = adw::PasswordEntryRow::builder().title("Password").build();
        group.add(&jid);
        group.add(&password);
        page.add(&group);
        let advanced = adw::ExpanderRow::builder()
            .title("Advanced Connection Settings")
            .subtitle("Use DNS discovery by default")
            .expanded(!config.host.is_empty() || config.port != 5222 || config.direct_tls)
            .build();
        let host = adw::EntryRow::builder()
            .title("Server override")
            .text(&config.host)
            .build();
        let port = adw::EntryRow::builder()
            .title("Port")
            .text(config.port.to_string())
            .input_purpose(gtk::InputPurpose::Digits)
            .build();
        let direct = adw::SwitchRow::builder()
            .title("Direct TLS")
            .subtitle("Leave off for STARTTLS")
            .active(config.direct_tls)
            .build();
        advanced.add_row(&host);
        advanced.add_row(&port);
        advanced.add_row(&direct);
        let connection = adw::PreferencesGroup::new();
        connection.add(&advanced);
        page.add(&connection);
        let error = wrap("", "error");
        let body = bx(true, 8);
        body.append(&page);
        margins(&error, 12);
        body.append(&error);
        let (d, header) = self.dialog("Sign In to XMPP", &scroll(&body), 500, 440);
        let connect = gtk::Button::with_label("Connect");
        connect.add_css_class("suggested-action");
        header.pack_end(&connect);
        d.set_default_widget(Some(&connect));
        crate::keepassxc_ui::attach(&page, &d, &jid, &password);
        d.set_focus(Some(&jid));
        jid.set_activates_default(true);
        password.set_activates_default(true);
        let p = password.clone();
        d.connect_closed(move |_| p.set_text(""));
        let p = port.clone();
        direct.connect_active_notify(move |row| {
            p.set_text(if row.is_active() { "5223" } else { "5222" })
        });
        let j = jid.clone();
        let p = password.clone();
        let b = connect.clone();
        jid.connect_changed(move |_| {
            b.set_sensitive(!j.text().trim().is_empty() && !p.text().is_empty())
        });
        let j = jid.clone();
        let p = password.clone();
        let b = connect.clone();
        password.connect_changed(move |_| {
            b.set_sensitive(!j.text().trim().is_empty() && !p.text().is_empty())
        });
        connect.set_sensitive(false);
        let weak = Rc::downgrade(self);
        connect.connect_clicked(move |_| {
            let Some(ui) = weak.upgrade() else { return };
            let address = match protocol::bare(jid.text().as_str()) {
                Ok(j) => j,
                Err(e) => {
                    error.set_text(&e);
                    return;
                }
            };
            let server = host.text().trim().to_string();
            if server.chars().any(char::is_whitespace) || server.contains('/') {
                error.set_text("Enter only a server hostname or IP address");
                return;
            }
            let Ok(port) = port.text().parse::<u16>() else {
                error.set_text("Port must be between 1 and 65535");
                return;
            };
            if port == 0 {
                error.set_text("Port must be between 1 and 65535");
                return;
            }
            let secret = password.text().to_string();
            password.set_text("");
            ui.connect_account(
                Account {
                    jid: address,
                    host: server,
                    port,
                    direct_tls: direct.is_active(),
                },
                secret,
            );
        });
    }
    pub fn remove_account(self: &Rc<Self>, owner: &str) {
        let d=adw::AlertDialog::builder().heading("Remove Account?").body("This removes its local history, drafts and cached attachments. Encryption identity and trust are retained for reconnecting safely. Messages stored by the server are unaffected.").build();
        d.add_responses(&[("cancel", "Cancel"), ("remove", "Remove")]);
        d.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        let owner = owner.to_string();
        let weak = Rc::downgrade(self);
        d.connect_response(None, move |_, response| {
            if response != "remove" {
                return;
            }
            if let Some(ui) = weak.upgrade() {
                ui.remove_local_account(owner.clone());
            }
        });
        d.present(Some(&self.window));
    }
    /// Forget `owner` on this device: saved sign-in, history, drafts and every cache. Does not
    /// touch the server.
    pub fn remove_local_account(self: &Rc<Self>, owner: String) {
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let result = crate::credentials::remove(&owner).await;
            let Some(ui) = weak.upgrade() else { return };
            if let Err(error) = result {
                ui.notice(&format!("Could not remove saved sign-in. {error}"));
                return;
            }
            if ui.state.borrow().account == owner {
                let demo = ui.demo.borrow().clone();
                ui.activate_state(demo);
            }
            if ui.store.forget(&owner).is_err() {
                ui.notice("Local account removal failed");
                return;
            }
            if let Err(error) = crate::gifs::forget(&owner).await {
                ui.notice(&format!("Could not remove saved GIFs. {error}"));
            }
            let cleanup_owner = owner.clone();
            let cleanup = gtk::gio::spawn_blocking(move || {
                (
                    crate::downloads::forget(&cleanup_owner),
                    crate::link_previews::forget(&cleanup_owner),
                    crate::preview_cache::forget(&cleanup_owner),
                )
            });
            let weak = Rc::downgrade(&ui);
            drop(ui);
            let cleanup = cleanup.await;
            let Some(ui) = weak.upgrade() else { return };
            match cleanup {
                Ok((attachments, previews, stickers)) => {
                    if let Err(reason) = attachments {
                        ui.notice(reason);
                    }
                    if let Err(reason) = previews {
                        ui.notice(reason);
                    }
                    if let Err(reason) = stickers {
                        ui.notice(reason);
                    }
                }
                Err(_) => ui.notice("Local cache removal failed"),
            }
            if !ui.smoke && ui.store.accounts().is_empty() {
                ui.show_welcome();
            } else {
                ui.accounts_dialog();
            }
        });
    }
    /// Delete `owner` on its server, then forget it on this device. Only the signed-in, online
    /// account can be deleted, and only after its full address is typed into the dialog.
    pub fn delete_account(self: &Rc<Self>, owner: &str) {
        if self.state.borrow().account != owner || !self.online.get() {
            self.notice("Connect to this account first. The server only deletes the account you are signed in to.");
            return;
        }
        let (d, entry) = account_deletion_dialog(owner);
        let owner = owner.to_string();
        let weak = Rc::downgrade(self);
        d.connect_response(None, move |_, response| {
            // The button is disabled until the address matches; check again so a changed
            // response id or a stray activation can never skip the confirmation.
            if response != "delete" || !crate::account_deletion::confirmation_matches(&owner, &entry.text()) {
                return;
            }
            let Some(ui) = weak.upgrade() else { return };
            let Some(tx) = ui.session.borrow().as_ref().map(|s| s.tx.clone()) else {
                ui.notice("Connect to this account first.");
                return;
            };
            let owner = owner.clone();
            let weak = weak.clone();
            glib::MainContext::default().spawn_local(async move {
                let reply = crate::iq::Client::new(tx)
                    .request_on_main_loop(&owner, crate::iq::Kind::Set, crate::account_deletion::cancel_registration())
                    .await;
                let Some(ui) = weak.upgrade() else { return };
                match reply {
                    Ok(_) => {
                        ui.notice("Account deleted on the server");
                        ui.remove_local_account(owner);
                    }
                    Err(error) => ui.notice(&crate::account_deletion::failure_notice(&error)),
                }
            });
        });
        d.present(Some(&self.window));
    }
    pub fn new_chat(self: &Rc<Self>) {
        let live = !self.state.borrow().account.is_empty();
        let body = bx(true, 18);
        margins(&body, 24);
        let entry = gtk::SearchEntry::builder()
            .placeholder_text("Name or XMPP address")
            .build();
        body.append(&entry);
        let room_actions = bx(true, 6);
        body.append(&room_actions);
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        let (d, header) = self.dialog("New Conversation", &scroll(&body), 480, 560);
        for c in self.state.borrow().chats.clone() {
            if c.group || c.id == "saved" {
                continue;
            }
            let row = ContactRow::new(
                &c.name,
                Some(if live { c.jid.as_str() } else { c.subtitle.as_str() }),
                &avatar(&c, 36),
            )
            .pickable();
            let weak = Rc::downgrade(self);
            let d = d.clone();
            row.connect_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.select_chat(&c.id);
                    d.close();
                }
            });
            list.append(&row)
        }
        body.append(&list);
        let list = list.clone();
        entry.connect_search_changed(move |e| {
            let query = e.text().to_lowercase();
            let mut row = list.first_child();
            while let Some(c) = row {
                row = c.next_sibling();
                let text = c
                    .clone()
                    .downcast::<adw::ActionRow>()
                    .map(|r| r.title().to_lowercase())
                    .unwrap_or_default();
                c.set_visible(query.is_empty() || text.contains(&query));
            }
        });
        if live {
            let open = gtk::Button::with_label("Open");
            open.add_css_class("suggested-action");
            header.pack_end(&open);
            let weak = Rc::downgrade(self);
            let owner = self.state.borrow().account.clone();
            let dialog = d.clone();
            open.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if ui.state.borrow().account != owner {
                        return;
                    }
                    match protocol::bare(entry.text().as_str()) {
                        Ok(peer) => {
                            let id = ui.state.borrow_mut().chat_for(&peer).id.clone();
                            ui.select_chat(&id);
                            ui.persist();
                            dialog.close();
                        }
                        Err(e) => ui.notice(&e),
                    }
                }
            });
        }
        {
            for (title, action) in [("New Group", "group"), ("Join a Room", "room")] {
                let b = gtk::Button::with_label(title);
                let dialog = d.clone();
                self.weak_button(&b, move |s| {
                    dialog.close();
                    if action == "group" {
                        s.new_group()
                    } else if live {
                        s.join_room_dialog()
                    } else {
                        s.preview_form("Join a Room", &["Room address", "Nickname"])
                    }
                });
                room_actions.append(&b)
            }
        }
    }
    pub fn new_group(self: &Rc<Self>) {
        if !self.state.borrow().account.is_empty() {
            self.create_group_dialog();
            return;
        }
        let page = adw::PreferencesPage::new();
        let g = adw::PreferencesGroup::builder()
            .title("Group Details")
            .build();
        let name = adw::EntryRow::builder().title("Group name").build();
        g.add(&name);
        page.add(&g);
        let people = adw::PreferencesGroup::builder()
            .title("Choose People")
            .build();
        for c in self
            .state
            .borrow()
            .chats
            .iter()
            .filter(|c| !c.group && c.id != "saved")
        {
            let row = ContactRow::new(&c.name, None, &avatar(c, 32));
            let check = gtk::CheckButton::new();
            row.set_activatable_widget(Some(&check));
            row.add_suffix(&check);
            people.add(&row)
        }
        page.add(&people);
        let (d, h) = self.dialog("New Group", &page, 480, 560);
        let create = gtk::Button::with_label("Create Preview Group");
        create.add_css_class("suggested-action");
        h.pack_end(&create);
        let weak = Rc::downgrade(self);
        create.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                let title = name.text().trim().to_string();
                if title.is_empty() {
                    return;
                }
                let id = new_id();
                ui.state.borrow_mut().chats.push(Chat {
                    id: id.clone(),
                    name: title,
                    subtitle: "3 members".into(),
                    group: true,
                    color: "purple".into(),
                    notifications: "all".into(),
                    ..Default::default()
                });
                ui.select_chat(&id);
                d.close();
            }
        });
    }
    pub fn requests(self: &Rc<Self>) {
        self.requests_and_invitations();
    }
    pub fn contacts(self: &Rc<Self>) {
        let page = adw::PreferencesPage::new();
        let g = adw::PreferencesGroup::builder().title("Contacts").build();
        for c in self.state.borrow().chats.clone() {
            if c.group || c.id == "saved" {
                continue;
            }
            let row = ContactRow::new(
                &c.name,
                Some(if c.jid.is_empty() { &c.subtitle } else { &c.jid }),
                &avatar(&c, 36),
            )
            .pickable();
            let weak = Rc::downgrade(self);
            row.connect_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.select_chat(&c.id)
                }
            });
            g.add(&row)
        }
        page.add(&g);
        self.show_page("Contacts", &page);
    }
    pub fn archives(self: &Rc<Self>) {
        let page = adw::PreferencesPage::new();
        let g = adw::PreferencesGroup::builder()
            .title("Archived Chats")
            .build();
        let mut count = 0;
        for c in self.state.borrow().chats.clone() {
            if !c.archived {
                continue;
            }
            count += 1;
            let row = ContactRow::new(&c.name, None, &avatar(&c, 36)).pickable();
            let id = c.id.clone();
            let weak = Rc::downgrade(self);
            row.connect_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.select_chat(&id)
                }
            });
            let unarchive = icon_button("folder-open-symbolic", "Unarchive");
            let id = c.id;
            self.weak_button(&unarchive, move |s| {
                if let Some(c) = s.state.borrow_mut().chats.iter_mut().find(|c| c.id == id) {
                    c.archived = false;
                }
                s.persist();
                s.refresh_chats(None);
                s.archives();
            });
            row.add_suffix(&unarchive);
            g.add(&row)
        }
        page.add(&g);
        if count == 0 {
            self.show_page(
                "Archived Chats",
                &adw::StatusPage::builder()
                    .title("No Archived Chats")
                    .icon_name("folder-symbolic")
                    .build(),
            )
        } else {
            self.show_page("Archived Chats", &page)
        }
    }
    pub fn security(self: &Rc<Self>) {
        if !self.state.borrow().account.is_empty() {
            self.live_security();
            return;
        }
        let page = adw::PreferencesPage::new();
        let g = adw::PreferencesGroup::builder()
            .title("Encryption")
            .description("Preview controls only. No real keys are loaded or changed.")
            .build();
        let mode = adw::ComboRow::builder()
            .title("Encryption mode")
            .model(&gtk::StringList::new(&[
                "PQ OMEMO2",
                "Legacy OMEMO",
                "Unencrypted",
            ]))
            .build();
        let selected = ["PQ OMEMO2", "Legacy OMEMO", "Unencrypted"]
            .iter()
            .position(|m| m == &self.state.borrow().mode)
            .unwrap_or(0);
        mode.set_selected(selected as u32);
        let weak = Rc::downgrade(self);
        mode.connect_selected_notify(move |r| {
            if let Some(ui) = weak.upgrade() {
                ui.state.borrow_mut().mode =
                    ["PQ OMEMO2", "Legacy OMEMO", "Unencrypted"][r.selected() as usize].into();
            }
        });
        g.add(&mode);
        g.add(
            &adw::SwitchRow::builder()
                .title("Trust new fingerprints automatically")
                .subtitle("Fictional devices only")
                .build(),
        );
        page.add(&g);
        let devices = adw::PreferencesGroup::builder()
            .title("Devices and Fingerprints")
            .build();
        for (name, status) in [
            ("Mira · Laptop", "Verified"),
            ("Alex · Phone", "Needs review"),
            ("Your account · Other device", "Needs review"),
        ] {
            let row = adw::ActionRow::builder()
                .title(name)
                .subtitle(status)
                .activatable(true)
                .build();
            let weak = Rc::downgrade(self);
            row.connect_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    let d = adw::AlertDialog::builder()
                        .heading(name)
                        .body("Example fingerprint\nA12B C34D E56F 7890\n1234 5678 90AB CDEF")
                        .build();
                    d.add_responses(&[
                        ("cancel", "Cancel"),
                        ("block", "Block"),
                        ("trust", "Trust"),
                    ]);
                    d.present(Some(&ui.window));
                }
            });
            devices.add(&row)
        }
        page.add(&devices);
        self.dialog("Conversation Security", &page, 560, 480);
    }
    pub fn preferences(self: &Rc<Self>) {
        let dialog = adw::PreferencesDialog::builder()
            .title("Preferences")
            .search_enabled(true)
            .build();
        let general = adw::PreferencesPage::builder()
            .title("General")
            .icon_name("preferences-system-symbolic")
            .build();
        let appearance = adw::PreferencesGroup::builder().title("Appearance").build();
        let theme = adw::ComboRow::builder()
            .title("Style")
            .model(&gtk::StringList::new(&["System", "Light", "Dark"]))
            .build();
        theme.set_selected(match self.store.pref("style", "system").as_str() {
            "light" => 1,
            "dark" => 2,
            _ => 0,
        });
        let weak = Rc::downgrade(self);
        theme.connect_selected_notify(move |r| {
            if let Some(ui) = weak.upgrade() {
                let index = r.selected() as usize;
                adw::StyleManager::default().set_color_scheme(
                    [
                        adw::ColorScheme::Default,
                        adw::ColorScheme::ForceLight,
                        adw::ColorScheme::ForceDark,
                    ][index],
                );
                let _ = ui
                    .store
                    .set_pref("style", ["system", "light", "dark"][index]);
            }
        });
        appearance.add(&theme);
        {
            use crate::folder_tab_style::{TabStyle, PREF_KEY};
            let titles: Vec<&str> = TabStyle::ALL.iter().map(|s| s.title()).collect();
            let tabs = adw::ComboRow::builder()
                .title("Chat Group Tabs")
                .subtitle("What each tab in the chat group bar shows")
                .model(&gtk::StringList::new(&titles))
                .build();
            tabs.set_selected(TabStyle::from_key(&self.store.pref(PREF_KEY, "both")).index());
            let weak = Rc::downgrade(self);
            tabs.connect_selected_notify(move |r| {
                if let Some(ui) = weak.upgrade() {
                    let _ = ui.store.set_pref(PREF_KEY, TabStyle::from_index(r.selected()).key());
                    ui.rebuild_folders();
                }
            });
            appearance.add(&tabs);
        }
        let emoji = adw::SwitchRow::builder()
            .title("Large emoji")
            .subtitle("Enlarge messages containing only emoji")
            .active(self.big_emoji.get())
            .build();
        let weak = Rc::downgrade(self);
        emoji.connect_active_notify(move |r| {
            if let Some(ui) = weak.upgrade() {
                ui.big_emoji.set(r.is_active());
                let _ = ui
                    .store
                    .set_pref("big_emoji", if r.is_active() { "true" } else { "false" });
                ui.render_messages(false);
            }
        });
        appearance.add(&emoji);
        general.add(&appearance);
        let behavior = adw::PreferencesGroup::builder().title("Behavior").build();
        let background = adw::SwitchRow::builder()
            .title("Keep running in the background when closed")
            .subtitle("Keep accounts connected and messages arriving after the window is closed")
            .active(self.store.pref("keep-running-in-background", "true") == "true")
            .build();
        let weak = Rc::downgrade(self);
        background.connect_active_notify(move |row| {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.store.set_pref(
                    "keep-running-in-background",
                    if row.is_active() { "true" } else { "false" },
                );
            }
        });
        behavior.add(&background);
        general.add(&behavior);
        let translation = adw::PreferencesGroup::builder()
            .title("Translation")
            .description("Choose the website opened when translating text")
            .build();
        let providers = [
            crate::translation::Provider::LibreTranslate.title(),
            crate::translation::Provider::Google.title(),
        ];
        let provider = adw::ComboRow::builder()
            .title("Translation provider")
            .model(&gtk::StringList::new(&providers))
            .build();
        provider.set_selected(
            match crate::translation::Provider::from_pref(
                &self.store.pref(crate::translation::PREF_KEY, "libretranslate"),
            ) {
                crate::translation::Provider::Google => 1,
                crate::translation::Provider::LibreTranslate => 0,
            },
        );
        let weak = Rc::downgrade(self);
        provider.connect_selected_notify(move |row| {
            if let Some(ui) = weak.upgrade() {
                let provider = if row.selected() == 1 {
                    crate::translation::Provider::Google
                } else {
                    crate::translation::Provider::LibreTranslate
                };
                let _ = ui
                    .store
                    .set_pref(crate::translation::PREF_KEY, provider.pref_value());
            }
        });
        translation.add(&provider);
        general.add(&translation);
        let downloads=adw::PreferencesGroup::builder().title("Automatic Downloads").description("Download files from contacts and joined groups while viewing the conversation.").build();
        let enabled=adw::SwitchRow::builder().title("Automatically download media").subtitle("Photos, videos, audio and stickers").active(self.auto_download_enabled.get()).build();
        let size=adw::SpinRow::with_range(1.,4000.,1.);size.set_title("Maximum file size");size.set_subtitle("MB per file");size.set_value((self.auto_download_limit.get()/1024/1024) as f64);size.set_sensitive(enabled.is_active());
        let weak=Rc::downgrade(self);enabled.connect_active_notify(move|row|{if let Some(ui)=weak.upgrade(){ui.auto_download_enabled.set(row.is_active());ui.downloads.borrow_mut().reset_automatic();let _=ui.store.set_pref("auto_download_files",if row.is_active(){"true"}else{"false"});}});
        enabled.bind_property("active",&size,"sensitive").sync_create().build();
        let weak=Rc::downgrade(self);size.connect_value_notify(move|row|{if let Some(ui)=weak.upgrade(){let mb=row.value() as u64;ui.auto_download_limit.set(mb*1024*1024);ui.downloads.borrow_mut().reset_automatic();let _=ui.store.set_pref("auto_download_limit_mb",&mb.to_string());}});
        downloads.add(&enabled);downloads.add(&size);general.add(&downloads);
        general.add(&crate::media_cache_ui::group(self));
        let compression = adw::PreferencesGroup::builder().title("Compression").build();
        for (title, subtitle, setting) in [
            ("Video quality", Some("Size of videos sent compressed"), crate::send_modes_ui::VIDEO_QUALITY),
            ("Picture size", None, crate::send_modes_ui::PICTURE_SIZE),
            ("Audio quality", None, crate::send_modes_ui::AUDIO_QUALITY),
        ] {
            let (key, _, choices) = setting;
            let shown: Vec<&str> = choices.iter().map(|(_, shown)| *shown).collect();
            let row = adw::ComboRow::builder().title(title).model(&gtk::StringList::new(&shown)).build();
            if let Some(subtitle) = subtitle {
                row.set_subtitle(subtitle);
            }
            let current = self.compression_pref(setting);
            row.set_selected(choices.iter().position(|(value, _)| *value == current).unwrap_or(0) as u32);
            let weak = Rc::downgrade(self);
            row.connect_selected_notify(move |row| {
                if let (Some(ui), Some((value, _))) = (weak.upgrade(), choices.get(row.selected() as usize)) {
                    let _ = ui.store.set_pref(key, value);
                }
            });
            compression.add(&row);
        }
        let reduction = adw::ActionRow::builder()
            .title("Video bitrate reduction")
            .subtitle("How much of the original video bitrate is dropped when compressing")
            .build();
        let (key, default) = crate::send_modes_ui::VIDEO_REDUCTION;
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 10.0, 90.0, 5.0);
        scale.set_width_request(200);
        scale.set_valign(gtk::Align::Center);
        scale.set_round_digits(0);
        scale.set_draw_value(true);
        scale.set_format_value_func(|_, value| format!("{value:.0} %"));
        for mark in [10.0, 50.0, 90.0] {
            scale.add_mark(mark, gtk::PositionType::Bottom, None);
        }
        let stored = self.store.pref(key, default);
        let current = crate::send_prep::Quality::from_prefs("", "", "", &stored).video_reduction;
        scale.set_value(f64::from(current));
        let weak = Rc::downgrade(self);
        scale.connect_value_changed(move |scale| {
            let snapped = ((scale.value() / 5.0).round() * 5.0).clamp(10.0, 90.0);
            if snapped != scale.value() {
                // Snapping changes the value again; that call saves it.
                scale.set_value(snapped);
                return;
            }
            if let Some(ui) = weak.upgrade() {
                let _ = ui.store.set_pref(key, &(snapped as u8).to_string());
            }
        });
        reduction.add_suffix(&scale);
        compression.add(&reduction);
        general.add(&compression);
        let owner = self.state.borrow().account.clone();
        let privacy_page = adw::PreferencesPage::builder()
            .title("Privacy")
            .icon_name("system-lock-screen-symbolic")
            .build();
        let privacy = adw::PreferencesGroup::builder()
            .title("Contacts and Activity")
            .build();
        let notifications = adw::PreferencesGroup::builder()
            .title("Notifications")
            .build();
        if !owner.is_empty() {
            let blocked = NavRow::new(
                "changes-prevent-symbolic",
                "Blocked Contacts",
                Some(self.blocking_summary().as_str()),
            );
            let weak = Rc::downgrade(self);
            blocked.connect_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.blocked_contacts();
                }
            });
            privacy.add(&blocked);
        }
        for (key, title, description, default) in [
            (
                "typing",
                "Share typing status",
                "Let the other person know when composing",
                true,
            ),
            (
                "delivery_receipts",
                "Send delivery receipts",
                "Receipt by this client; never a read receipt",
                false,
            ),
            (
                "notifications",
                "Desktop notifications",
                "Notify about incoming messages",
                true,
            ),
            (
                "message_previews",
                "Message previews",
                "Show text in desktop notifications",
                false,
            ),
            (
                "offer_send_anyway",
                "Offer Send Anyway",
                "In group chats, offer to send an encrypted message to the members who have keys, then keep doing so for 30 minutes",
                true,
            ),
            (
                crate::presence_privacy::LAST_SEEN,
                crate::presence_privacy::OPTIONS[0].1,
                crate::presence_privacy::OPTIONS[0].2,
                true,
            ),
            (
                crate::presence_privacy::CONTACT_STATUS,
                crate::presence_privacy::OPTIONS[1].1,
                crate::presence_privacy::OPTIONS[1].2,
                true,
            ),
            (
                crate::presence_privacy::HATS,
                crate::presence_privacy::OPTIONS[2].1,
                crate::presence_privacy::OPTIONS[2].2,
                true,
            ),
        ] {
            let row = adw::SwitchRow::builder()
                .title(title)
                .subtitle(description)
                .active(self.preference(key, default))
                .build();
            let weak = Rc::downgrade(self);
            let owner = owner.clone();
            row.connect_active_notify(move |r| {
                if let Some(ui) = weak.upgrade() {
                    let _ = ui.store.set_pref(
                        &format!("{key}:{owner}"),
                        if r.is_active() { "true" } else { "false" },
                    );
                    ui.presence_privacy_changed();
                }
            });
            if matches!(key, "notifications" | "message_previews") {
                notifications.add(&row)
            } else {
                privacy.add(&row)
            }
        }
        let clean_links = adw::SwitchRow::builder()
            .title("Clean pasted links")
            .subtitle("Remove tracking parameters such as utm_source and fbclid when you paste a link")
            .active(self.store.pref(crate::link_cleaner::PREFERENCE, "true") == "true")
            .build();
        let weak = Rc::downgrade(self);
        clean_links.connect_active_notify(move |row| {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.store.set_pref(
                    crate::link_cleaner::PREFERENCE,
                    if row.is_active() { "true" } else { "false" },
                );
            }
        });
        privacy.add(&clean_links);
        let link_rules = adw::SwitchRow::builder()
            .title("Update link-cleaning rules")
            .subtitle("Download the ClearURLs tracking list once a day. Off: only the built-in list is used and nothing is requested")
            .active(self.store.pref(crate::link_rules::PREFERENCE, "false") == "true")
            .build();
        let weak = Rc::downgrade(self);
        link_rules.connect_active_notify(move |row| {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.store.set_pref(
                    crate::link_rules::PREFERENCE,
                    if row.is_active() { "true" } else { "false" },
                );
                if !row.is_active() {
                    crate::link_rules::forget();
                }
            }
        });
        clean_links.bind_property("active", &link_rules, "sensitive").sync_create().build();
        privacy.add(&link_rules);
        let strip_metadata = adw::SwitchRow::builder()
            .title("Remove metadata from media you send")
            .subtitle("Location, camera and dates are removed from original pictures, videos and audio. Compressed media never keeps them.")
            .active(self.store.pref(crate::send_modes_ui::STRIP_PREF, "true") == "true")
            .build();
        let weak = Rc::downgrade(self);
        strip_metadata.connect_active_notify(move |row| {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.store.set_pref(
                    crate::send_modes_ui::STRIP_PREF,
                    if row.is_active() { "true" } else { "false" },
                );
            }
        });
        privacy.add(&strip_metadata);
        if !owner.is_empty() {
            let read = adw::SwitchRow::builder()
                .title("Send read receipts")
                .subtitle("Tell contacts when you have actually viewed their messages")
                .active(self.read_receipts_enabled())
                .build();
            let spinner = gtk::Spinner::new();
            spinner.set_visible(false);
            spinner.set_tooltip_text(Some("Saving read receipt preference"));
            read.add_suffix(&spinner);
            let changing = Rc::new(Cell::new(false));
            let pending = Rc::new(Cell::new(false));
            let weak = Rc::downgrade(self);
            let account = owner.clone();
            read.connect_active_notify(move |row| {
                if changing.get() || pending.replace(true) {
                    return;
                }
                let Some(ui) = weak
                    .upgrade()
                    .filter(|ui| ui.state.borrow().account == account)
                else {
                    pending.set(false);
                    return;
                };
                if row.is_active() == ui.read_receipts_enabled() {
                    pending.set(false);
                    return;
                }
                row.set_sensitive(false);
                spinner.set_visible(true);
                spinner.set_spinning(true);
                let update = ui.set_read_receipts(row.is_active());
                let weak_ui = Rc::downgrade(&ui);
                let weak_row = row.downgrade();
                let weak_spinner = spinner.downgrade();
                let account = account.clone();
                let changing = changing.clone();
                let pending = pending.clone();
                glib::spawn_future_local(async move {
                    let result = update.await;
                    let ui = weak_ui
                        .upgrade()
                        .filter(|ui| ui.state.borrow().account == account);
                    if let (Some(ui), Some(row)) = (ui.as_ref(), weak_row.upgrade()) {
                        changing.set(true);
                        row.set_active(ui.read_receipts_enabled());
                        row.set_sensitive(true);
                        changing.set(false);
                    }
                    if let Some(spinner) = weak_spinner.upgrade() {
                        spinner.set_spinning(false);
                        spinner.set_visible(false);
                    }
                    pending.set(false);
                    if let (Some(ui), Err(error)) = (ui, result) {
                        ui.notice(&error);
                    }
                });
            });
            privacy.add(&read);
        }
        general.add(&notifications);
        privacy_page.add(&privacy);
        if !owner.is_empty() {
            privacy_page.add(&self.link_preview_preferences());
            let gifs = adw::PreferencesGroup::builder().title("GIFs").build();
            let row = adw::ActionRow::builder()
                .title("GIF search")
                .subtitle("Add, replace or remove this account’s GIF provider API keys")
                .activatable(true)
                .build();
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            let weak = Rc::downgrade(self);
            let parent = dialog.downgrade();
            let account = owner.clone();
            let generation = self.generation.get();
            row.connect_activated(move |_| {
                if let (Some(ui), Some(parent)) = (weak.upgrade(), parent.upgrade()) {
                    if ui.generation.get() != generation || ui.state.borrow().account != account {
                        return;
                    }
                    // Preferences is also a first-class entry point to the GIF library. Do not
                    // depend on the media pane having been opened first.
                    ui.make_media();
                    let page = ui.gif_page.borrow().clone();
                    if let Some(page) = page {
                        page.settings(&parent);
                    } else {
                        ui.notice("GIF library is still loading. Try again shortly.");
                    }
                }
            });
            gifs.add(&row);
            general.add(&gifs);
        }
        dialog.add(&general);
        dialog.add(&privacy_page);
        let behavior = adw::PreferencesPage::builder()
            .title("Behavior")
            .icon_name("input-keyboard-symbolic")
            .build();
        let completion = adw::PreferencesGroup::builder()
            .title("Emoji completion")
            .description("How :name suggestions appear and are accepted")
            .build();
        let basic = gtk::CheckButton::new();
        let discord = gtk::CheckButton::new();
        discord.set_group(Some(&basic));
        let discord_style = crate::emoji_completion::discord_style();
        basic.set_active(!discord_style);
        discord.set_active(discord_style);
        for (check, title, subtitle) in [
            (&basic, "Basic", "Suggest from the first character; Tab accepts and Enter always sends"),
            (&discord, "Discord", "Suggest after two characters; Tab or Enter accepts. Move the cursor before the last letter and press Enter to send as typed"),
        ] {
            let row = adw::ActionRow::builder()
                .title(title)
                .subtitle(subtitle)
                .activatable_widget(check)
                .build();
            row.add_prefix(check);
            completion.add(&row);
        }
        let weak = Rc::downgrade(self);
        discord.connect_active_notify(move |r| {
            if let Some(ui) = weak.upgrade() {
                crate::emoji_completion::set_discord_style(r.is_active());
                let _ = ui.store.set_pref(
                    "discord_emoji_completion",
                    if r.is_active() { "true" } else { "false" },
                );
            }
        });
        behavior.add(&completion);
        let stickers = adw::PreferencesGroup::builder()
            .title("Stickers")
            .build();
        let keep_open = adw::SwitchRow::builder()
            .title("Keep stickers tab open after sending")
            .subtitle("When off, the tab closes after a sticker is sent. Hold Shift while clicking a sticker to keep it open.")
            .active(self.store.pref(crate::media_library_ui::STICKERS_KEEP_OPEN, "true") != "false")
            .build();
        let weak = Rc::downgrade(self);
        keep_open.connect_active_notify(move |row| {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.store.set_pref(
                    crate::media_library_ui::STICKERS_KEEP_OPEN,
                    if row.is_active() { "true" } else { "false" },
                );
            }
        });
        stickers.add(&keep_open);
        behavior.add(&stickers);
        let media = adw::PreferencesGroup::builder().title("Media").build();
        let external = adw::SwitchRow::builder()
            .title("Open media in another app")
            .subtitle("Opens downloaded photos and videos in the system default app instead of the built-in viewer. Media that is not downloaded yet still opens the viewer.")
            .active(self.store.pref(crate::media::OPEN_EXTERNALLY, "false") == "true")
            .build();
        let weak = Rc::downgrade(self);
        external.connect_active_notify(move |row| {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.store.set_pref(
                    crate::media::OPEN_EXTERNALLY,
                    if row.is_active() { "true" } else { "false" },
                );
                crate::focus_pause::apply_external_setting(&ui);
            }
        });
        if cfg!(feature = "preview") {
            media.add(&external);
        let ask = adw::SwitchRow::builder()
            .title("Ask which app to use")
            .subtitle("Shows the desktop's application chooser each time, through the standard freedesktop portal.")
            .active(self.store.pref(crate::media::ASK_APP, "false") == "true")
            .build();
        let weak = Rc::downgrade(self);
        ask.connect_active_notify(move |row| {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.store.set_pref(crate::media::ASK_APP, if row.is_active() { "true" } else { "false" });
            }
        });
        external.bind_property("active", &ask, "sensitive").sync_create().build();
            media.add(&ask);
        }
        let pause = adw::SwitchRow::builder()
            .title("Pause videos and animations when the window loses focus")
            .subtitle("Videos and animated media stop while another window is in front, and go on when this one is back.")
            .active(crate::focus_pause::enabled(&self.store.pref(crate::focus_pause::PAUSE_WHEN_UNFOCUSED, "true")))
            .build();
        let weak = Rc::downgrade(self);
        pause.connect_active_notify(move |row| {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.store.set_pref(crate::focus_pause::PAUSE_WHEN_UNFOCUSED, if row.is_active() { "true" } else { "false" });
            }
        });
        media.add(&pause);
        behavior.add(&media);
        self.add_double_click_preferences(&behavior);
        dialog.add(&behavior);
        let account = adw::PreferencesPage::builder()
            .title("Account")
            .icon_name("avatar-default-symbolic")
            .build();
        let g = adw::PreferencesGroup::new();
        for (title, action) in [
            ("Accounts", "accounts"),
            ("Encryption and Devices", "security"),
        ] {
            let row = adw::ActionRow::builder()
                .title(title)
                .activatable(true)
                .build();
            let weak = Rc::downgrade(self);
            row.connect_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if action == "accounts" {
                        ui.accounts_dialog()
                    } else {
                        ui.security()
                    }
                }
            });
            g.add(&row)
        }
        account.add(&g);
        dialog.add(&account);
        crate::monero_settings_ui::add(self, &dialog);
        crate::lan_sync_ui::add_preferences(self,&dialog);
        crate::chat_groups_ui::add(self, &dialog);
        if owner.is_empty() {
            for (title, icon, groups) in [
                (
                    "Privacy",
                    "channel-secure-symbolic",
                    vec![
                        (
                            "Privacy and Security",
                            vec![
                                "Send read receipts",
                                "Sync read state between devices",
                                "Show presence to contacts",
                            ],
                        ),
                        (
                            "Media",
                            vec![
                                "Load link previews",
                                "Load location previews",
                                "Download photos automatically",
                            ],
                        ),
                        (
                            "Storage",
                            vec![
                                "Keep local conversation history",
                                "Reduce background activity",
                            ],
                        ),
                    ],
                ),
                (
                    "Chat",
                    "mail-message-new-symbolic",
                    vec![
                        (
                            "Chat behavior",
                            vec![
                                "Reply on double click",
                                "Show message details",
                                "Pause media when minimized",
                                "Remember drafts",
                            ],
                        ),
                        (
                            "Messages",
                            vec![
                                "Render Markdown articles",
                                "Show partial spoilers",
                            ],
                        ),
                        (
                            "Animation",
                            vec![
                                "Animate stickers",
                                "Animate emoji",
                                "Play GIFs automatically",
                            ],
                        ),
                    ],
                ),
            ] {
                let p = adw::PreferencesPage::builder()
                    .title(title)
                    .icon_name(icon)
                    .build();
                for (name, rows) in groups {
                    let g = adw::PreferencesGroup::builder()
                        .title(name)
                        .description("Offline preview settings")
                        .build();
                    for title in rows {
                        g.add(&adw::SwitchRow::builder().title(title).active(true).build())
                    }
                    p.add(&g)
                }
                dialog.add(&p)
            }
        }
        self.track_dialog(&dialog);
        dialog.present(Some(&self.window));
    }
    pub fn shortcuts(self: &Rc<Self>) {
        let d = adw::ShortcutsDialog::new();
        for (title, items) in [
            (
                "Conversations",
                vec![
                    ("New conversation", "<Control>n"),
                    ("Search", "<Control>f"),
                    ("Attach files", "<Control>o"),
                    ("Previous folder", "<Alt>Left"),
                    ("Next folder", "<Alt>Right"),
                    ("Previous chat", "<Alt>Up"),
                    ("Next chat", "<Alt>Down"),
                ],
            ),
            (
                "View",
                vec![("Media sidebar", "F9"), ("Emoji panel", "<Control>e"),
                    ("Sticker panel", "<Control>s"), ("GIF panel", "<Control>g"),
                    ("Preferences", "<Control>comma")],
            ),
            (
                "Messages",
                vec![
                    ("Send", "Return"), ("New line", "<Shift>Return"),
                    ("Scroll messages up", "Page_Up"), ("Scroll messages down", "Page_Down"),
                    ("Jump to latest message", "End"),
                ],
            ),
            (
                "Edit Picture",
                crate::picture_editor_ui::EDITOR_SHORTCUTS
                    .iter()
                    .map(|(_, name, keys)| (*name, *keys))
                    .collect(),
            ),
        ] {
            let section = adw::ShortcutsSection::new(Some(title));
            for (name, key) in items {
                // Alternatives are written `a|b` for binding; the window lists them side by side.
                section.add(adw::ShortcutsItem::new(name, &key.replace('|', " ")))
            }
            d.add(section)
        }
        self.track_dialog(&d);
        d.present(Some(&self.window));
    }
    pub fn preview_form(self: &Rc<Self>, title: &str, fields: &[&str]) {
        let page = adw::PreferencesPage::new();
        let g = adw::PreferencesGroup::builder()
            .title(title)
            .description("Local form preview. Nothing is published or connected.")
            .build();
        for title in fields {
            g.add(&adw::EntryRow::builder().title(*title).build())
        }
        page.add(&g);
        let (d, h) = self.dialog(title, &page, 520, 440);
        let save = gtk::Button::with_label("Save Preview");
        save.add_css_class("suggested-action");
        h.pack_end(&save);
        save.connect_clicked(move |_| {
            d.close();
        });
    }
    pub fn forward(self: &Rc<Self>, messages: Vec<Message>) {
        if messages.is_empty() {
            return;
        }
        let owner = self.state.borrow().account.clone();
        if !owner.is_empty()
            && messages.iter().any(|m| {
                (m.kind != "text" && m.poll.is_none()) || m.unavailable || m.unsupported_attachment
            })
        {
            self.notice("Only decrypted text and polls can be forwarded here. Attachments need a fresh upload.");
            return;
        }
        let page = adw::PreferencesPage::new();
        let source_group = self.state.borrow().current().group;
        let options = adw::PreferencesGroup::new();
        let hide = adw::SwitchRow::builder()
            .title("Hide Sender")
            .subtitle("Send a copy without the original sender and date.")
            .build();
        options.add(&hide);
        page.add(&options);
        let g = adw::PreferencesGroup::builder()
            .title("Choose a Conversation")
            .build();
        page.add(&g);
        let (d, _) = self.dialog("Forward Messages", &page, 520, 480);
        for c in self.state.borrow().chats.clone() {
            let row = ContactRow::new(&c.name, None, &avatar(&c, 32)).pickable();
            let messages = messages.clone();
            let owner = owner.clone();
            let weak = Rc::downgrade(self);
            let d = d.clone();
            let hide = hide.clone();
            row.connect_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if ui.state.borrow().account != owner {
                        return;
                    }
                    ui.select_chat(&c.id);
                    let hide_sender = hide.is_active();
                    let messages = messages.clone();
                    let owner = owner.clone();
                    let dialog = d.downgrade();
                    ui.choose_sending(move |ui, mode| {
                        let Some(dialog) = dialog.upgrade() else {
                            return;
                        };
                        if mode == Mode::Legacy && messages.iter().any(|m| m.poll.is_some()) {
                            ui.notice("Structured encrypted polls require OMEMO 2");
                            return;
                        }
                        for m in &messages {
                            let attribution = (!hide_sender)
                                .then(|| crate::forwarding::original(m, &owner, source_group));
                            if let Some(mut poll) = m.poll.clone() {
                                poll.closed = false;
                                if !ui.send_poll_text_attribution(
                                    poll,
                                    m.poll_fallback,
                                    if m.poll_source() == crate::polls::Source::Legacy {
                                        ""
                                    } else {
                                        &m.text
                                    },
                                    attribution,
                                ) {
                                    return;
                                }
                                continue;
                            }
                            if let Some(id) =
                                ui.forward_content(&m, attribution)
                            {
                                if let Some(sent) = ui
                                    .state
                                    .borrow_mut()
                                    .current_mut()
                                    .messages
                                    .iter_mut()
                                    .find(|m| m.id == id)
                                {
                                    sent.options = m.options.clone();
                                    sent.gif_index = m.gif_index
                                }
                            } else {
                                return;
                            }
                        }
                        ui.render_messages(true);
                        dialog.close();
                    });
                }
            });
            g.add(&row)
        }
    }
    pub fn forwarded_details(self: &Rc<Self>, attribution: &crate::forwarding::Attribution) {
        let page = adw::PreferencesPage::new();
        let group = adw::PreferencesGroup::builder()
            .description("Attribution provided by the person who forwarded this message.")
            .build();
        let row = adw::ActionRow::builder()
            .title("Original Sender")
            .subtitle(&attribution.name)
            .use_markup(false)
            .build();
        let copy = gtk::Button::from_icon_name("edit-copy-symbolic");
        copy.set_tooltip_text(Some("Copy Sender"));
        copy.set_valign(gtk::Align::Center);
        let name = attribution.name.clone();
        let clipboard = self.window.clipboard();
        copy.connect_clicked(move |_| clipboard.set_text(&name));
        row.add_suffix(&copy);
        group.add(&row);
        group.add(
            &adw::ActionRow::builder()
                .title("Original Date")
                .subtitle(if attribution.date == 0 {
                    "Unknown date".into()
                } else {
                    attribution.stamp()
                })
                .use_markup(false)
                .build(),
        );
        page.add(&group);
        self.dialog("Forwarded Message", &page, 480, 300);
    }
    pub fn message_details(self: &Rc<Self>, m: &Message) {
        let page = adw::PreferencesPage::new();
        let g = adw::PreferencesGroup::builder().title("Message").build();
        for (title, value) in [
            ("Sender", m.author.clone()),
            (
                "Time",
                if m.timestamp.is_empty() {
                    m.time.clone()
                } else {
                    m.timestamp.clone()
                },
            ),
            (
                "Encryption",
                if m.unavailable {
                    "Not decrypted".into()
                } else if m.encrypted {
                    if self.state.borrow().account.is_empty() {
                        "Encrypted fixture".into()
                    } else if m.own
                        && matches!(m.delivery.as_str(), "sending" | "failed" | "uncertain")
                    {
                        format!("{} selected · delivery not confirmed", m.mode().name())
                    } else {
                        m.mode().name().into()
                    }
                } else {
                    "Unencrypted".into()
                },
            ),
            ("Delivery", m.delivery.clone()),
            ("Message ID", m.wire_id.clone()),
        ] {
            if title == "Message ID" && m.own && !m.failure_reason.is_empty() {
                g.add(
                    &adw::ActionRow::builder()
                        .title("What Went Wrong")
                        .subtitle(crate::text_safety::failure_reason(&m.failure_reason))
                        .use_markup(false)
                        .build(),
                );
            }
            g.add(
                &adw::ActionRow::builder()
                    .title(title)
                    .subtitle(value)
                    .use_markup(false)
                    .build(),
            )
        }
        if m.own && !m.skipped_members.is_empty() {
            g.add(
                &adw::ActionRow::builder()
                    .title("Sent Partially")
                    .subtitle("This message is encrypted and was sent, but not to the room members listed below. Their keys could not be used, so they cannot read it.")
                    .use_markup(false)
                    .build(),
            );
            for (member, why) in &m.skipped_members {
                g.add(
                    &adw::ActionRow::builder()
                        .title(crate::text_safety::visible(member, 128))
                        .subtitle(crate::text_safety::visible(why, 200))
                        .use_markup(false)
                        .build(),
                );
            }
        }
        if !m.fingerprint.is_empty() {
            g.add(
                &adw::ActionRow::builder()
                    .title("Sender Fingerprint")
                    .subtitle(&m.fingerprint)
                    .use_markup(false)
                    .build(),
            );
        }
        if m.edited {
            for (index, content) in m.edit_history.iter().enumerate() {
                g.add(
                    &adw::ActionRow::builder()
                        .title(if index == 0 {
                            "Original".into()
                        } else {
                            format!("Edit {index}")
                        })
                        .subtitle(content)
                        .use_markup(false)
                        .build(),
                );
            }
        }
        let state = self.state.borrow();
        let failures = self.store.message_failures(&state.account, &state.current().jid, &m.id);
        drop(state);
        let failures = failures.unwrap_or_default();
        if !failures.is_empty() || m.delivery == "failed" {
            let group = adw::PreferencesGroup::builder().title("Failure Details").build();
            if failures.is_empty() {
                group.add(&adw::ActionRow::builder().title("No failure reason was saved by the earlier build")
                    .subtitle("Retry the retained message to record a new diagnostic.").use_markup(false).build());
            }
            for failure in failures {
                let row = adw::ActionRow::builder().title(&failure.stage)
                    .subtitle(format!("{} · {}", failure.time, failure.detail))
                    .subtitle_lines(0).subtitle_selectable(true).use_markup(false).build();
                let copy = icon_button("edit-copy-symbolic", "Copy failure details");
                copy.set_valign(gtk::Align::Center);
                let clipboard = self.window.clipboard();
                let value = format!("Message: {}\nTime: {}\nStage: {}\n{}", m.wire_id, failure.time, failure.stage, failure.detail);
                copy.connect_clicked(move |_| clipboard.set_text(&value));
                row.add_suffix(&copy);
                group.add(&row);
            }
            page.add(&group);
        }
        page.add(&g);
        self.dialog("Message Details", &page, 520, 440);
    }
    pub fn retry(self: &Rc<Self>, id: &str) {
        if self.retry_queued_message(id) {
            return;
        }
        if self
            .state
            .borrow()
            .message(id)
            .is_some_and(|m| m.upload.is_some())
        {
            let id = id.to_string();
            self.choose_sending(move |ui, mode| {
                let peer = ui.state.borrow().current().jid.clone();
                ui.start_upload_with_mode(&peer, &id, mode);
            });
            return;
        }
        let attachment = self.state.borrow().message(id).is_some_and(|m| m.attachment.is_some());
        if attachment {
            let id = id.to_owned();
            self.choose_sending(move |ui, mode| ui.retry_prepared(&id, Some(mode)));
        } else {
            self.retry_prepared(id, None);
        }
    }
    fn retry_prepared(self: &Rc<Self>, id: &str, approved: Option<crate::encryption_policy::Mode>) {
        let state = self.state.borrow();
        let file_mode_changed = state.message(id).is_some_and(|message| {
            message.attachment.is_some()
                && (approved != Some(message.mode())
                    || self.fingerprint_for_send(message.mode()).as_deref() != Some(&message.fingerprint))
        });
        drop(state);
        if file_mode_changed {
            self.notice("This attachment uses another encryption mode or identity. Restore its encryption setting to retry; the retained file is kept.");
            return;
        }
        if !self.online.get() {
            self.notice("Reconnect before retrying");
            return;
        }
        let owner = self.state.borrow().account.clone();
        let chat = self.state.borrow().active.clone();
        let id = id.to_string();
        let revision = self.encryption_revision.get();
        let d=adw::AlertDialog::builder().heading("Retry Message?").body("It may already have been received. Retrying can create a duplicate on clients that do not deduplicate IDs.").build();
        d.add_responses(&[("cancel", "Cancel"), ("retry", "Retry")]);
        let weak = Rc::downgrade(self);
        d.connect_response(None, move |_, r| {
            if r == "retry" {
                if let Some(ui) = weak.upgrade() {
                    if ui.state.borrow().account != owner || ui.state.borrow().active != chat {
                        return;
                    }
                    if ui.encryption_revision.get() != revision {
                        ui.notice("Encryption settings changed while confirming. Retry the retained attachment again.");
                        return;
                    }
                    let mut s = ui.state.borrow_mut();
                    let peer = s.current().jid.clone();
                    if let Some(m) = s.current_mut().messages.iter_mut().find(|m| m.id == id) {
                        m.delivery = "sending".into();
                        m.failure_reason.clear();
                        let message = m.clone();
                        drop(s);
                        if ui.persist() {
                            ui.command(protocol::Command::Send {
                                peer,
                                message,
                                quote: String::new(),
                            });
                        }
                    }
                }
            }
        });
        d.present(Some(&self.window));
    }
    pub fn new_poll(self: &Rc<Self>) {
        fn editor(title: &str, page: &adw::PreferencesPage) -> gtk::TextView {
            let group = adw::PreferencesGroup::builder().title(title).build();
            let view = gtk::TextView::builder()
                .wrap_mode(gtk::WrapMode::WordChar)
                .top_margin(10)
                .bottom_margin(10)
                .left_margin(12)
                .right_margin(12)
                .build();
            view.update_property(&[gtk::accessible::Property::Label(title)]);
            let scroller = scroll(&view);
            scroller.set_min_content_height(60);
            scroller.set_max_content_height(120);
            group.add(&scroller);
            page.add(&group);
            view
        }
        fn add_option(fields: &Rc<RefCell<Vec<adw::EntryRow>>>, group: &adw::PreferencesGroup) {
            if fields.borrow().len() >= 32 {
                return;
            }
            let row = adw::EntryRow::builder()
                .title(format!("Option {}", fields.borrow().len() + 1))
                .build();
            let remove = icon_button("user-trash-symbolic", "Remove option");
            remove.add_css_class("flat");
            remove.set_valign(gtk::Align::Center);
            row.add_suffix(&remove);
            let weak = Rc::downgrade(fields);
            let parent = group.downgrade();
            let item = row.downgrade();
            remove.connect_clicked(move |_| {
                if let (Some(fields), Some(group), Some(row)) =
                    (weak.upgrade(), parent.upgrade(), item.upgrade())
                {
                    group.remove(&row);
                    fields.borrow_mut().retain(|r| r != &row);
                    for (i, r) in fields.borrow().iter().enumerate() {
                        r.set_title(&format!("Option {}", i + 1));
                    }
                }
            });
            group.add(&row);
            fields.borrow_mut().push(row);
        }
        let owner = self.state.borrow().account.clone();
        let chat = self.state.borrow().active.clone();
        let generation = self.generation.get();
        let page = adw::PreferencesPage::new();
        let question = editor("Question", &page);
        let description = editor("Description (optional)", &page);
        let options = adw::PreferencesGroup::builder().title("Options").build();
        let fields = Rc::new(RefCell::new(Vec::new()));
        add_option(&fields, &options);
        add_option(&fields, &options);
        page.add(&options);
        let add = gtk::Button::with_label("Add Option");
        let control = adw::PreferencesGroup::new();
        control.add(&add);
        page.add(&control);
        let rows = fields.clone();
        let group = options.downgrade();
        add.connect_clicked(move |_| {
            if let Some(group) = group.upgrade() {
                add_option(&rows, &group);
            }
        });
        let settings = adw::PreferencesGroup::builder()
            .description("Votes are visible to everyone in this conversation.")
            .build();
        let multiple = adw::SwitchRow::builder()
            .title("Multiple Selections")
            .build();
        settings.add(&multiple);
        let fallback = adw::SwitchRow::builder()
            .title("Include Readable Fallback")
            .subtitle("Allows clients without poll support to read the choices.")
            .active(true)
            .build();
        settings.add(&fallback);
        page.add(&settings);
        let (dialog, header) = self.dialog("New Poll", &page, 520, 640);
        let send = gtk::Button::with_label(if owner.is_empty() {
            "Create Preview Poll"
        } else {
            "Create Poll"
        });
        send.add_css_class("suggested-action");
        header.pack_end(&send);
        let weak = Rc::downgrade(self);
        send.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                if ui.generation.get() != generation
                    || ui.state.borrow().account != owner
                    || ui.state.borrow().active != chat
                {
                    return;
                }
                let value = |view: &gtk::TextView| {
                    let b = view.buffer();
                    b.text(&b.start_iter(), &b.end_iter(), true).to_string()
                };
                let emoji = [
                    "1️⃣", "2️⃣", "3️⃣", "4️⃣", "5️⃣", "6️⃣", "7️⃣", "8️⃣", "9️⃣", "🔟", "🔴", "🟠", "🟡",
                    "🟢", "🔵", "🟣", "🟤", "⚫", "⚪", "⭐", "🌙", "☀️", "🌈", "⚡", "🔥", "💧",
                    "🌸", "🍀", "🍎", "🍋", "🍇", "🥝",
                ];
                let poll = crate::polls::Poll {
                    question: value(&question),
                    description: value(&description),
                    options: fields
                        .borrow()
                        .iter()
                        .enumerate()
                        .map(|(i, row)| crate::polls::OptionValue {
                            emoji: emoji[i].into(),
                            label: row.text().into(),
                        })
                        .collect(),
                    multiple: multiple.is_active(),
                    closed: false,
                };
                let fallback = fallback.is_active();
                let dialog = dialog.downgrade();
                ui.choose_sending(move |ui, _| {
                    if let Some(dialog) = dialog.upgrade() {
                        if ui.send_poll(poll, fallback) {
                            dialog.close();
                        }
                    }
                });
            }
        });
    }
    pub fn article(self: &Rc<Self>) {
        let body = bx(true, 18);
        margins(&body, 24);
        let editor = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .vexpand(true)
            .build();
        editor.buffer().set_text("# A little room to write\n\nUse Markdown for headings, lists, tables and quotes.\n\n| Item | Count |\n| --- | --- |\n| Ideas | 3 |");
        let scroll = scroll(&editor);
        scroll.set_min_content_height(280);
        body.append(&scroll);
        let (d, h) = self.dialog("Write an Article", &body, 640, 500);
        let b = gtk::Button::with_label("Add Preview Article");
        b.add_css_class("suggested-action");
        h.pack_end(&b);
        let weak = Rc::downgrade(self);
        b.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                let buffer = editor.buffer();
                let value = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
                if ui.send_content(value.as_str(), "article").is_some() {
                    d.close();
                }
            }
        });
    }
    pub fn choose_files(self: &Rc<Self>, media: bool) {
        self.choose_files_in(media, None);
    }
    pub(crate) fn choose_files_in(self: &Rc<Self>, media: bool, folder: Option<&gio::File>) {
        let owner = self.state.borrow().account.clone();
        let chat = self.state.borrow().active.clone();
        let chooser = gtk::FileDialog::builder()
            .title(if media {
                "Attach Photos or Videos"
            } else {
                "Attach Files"
            })
            .modal(true)
            .build();
        chooser.set_initial_folder(folder);
        if media {
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Photos and videos"));
            filter.add_mime_type("image/*");
            filter.add_mime_type("video/*");
            let filters = gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            chooser.set_filters(Some(&filters))
        }
        let weak = Rc::downgrade(self);
        let window = self.window.clone();
        glib::MainContext::default().spawn_local(async move{match chooser.open_multiple_future(Some(&window)).await{Ok(files)=>{let Some(ui)=weak.upgrade()else{return};if ui.state.borrow().account!=owner||ui.state.borrow().active!=chat{ui.notice("Conversation changed. Select the files again in their destination chat.");return}ui.stage_attachment_files(files.iter::<gio::File>().flatten().collect());ui.show_chat();},Err(e)=>{if !e.matches(gtk::DialogError::Dismissed){if let Some(ui)=weak.upgrade(){ui.notice("File selection is unavailable")}}}}});
    }
    pub fn payment(self: &Rc<Self>, request: bool) {
        let page = adw::PreferencesPage::new();
        let g = adw::PreferencesGroup::builder()
            .title(if request {
                "Request Monero"
            } else {
                "Send Monero"
            })
            .description("Preview only · no real wallet or funds")
            .build();
        let amount = adw::EntryRow::builder()
            .title("Amount")
            .input_purpose(gtk::InputPurpose::Number)
            .build();
        g.add(&amount);
        let currency = adw::ComboRow::builder()
            .title("Currency")
            .model(&gtk::StringList::new(&["XMR", "USD", "EUR", "PLN"]))
            .build();
        g.add(&currency);
        g.add(&adw::EntryRow::builder().title("Note").build());
        if !request {
            g.add(&adw::EntryRow::builder().title("Receiving address").build())
        }
        page.add(&g);
        let (d, h) = self.dialog(
            if request {
                "Request Payment"
            } else {
                "Send Payment"
            },
            &page,
            520,
            440,
        );
        let review = gtk::Button::with_label(if request {
            "Create Preview Request"
        } else {
            "Review Preview Payment"
        });
        review.add_css_class("suggested-action");
        h.pack_end(&review);
        bind_amount(&amount, &review);
        let weak = Rc::downgrade(self);
        review.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                if request {
                    ui.send_content(
                        &format!(
                            "{} {}",
                            amount.text(),
                            ["XMR", "USD", "EUR", "PLN"][currency.selected() as usize]
                        ),
                        "payment",
                    );
                } else {
                    ui.notice("Offline payment review — no funds sent")
                }
                d.close();
            }
        });
    }
    pub fn wallet(self: &Rc<Self>) {
        if !self.state.borrow().account.is_empty() {
            self.notice("Live wallet integration is not available yet");
            return;
        }
        let body = bx(true, 18);
        margins(&body, 24);
        let top = bx(false, 8);
        let title = text("Your wallets", "title-2");
        title.set_hexpand(true);
        top.append(&title);
        let add = icon_button("list-add-symbolic", "Add another wallet");
        self.weak_button(&add, |s| s.add_wallet());
        top.append(&add);
        body.append(&top);
        let line = bx(false, 4);
        let previous = icon_button("go-previous-symbolic", "Previous wallet");
        line.append(&previous);
        let stack = gtk::Stack::builder()
            .transition_duration(320)
            .hexpand(true)
            .build();
        let names = self.state.borrow().wallets.clone();
        self.cards.borrow_mut().clear();
        for (i, name) in names.iter().enumerate() {
            let weak = Rc::downgrade(self);
            let n = name.clone();
            let card = WalletCard::new(
                name,
                if i == 0 { "1.2048" } else { "0.4659" },
                false,
                move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.wallet_qr(&n)
                    }
                },
            );
            stack.add_named(&card.root, Some(&i.to_string()));
            self.cards.borrow_mut().push(card);
        }
        stack.set_visible_child_name(&self.state.borrow().wallet_index.to_string());
        line.append(&stack);
        let next = icon_button("go-next-symbolic", "Next wallet");
        line.append(&next);
        for (button, dir) in [(&previous, -1i32), (&next, 1)] {
            let weak = Rc::downgrade(self);
            let stack = stack.clone();
            button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    let mut s = ui.state.borrow_mut();
                    let n = s.wallets.len() as i32;
                    s.wallet_index = (s.wallet_index as i32 + dir).rem_euclid(n) as usize;
                    stack.set_transition_type(if dir > 0 {
                        gtk::StackTransitionType::SlideLeft
                    } else {
                        gtk::StackTransitionType::SlideRight
                    });
                    stack.set_visible_child_name(&s.wallet_index.to_string());
                }
            });
        }
        body.append(&line);
        let actions = bx(false, 12);
        actions.set_homogeneous(true);
        for (title, action) in [
            ("Send", "send"),
            ("Request", "request"),
            ("Wallets", "wallets"),
        ] {
            let b = gtk::Button::with_label(title);
            self.weak_button(&b, move |s| {
                if action == "wallets" {
                    s.manage_wallets()
                } else {
                    s.payment(action == "request")
                }
            });
            actions.append(&b)
        }
        body.append(&actions);
        let g = adw::PreferencesGroup::builder().title("Activity").build();
        for (t, sub, value) in [
            ("Received", "Mira · Today, 09:42", "+0.0248 XMR"),
            ("Sent", "Everyday → Savings · Yesterday", "−0.1000 XMR"),
        ] {
            let row = adw::ActionRow::builder().title(t).subtitle(sub).build();
            row.add_suffix(&label(value, "heading"));
            g.add(&row)
        }
        body.append(&g);
        body.append(&wrap(
            "Offline wallet preview. No keys, scanning or transactions.",
            "caption dim-label",
        ));
        self.utility.set_show_sidebar(false);
        self.show_page(
            "Wallet",
            &scroll(
                &adw::Clamp::builder()
                    .child(&body)
                    .maximum_size(640)
                    .tightening_threshold(540)
                    .build(),
            ),
        );
    }
    pub fn wallet_qr(self: &Rc<Self>, name: &str) {
        let data = format!("Monogram Desktop wallet preview: {name} (no receiving address)");
        let qr = qrcode::QrCode::new(data.as_bytes()).unwrap();
        let n = qr.width();
        let codes = qr.to_colors();
        let area = gtk::DrawingArea::builder()
            .content_width(280)
            .content_height(280)
            .halign(gtk::Align::Center)
            .build();
        area.set_draw_func(move |_, c, w, h| {
            let cell = (w.min(h) as f64 / (n + 8) as f64).floor();
            let side = cell * (n + 8) as f64;
            c.set_source_rgb(1., 1., 1.);
            c.rectangle((w as f64 - side) / 2., (h as f64 - side) / 2., side, side);
            let _ = c.fill();
            c.set_source_rgb(0., 0., 0.);
            c.set_antialias(gtk::cairo::Antialias::None);
            for y in 0..n {
                for x in 0..n {
                    if codes[y * n + x] == qrcode::Color::Dark {
                        c.rectangle(
                            (w as f64 - side) / 2. + (x + 4) as f64 * cell,
                            (h as f64 - side) / 2. + (y + 4) as f64 * cell,
                            cell,
                            cell,
                        )
                    }
                }
            }
            let _ = c.fill();
        });
        let body = bx(true, 18);
        margins(&body, 24);
        body.append(&area);
        body.append(&label(name, "title-2"));
        body.append(&wrap("Offline preview · no receiving address", "dim-label"));
        self.dialog("Receive Monero", &body, 360, 420);
    }
    pub fn add_wallet(self: &Rc<Self>) {
        let page = adw::PreferencesPage::new();
        let g = adw::PreferencesGroup::builder()
            .title("Another Wallet")
            .build();
        let name = adw::EntryRow::builder().title("Wallet name").build();
        g.add(&name);
        page.add(&g);
        let (d, h) = self.dialog("Add or Create Another Wallet", &page, 520, 320);
        let add = gtk::Button::with_label("Create Preview Wallet");
        add.add_css_class("suggested-action");
        h.pack_end(&add);
        let weak = Rc::downgrade(self);
        add.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                let mut s = ui.state.borrow_mut();
                let title = name.text().trim().to_string();
                if title.is_empty() {
                    return;
                }
                s.wallets.push(title);
                s.wallet_index = s.wallets.len() - 1;
                drop(s);
                d.close();
                ui.wallet();
            }
        });
    }
    pub fn manage_wallets(self: &Rc<Self>) {
        let page = adw::PreferencesPage::new();
        let g = adw::PreferencesGroup::builder()
            .title("Wallets")
            .description("Fictional wallets — no real keys or funds")
            .build();
        for name in self.state.borrow().wallets.clone() {
            let row = adw::ActionRow::builder()
                .title(&name)
                .use_markup(false)
                .build();
            let remove = icon_button("user-trash-symbolic", "Remove wallet");
            let row_weak = row.downgrade();
            self.weak_button(&remove, move |s| {
                let mut state = s.state.borrow_mut();
                if state.wallets.len() == 1 {
                    drop(state);
                    s.notice("Keep one wallet in this preview");
                    return;
                }
                state.wallets.retain(|n| n != &name);
                state.wallet_index = 0;
                drop(state);
                if let Some(row) = row_weak.upgrade() {
                    row.set_visible(false)
                }
                s.wallet();
            });
            row.add_suffix(&remove);
            g.add(&row)
        }
        page.add(&g);
        self.dialog("Manage Wallets", &page, 520, 440);
    }
    pub fn call_preview(self: &Rc<Self>) {
        let body = bx(true, 18);
        margins(&body, 24);
        let chat = self.state.borrow().current().clone();
        body.append(&avatar(&chat, 88));
        body.append(&label(&chat.name, "title-1"));
        body.append(&wrap("Call preview · no call will be placed", "dim-label"));
        let controls = bx(false, 16);
        controls.set_halign(gtk::Align::Center);
        for (icon, title) in [
            ("microphone-sensitivity-high-symbolic", "Microphone"),
            ("camera-web-symbolic", "Camera"),
            ("audio-volume-high-symbolic", "Speaker"),
        ] {
            let b = gtk::ToggleButton::builder()
                .icon_name(icon)
                .tooltip_text(title)
                .active(true)
                .build();
            b.add_css_class("circular");
            controls.append(&b)
        }
        body.append(&controls);
        self.dialog(
            if chat.group { "Group Call" } else { "Call" },
            &body,
            520,
            420,
        );
    }
}
use std::collections::HashSet;
pub fn valid_amount(value: &str) -> bool {
    if !value.is_ascii() || value.len() > 128 {
        return false;
    }
    let mut point = false;
    let mut digits = 0;
    for c in value.chars() {
        if c == '.' || c == ',' {
            if point {
                return false;
            }
            point = true;
        } else if c.is_ascii_digit() {
            if point {
                digits += 1;
                if digits > 12 {
                    return false;
                }
            }
        } else {
            return false;
        }
    }
    true
}
pub fn positive_amount(value: &str) -> bool {
    valid_amount(value) && value.chars().any(|c| matches!(c, '1'..='9'))
}
pub fn bind_amount(entry: &impl IsA<gtk::Editable>, review: &gtk::Button) {
    let previous = Rc::new(RefCell::new(String::new()));
    let changing = Rc::new(Cell::new(false));
    let review = review.clone();
    review.set_sensitive(false);
    entry.connect_changed(move |e| {
        if changing.get() {
            return;
        }
        let value = e.text();
        if !valid_amount(value.as_str()) {
            changing.set(true);
            e.set_text(&previous.borrow());
            changing.set(false);
        } else {
            previous.replace(value.to_string());
            review.set_sensitive(positive_amount(value.as_str()));
        }
    });
}
/// The confirmation for deleting `owner` on its server. "Delete" stays disabled until the entry
/// holds the full address, so the account cannot be deleted by accident.
pub(crate) fn account_deletion_dialog(owner: &str) -> (adw::AlertDialog, gtk::Entry) {
    let d = adw::AlertDialog::builder()
        .heading("Delete Account?")
        .body(format!(
            "This permanently deletes {owner} on its server, with its contacts and server-stored messages. It cannot be undone, and the address may not be reusable. Everything for it on this device is removed too.\n\nTo confirm, type the full address below."
        ))
        .build();
    let entry = gtk::Entry::builder()
        .placeholder_text(owner)
        .activates_default(false)
        .build();
    entry.update_property(&[gtk::accessible::Property::Label("Type the full address to confirm")]);
    d.set_extra_child(Some(&entry));
    d.add_responses(&[("cancel", "Cancel"), ("delete", "Delete Account")]);
    d.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    d.set_default_response(Some("cancel"));
    d.set_close_response("cancel");
    d.set_response_enabled("delete", false);
    let owner = owner.to_string();
    let weak = d.downgrade();
    entry.connect_changed(move |entry| {
        if let Some(d) = weak.upgrade() {
            d.set_response_enabled(
                "delete",
                crate::account_deletion::confirmation_matches(&owner, &entry.text()),
            );
        }
    });
    (d, entry)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn action_row(widget: &gtk::Widget, title: &str) -> Option<adw::ActionRow> {
        if let Some(row) = widget.downcast_ref::<adw::ActionRow>().filter(|row| row.title() == title) {
            return Some(row.clone());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            if let Some(row) = action_row(&current, title) { return Some(row); }
        }
        None
    }
    #[test]
    fn exact_amount_edits() {
        for v in ["", ".", "0,", "1", "0.000000000001"] {
            assert!(valid_amount(v))
        }
        for v in ["hello", "1e3", "-1", "1.2.3", "١٢", "0.0000000000001"] {
            assert!(!valid_amount(v))
        }
        assert!(!positive_amount("0.0"));
        assert!(positive_amount("0.1"));
    }
    #[gtk::test]
    #[ignore = "requires a native display"]
    fn the_delete_button_stays_disabled_until_the_full_address_is_typed() {
        gtk::init().expect("display");
        let (d, entry) = account_deletion_dialog("bob@example.com");
        assert!(!d.is_response_enabled("delete"), "disabled before anything is typed");
        assert!(d.is_response_enabled("cancel"));
        assert_eq!(d.default_response().as_deref(), Some("cancel"), "Enter must not delete");
        assert_eq!(d.close_response(), "cancel", "Escape must not delete");
        for partial in ["bob", "bob@", "example.com", "bob@example", "alice@example.com"] {
            entry.set_text(partial);
            assert!(!d.is_response_enabled("delete"), "{partial} must not enable Delete");
        }
        entry.set_text("bob@example.com");
        assert!(d.is_response_enabled("delete"));
        entry.set_text("bob@example.com ");
        assert!(d.is_response_enabled("delete"), "trailing whitespace is forgiven");
        entry.set_text("bob@example.co");
        assert!(!d.is_response_enabled("delete"), "editing it again disables Delete");
        entry.set_text("");
        assert!(!d.is_response_enabled("delete"));
    }
    #[gtk::test]
    #[ignore = "requires a native display"]
    fn the_dialog_names_the_account_and_says_it_is_permanent() {
        gtk::init().expect("display");
        let (d, entry) = account_deletion_dialog("bob@example.com");
        assert!(d.body().contains("bob@example.com"));
        assert!(d.body().contains("permanently"));
        assert_eq!(entry.placeholder_text().as_deref(), Some("bob@example.com"));
    }

    #[gtk::test]
    #[ignore = "requires an isolated native display and keyring"]
    fn gif_preferences_initializes_its_library_before_the_media_pane_is_opened() {
        let app = adw::Application::builder().application_id("com.negzero.GifPreferencesFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.store.save_account(&crate::model::Account {
            jid: "gif-settings@fixture.invalid".into(), host: "fixture.invalid".into(), port: 5222, direct_tls: false,
        }).unwrap();
        ui.activate_state(crate::model::State::live("gif-settings@fixture.invalid", vec![]));
        assert!(!ui.media_initialized.get());
        ui.window.present();
        ui.preferences();
        let preferences = ui.window.visible_dialog().expect("preferences dialog");
        let row = action_row(preferences.upcast_ref(), "GIF search").expect("GIF search row");
        adw::prelude::ActionRowExt::activate(&row);
        assert!(ui.media_initialized.get(), "the settings entry point must not depend on opening the media pane");
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_secs(3) && ui.gif_page.borrow().is_none() {
            while glib::MainContext::default().pending() { glib::MainContext::default().iteration(false); }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(ui.gif_page.borrow().is_some(), "GIF library did not become configurable");
        adw::prelude::ActionRowExt::activate(&row);
        assert!(ui.window.visible_dialog().is_some(), "the warmed settings action remains available");
        ui.window.close();
    }
}
