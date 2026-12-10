// SPDX-License-Identifier: GPL-3.0-or-later
//! Send as (Compressed / Original), Remove metadata and Hide as spoiler for the attachments of the
//! message being written; editable attachment names; and the processing a send waits for.
//!
//! Processing runs in the confined helper through `media_author_run::prepare_for_send`, one file
//! at a time, off the main loop. A failure stops the whole send and is shown on the file's card;
//! nothing ever falls back to the untouched original unless the user picks it for that file.

use crate::{
    media_author_run::{prepare_for_send, SendMode},
    send_prep::MediaKind,
    ui::Ui,
    widgets::*,
};
use adw::prelude::*;
use gtk::{gio, glib};
use std::{
    cell::{Cell, RefCell},
    io::Read,
    path::PathBuf,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc,
    },
};

const MODE_PREF: &str = "media_send_mode";
const KIND_KEY: &str = "monogram-media-kind";
const NAME_KEY: &str = "monogram-upload-name";
const ORIGINAL_KEY: &str = "monogram-send-original";
pub(crate) const SEND_ORIGINAL_LABEL: &str = "Send original with metadata";

/// The Send as control and the state of a send that is being prepared.
pub(crate) struct SendModes {
    pub(crate) button: gtk::MenuButton,
    mode_label: gtk::Label,
    pub(crate) compressed: gtk::CheckButton,
    pub(crate) original: gtk::CheckButton,
    pub(crate) strip: gtk::Switch,
    pub(crate) spoiler: gtk::CheckButton,
    only_media: gtk::Label,
    /// Remove metadata as the user left it for Original; Compressed always removes it.
    strip_choice: Cell<bool>,
    busy: Cell<bool>,
    generation: Cell<u64>,
    cancel: RefCell<Arc<AtomicBool>>,
}

impl SendModes {
    pub(crate) fn new() -> Self {
        let compressed = gtk::CheckButton::with_label("Compressed");
        let original = gtk::CheckButton::with_label("Original");
        original.set_group(Some(&compressed));
        compressed.set_active(true);
        let only_media = wrap("Metadata can only be removed from pictures, videos and audio", "caption dimmed");
        only_media.set_max_width_chars(32);
        Self {
            button: gtk::MenuButton::new(),
            mode_label: label("Compressed", "heading"),
            compressed,
            original,
            strip: gtk::Switch::new(),
            spoiler: gtk::CheckButton::with_label("Hide as spoiler"),
            only_media,
            strip_choice: Cell::new(true),
            busy: Cell::new(false),
            generation: Cell::new(0),
            cancel: RefCell::new(Arc::new(AtomicBool::new(false))),
        }
    }

    pub(crate) fn busy(&self) -> bool {
        self.busy.get()
    }

    /// What a send has to do to the media files, if anything.
    pub(crate) fn processing(&self) -> Option<SendMode> {
        if self.compressed.is_active() {
            Some(SendMode::Compress)
        } else if self.strip_choice.get() {
            Some(SendMode::Strip)
        } else {
            None
        }
    }

    fn mode_name(&self) -> &'static str {
        if self.compressed.is_active() { "compressed" } else { "original" }
    }

    /// Show the chosen mode on the button and Remove metadata as it applies to it.
    fn apply(&self) {
        let compressed = self.compressed.is_active();
        let shown = if compressed { "Compressed" } else { "Original" };
        self.mode_label.set_label(shown);
        self.button.update_property(&[gtk::accessible::Property::Label(&format!("Send as {shown}"))]);
        self.strip.set_sensitive(!compressed);
        self.strip.set_active(compressed || self.strip_choice.get());
    }
}

/// The kind of media `file` is, from its first bytes, or `None` for anything else and for voice
/// messages (which are never processed). Cached on the file.
pub(crate) fn media_kind(file: &gio::File) -> Option<MediaKind> {
    // SAFETY: these keys are only ever set with the types read here.
    if unsafe { file.data::<bool>("monogram-voice-message").is_some_and(|value| *value.as_ref()) } {
        return None;
    }
    if let Some(cached) = unsafe { file.data::<Option<MediaKind>>(KIND_KEY) } {
        return unsafe { *cached.as_ref() };
    }
    let kind = file.path().and_then(|path| head(&path)).and_then(|head| crate::send_prep::classify(&head)).map(|(kind, _)| kind);
    unsafe { file.set_data(KIND_KEY, kind) };
    kind
}

fn head(path: &std::path::Path) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut head = Vec::new();
    file.take(crate::send_prep::HEAD_BYTES as u64).read_to_end(&mut head).ok()?;
    Some(head)
}

fn send_original(file: &gio::File) -> bool {
    unsafe { file.data::<bool>(ORIGINAL_KEY).is_some_and(|value| *value.as_ref()) }
}

/// The first descendant of `root` (or `root` itself) whose widget name is `name`.
pub(crate) fn named(root: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if root.widget_name() == name {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        if let Some(found) = named(&current, name) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

/// The click-to-edit name of an attachment card. A committed name is cleaned, keeps the original
/// extension, and is what the file is sent as.
pub(crate) fn editable_name(card: &gtk::Overlay, file: &gio::File, name: &str) -> gtk::EditableLabel {
    let editable = gtk::EditableLabel::new(name);
    editable.add_css_class("attachment-preview-name");
    editable.set_widget_name("attachment-name");
    editable.set_max_width_chars(20);
    editable.set_tooltip_text(Some("Rename"));
    editable.update_property(&[gtk::accessible::Property::Label(&format!("Rename {name}"))]);
    let (original, card_weak, staged) = (name.to_string(), card.downgrade(), file.clone());
    editable.connect_editing_notify(move |editable| {
        if editable.is_editing() {
            return;
        }
        let name = crate::attachment_names::edited(&original, &editable.text());
        if editable.text() != name {
            editable.set_text(&name);
        }
        editable.update_property(&[gtk::accessible::Property::Label(&format!("Rename {name}"))]);
        if let Some(card) = card_weak.upgrade() {
            card.update_property(&[gtk::accessible::Property::Label(&name)]);
        }
        // SAFETY: read back as a `String` by `send_queue::upload_name`.
        unsafe { staged.set_data(NAME_KEY, name) };
    });
    editable
}

/// The overlays a card needs while its message is prepared, or after preparing it failed.
pub(crate) fn decorate_card(ui: &Rc<Ui>, card: &gtk::Overlay, file: &gio::File) {
    let note = label("Original, with metadata", "attachment-preview-note");
    note.set_widget_name("attachment-original-note");
    note.set_halign(gtk::Align::Center);
    note.set_valign(gtk::Align::Center);
    note.set_visible(send_original(file));
    card.add_overlay(&note);

    let error = bx(true, 4);
    error.add_css_class("attachment-preview-error");
    error.set_widget_name("attachment-error");
    error.set_valign(gtk::Align::End);
    error.set_visible(false);
    let reason = wrap("", "caption");
    reason.set_widget_name("attachment-error-text");
    reason.set_max_width_chars(22);
    error.append(&reason);
    let original = gtk::Button::with_label(SEND_ORIGINAL_LABEL);
    original.set_widget_name("attachment-send-original");
    original.set_tooltip_text(Some("Send this file unchanged, keeping its metadata"));
    original.add_css_class("small");
    if let Some(child) = original.child().and_downcast::<gtk::Label>() {
        child.set_wrap(true);
        child.set_justify(gtk::Justification::Center);
    }
    let (staged, error_weak, note_weak) = (file.clone(), error.downgrade(), note.downgrade());
    original.connect_clicked(move |_| {
        // SAFETY: read back as a `bool` by `send_original`.
        unsafe { staged.set_data(ORIGINAL_KEY, true) };
        if let Some(error) = error_weak.upgrade() {
            error.set_visible(false);
        }
        if let Some(note) = note_weak.upgrade() {
            note.set_visible(true);
        }
    });
    error.append(&original);
    card.add_overlay(&error);

    // Added last so it covers the card: while a send is prepared only Cancel can be used.
    let busy = bx(true, 6);
    busy.add_css_class("attachment-preview-processing");
    busy.set_widget_name("attachment-processing");
    busy.set_valign(gtk::Align::Fill);
    busy.set_halign(gtk::Align::Fill);
    busy.set_visible(false);
    let status = wrap("", "caption");
    status.set_widget_name("attachment-status");
    status.set_justify(gtk::Justification::Center);
    status.set_xalign(0.5);
    status.set_vexpand(true);
    status.set_valign(gtk::Align::End);
    busy.append(&status);
    let bar = gtk::ProgressBar::new();
    bar.set_widget_name("attachment-progress");
    bar.update_property(&[gtk::accessible::Property::Label("Preparing attachment")]);
    busy.append(&bar);
    let cancel = gtk::Button::with_label("Cancel");
    cancel.set_widget_name("attachment-cancel");
    cancel.set_tooltip_text(Some("Stop preparing and keep the message unsent"));
    cancel.set_halign(gtk::Align::Center);
    cancel.set_vexpand(true);
    cancel.set_valign(gtk::Align::Start);
    let weak = Rc::downgrade(ui);
    cancel.connect_clicked(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.cancel_send_processing();
        }
    });
    busy.append(&cancel);
    card.add_overlay(&busy);
}

fn discard(paths: impl IntoIterator<Item = PathBuf>) {
    for path in paths {
        crate::picture_editor_ui::discard_edited(Some(path));
    }
}

impl Ui {
    /// Build the Send as button and its popover, and put it at the start of `strip`.
    pub(crate) fn install_send_as(self: &Rc<Self>, strip: &gtk::Box) {
        let modes = &self.send_modes;
        let content = bx(true, 6);
        content.append(&modes.compressed);
        content.append(&modes.original);
        content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let row = bx(false, 12);
        let strip_label = text("Remove metadata", "");
        strip_label.set_hexpand(true);
        row.append(&strip_label);
        modes.strip.set_valign(gtk::Align::Center);
        modes.strip.update_property(&[gtk::accessible::Property::Label("Remove metadata")]);
        modes.strip.set_tooltip_text(Some("Remove location, camera and other details from the original files"));
        row.append(&modes.strip);
        content.append(&row);
        content.append(&modes.only_media);
        content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        content.append(&modes.spoiler);
        let popover = gtk::Popover::new();
        popover.set_child(Some(&content));
        let face = bx(false, 6);
        face.append(&label("Send as", "dimmed"));
        face.append(&modes.mode_label);
        modes.button.set_child(Some(&face));
        modes.button.set_always_show_arrow(true);
        modes.button.set_popover(Some(&popover));
        modes.button.set_tooltip_text(Some("Send As"));
        modes.button.set_valign(gtk::Align::Center);
        modes.button.set_visible(false);
        modes.button.add_css_class("attachment-send-as");
        let weak = Rc::downgrade(self);
        modes.compressed.connect_toggled(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.send_modes.apply();
            }
        });
        let weak = Rc::downgrade(self);
        modes.strip.connect_active_notify(move |switch| {
            if let Some(ui) = weak.upgrade() {
                if !ui.send_modes.compressed.is_active() {
                    ui.send_modes.strip_choice.set(switch.is_active());
                }
            }
        });
        let action = self.composer_spoiler.clone();
        modes.spoiler.connect_toggled(move |check| {
            let now = action.state().and_then(|v| v.get::<bool>()).unwrap_or(false);
            if now != check.is_active() {
                action.change_state(&check.is_active().to_variant());
            }
        });
        let check = modes.spoiler.downgrade();
        self.composer_spoiler.connect_state_notify(move |action| {
            let on = action.state().and_then(|v| v.get::<bool>()).unwrap_or(false);
            if let Some(check) = check.upgrade().filter(|check| check.is_active() != on) {
                check.set_active(on);
            }
        });
        strip.append(&modes.button);
        self.reset_send_modes();
    }

    /// Show Send as only when the message has media, and the note about other files.
    pub(crate) fn refresh_send_as(&self) {
        let attachments = self.attachments.borrow();
        let media = attachments.iter().filter(|file| media_kind(file).is_some()).count();
        self.send_modes.button.set_visible(media > 0);
        self.send_modes.only_media.set_visible(media < attachments.len());
    }

    /// A new message: stop any preparation, take the mode from the preference and turn Remove
    /// metadata back on.
    pub(crate) fn reset_send_modes(&self) {
        let modes = &self.send_modes;
        if modes.busy.get() {
            self.stop_processing();
        }
        modes.strip_choice.set(true);
        let original = self.store.pref(MODE_PREF, "compressed") == "original";
        if original {
            modes.original.set_active(true);
        } else {
            modes.compressed.set_active(true);
        }
        modes.apply();
        let spoiler = self.composer_spoiler.state().and_then(|v| v.get::<bool>()).unwrap_or(false);
        modes.spoiler.set_active(spoiler);
        self.refresh_send_as();
    }

    /// Cancel from a card: nothing is sent, the attachments stay, prepared files are deleted.
    pub(crate) fn cancel_send_processing(self: &Rc<Self>) {
        if self.send_modes.busy.get() {
            self.stop_processing();
        }
    }

    /// Forget the preparation in flight (its worker deletes what it made) and unfreeze.
    fn stop_processing(&self) {
        let modes = &self.send_modes;
        modes.cancel.borrow().store(true, Ordering::Relaxed);
        modes.generation.set(modes.generation.get() + 1);
        self.unfreeze_composer();
    }

    fn cards(&self) -> Vec<gtk::Widget> {
        let mut found = Vec::new();
        let mut child = self.chips.first_child();
        while let Some(card) = child {
            child = card.next_sibling();
            found.push(card);
        }
        found
    }

    fn freeze_composer(&self) {
        self.send_modes.busy.set(true);
        self.composer.set_sensitive(false);
        self.send_button.set_sensitive(false);
        self.send_modes.button.set_sensitive(false);
        for card in self.cards() {
            let Some(overlay) = card.downcast_ref::<gtk::Overlay>() else { continue };
            let mut child = overlay.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                let processing = current.widget_name() == "attachment-processing";
                if !processing && overlay.child().as_ref() != Some(&current) {
                    current.set_sensitive(false);
                }
                if processing {
                    current.set_visible(true);
                }
                if current.widget_name() == "attachment-error" {
                    current.set_visible(false);
                }
            }
        }
    }

    fn unfreeze_composer(&self) {
        self.send_modes.busy.set(false);
        self.composer.set_sensitive(true);
        self.send_modes.button.set_sensitive(true);
        for card in self.cards() {
            let Some(overlay) = card.downcast_ref::<gtk::Overlay>() else { continue };
            let mut child = overlay.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                current.set_sensitive(true);
                if current.widget_name() == "attachment-processing" {
                    current.set_visible(false);
                }
            }
        }
        self.refresh_attachment_order();
        self.update_send_button();
    }

    fn card_status(&self, index: usize, status: &str, fraction: Option<f64>) {
        let Some(card) = self.cards().into_iter().nth(index) else { return };
        if let Some(label) = named(&card, "attachment-status").and_downcast::<gtk::Label>() {
            label.set_label(status);
        }
        if let Some(bar) = named(&card, "attachment-progress").and_downcast::<gtk::ProgressBar>() {
            bar.set_visible(fraction.is_some());
            match fraction {
                Some(fraction) if fraction > 0.0 => bar.set_fraction(fraction),
                Some(_) => bar.pulse(),
                None => {}
            }
            bar.update_property(&[gtk::accessible::Property::Label(status)]);
        }
    }

    fn show_progress(&self, index: usize, mode: SendMode, permille: u32) {
        let fraction = f64::from(permille.min(1000)) / 1000.0;
        match mode {
            SendMode::Compress => self.card_status(index, &format!("Compressing… {} %", permille.min(1000) / 10), Some(fraction)),
            SendMode::Strip => self.card_status(index, "Removing metadata…", Some(fraction)),
        }
    }

    fn card_error(&self, index: usize, reason: &str) {
        let Some(card) = self.cards().into_iter().nth(index) else { return };
        if let Some(label) = named(&card, "attachment-error-text").and_downcast::<gtk::Label>() {
            label.set_label(reason);
        }
        if let Some(error) = named(&card, "attachment-error") {
            error.set_visible(true);
            error.update_property(&[gtk::accessible::Property::Label(reason)]);
        }
        if let Some(button) = named(&card, "attachment-send-original") {
            button.grab_focus();
        }
    }

    fn remember_send_mode(&self) {
        let _ = self.store.set_pref(MODE_PREF, self.send_modes.mode_name());
    }

    /// Send the staged `files` with `caption`, compressing them or removing their metadata first
    /// as Send as says. Without media, or with Original and metadata kept, they go as they are.
    pub(crate) fn send_attachments(self: &Rc<Self>, files: Vec<gio::File>, caption: &str) {
        if self.send_modes.busy.get() {
            return;
        }
        let has_media = files.iter().any(|file| media_kind(file).is_some());
        let mode = self.send_modes.processing();
        let jobs: Vec<usize> = match mode {
            Some(_) => files
                .iter()
                .enumerate()
                .filter(|(_, file)| media_kind(file).is_some() && !send_original(file))
                .map(|(index, _)| index)
                .collect(),
            None => Vec::new(),
        };
        let Some(mode) = mode.filter(|_| !jobs.is_empty()) else {
            if self.queue_local_files(files, caption, false, true) {
                if has_media {
                    self.remember_send_mode();
                }
                self.reset_send_modes();
            }
            return;
        };
        let generation = self.send_modes.generation.get() + 1;
        self.send_modes.generation.set(generation);
        let cancel = Arc::new(AtomicBool::new(false));
        self.send_modes.cancel.replace(cancel.clone());
        self.freeze_composer();
        for index in 0..files.len() {
            if jobs.contains(&index) {
                self.card_status(index, "Waiting…", None);
            } else {
                self.card_status(index, "Sent as is", None);
            }
        }
        let (account, peer) = {
            let state = self.state.borrow();
            (state.account.clone(), state.current().jid.clone())
        };
        let caption = caption.to_string();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let current = move |weak: &std::rc::Weak<Ui>| weak.upgrade().filter(|ui| ui.send_modes.generation.get() == generation);
            let dir = crate::picture_editor_ui::temporary_copies_dir();
            let mut prepared: Vec<(usize, PathBuf, &'static str)> = Vec::new();
            for &index in &jobs {
                let Some(ui) = current(&weak) else {
                    discard(prepared.into_iter().map(|(_, path, _)| path));
                    return;
                };
                let source = files[index].path();
                let (Some(source), Some(dir)) = (source, dir.clone()) else {
                    discard(prepared.into_iter().map(|(_, path, _)| path));
                    ui.unfreeze_composer();
                    ui.card_error(index, "This file could not be prepared for sending");
                    return;
                };
                ui.show_progress(index, mode, 0);
                drop(ui);
                let progress = Arc::new(AtomicU32::new(0));
                let ticker = {
                    let (weak, progress) = (weak.clone(), progress.clone());
                    glib::timeout_add_local(std::time::Duration::from_millis(150), move || {
                        if let Some(ui) = current(&weak) {
                            ui.show_progress(index, mode, progress.load(Ordering::Relaxed));
                        }
                        glib::ControlFlow::Continue
                    })
                };
                let worker_cancel = cancel.clone();
                let result = gio::spawn_blocking(move || {
                    prepare_for_send(&source, mode, &dir, &|| worker_cancel.load(Ordering::Relaxed), &|permille| {
                        progress.store(permille, Ordering::Relaxed)
                    })
                    .map(|prepared| (prepared.path, prepared.extension))
                })
                .await
                .unwrap_or(Err("This file could not be prepared for sending"));
                ticker.remove();
                let Some(ui) = current(&weak) else {
                    discard(prepared.into_iter().map(|(_, path, _)| path).chain(result.ok().map(|(path, _)| path)));
                    return;
                };
                match result {
                    Ok((path, extension)) => prepared.push((index, path, extension)),
                    Err(reason) => {
                        discard(prepared.into_iter().map(|(_, path, _)| path));
                        ui.unfreeze_composer();
                        ui.card_error(index, reason);
                        return;
                    }
                }
            }
            let Some(ui) = current(&weak) else {
                discard(prepared.into_iter().map(|(_, path, _)| path));
                return;
            };
            ui.unfreeze_composer();
            let still_here = {
                let state = ui.state.borrow();
                state.account == account && state.current().jid == peer
            };
            if !still_here {
                discard(prepared.into_iter().map(|(_, path, _)| path));
                return;
            }
            let mut outgoing = files.clone();
            for (index, path, extension) in &prepared {
                let name = crate::send_queue::upload_name(&files[*index]);
                let name = match mode {
                    SendMode::Compress => crate::attachment_names::with_extension(&name, extension),
                    SendMode::Strip => name,
                };
                let file = gio::File::for_path(path);
                // SAFETY: read back as a `String` by `send_queue::upload_name`.
                unsafe { file.set_data(NAME_KEY, name) };
                outgoing[*index] = file;
            }
            if ui.queue_local_files(outgoing, &caption, false, true) {
                // Edited copies that were replaced by their processed version are not needed.
                discard(prepared.iter().filter_map(|(index, _, _)| files[*index].path()));
                ui.remember_send_mode();
                ui.reset_send_modes();
            } else {
                discard(prepared.into_iter().map(|(_, path, _)| path));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Account, State};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0aIDATx\x9cc\x00\x01\x00\x00\x05\x00\x01\x0d\x0a\x2d\xb4\x00\x00\x00\x00IEND\xaeB\x60\x82";

    #[test]
    fn a_file_is_media_by_its_header_and_voice_messages_never_are() {
        let dir = std::env::temp_dir().join(format!("send-modes-kind-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("named.txt");
        std::fs::write(&png, PNG).unwrap();
        let text = dir.join("picture.png");
        std::fs::write(&text, b"just words").unwrap();
        assert_eq!(media_kind(&gio::File::for_path(&png)), Some(MediaKind::Image));
        assert_eq!(media_kind(&gio::File::for_path(&text)), None);
        assert_eq!(media_kind(&gio::File::for_path(dir.join("missing.png"))), None);
        let voice = gio::File::for_path(&png);
        unsafe { voice.set_data("monogram-voice-message", true) };
        assert_eq!(media_kind(&voice), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn open_ui(id: &str) -> Rc<Ui> {
        adw::init().unwrap();
        let app = adw::Application::builder().application_id(id).flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.window.set_default_size(1200, 900);
        ui.window.present();
        settle();
        ui
    }
    fn settle() {
        let context = glib::MainContext::default();
        for _ in 0..30 {
            while context.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    fn wait_until(seconds: u64, mut done: impl FnMut() -> bool) -> bool {
        let context = glib::MainContext::default();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
        while std::time::Instant::now() < end {
            while context.iteration(false) {}
            if done() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        done()
    }
    fn live(ui: &Rc<Ui>) {
        let owner = "owner@fixture.invalid";
        ui.store
            .save_account(&Account { jid: owner.into(), host: String::new(), port: 5222, direct_tls: false })
            .unwrap();
        let mut state = State::live(owner, vec![]);
        state.active = state.chat_for("peer@fixture.invalid").id.clone();
        ui.activate_state(state);
        settle();
    }
    fn file(name: &str, bytes: &[u8]) -> gio::File {
        let dir = std::env::temp_dir().join(format!("send-modes-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        gio::File::for_path(path)
    }
    fn card(ui: &Ui, index: usize) -> gtk::Widget {
        ui.cards().into_iter().nth(index).expect("a card")
    }
    fn uploads(ui: &Ui) -> Vec<String> {
        ui.state.borrow().current().messages.iter().filter_map(|m| m.upload.as_ref().map(|u| u.name.clone())).collect()
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn send_as_appears_only_for_media() {
        let ui = open_ui("com.negzero.SendModesVisible");
        assert!(ui.stage_attachment_files(vec![file("notes.txt", b"plain text")]));
        settle();
        assert!(!ui.send_modes.button.is_visible(), "nothing to compress in a text file");
        assert!(ui.stage_attachment_files(vec![file("dot.png", PNG)]));
        settle();
        assert!(ui.send_modes.button.is_visible(), "a real picture can be sent compressed");
        assert!(ui.send_modes.only_media.property::<bool>("visible"), "the text file is explained in the popover");
        ui.window.close();
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn the_mode_comes_from_the_preference_and_remove_metadata_starts_on() {
        let ui = open_ui("com.negzero.SendModesPreference");
        ui.store.set_pref(MODE_PREF, "original").unwrap();
        ui.reset_send_modes();
        assert!(ui.send_modes.original.is_active());
        assert_eq!(ui.send_modes.mode_label.label(), "Original");
        assert!(ui.send_modes.strip.is_active() && ui.send_modes.strip.is_sensitive());
        ui.send_modes.strip.set_active(false);
        assert_eq!(ui.send_modes.processing(), None);
        ui.send_modes.compressed.set_active(true);
        assert!(ui.send_modes.strip.is_active(), "compressing always removes metadata");
        assert!(!ui.send_modes.strip.is_sensitive());
        assert_eq!(ui.send_modes.processing(), Some(SendMode::Compress));
        ui.send_modes.original.set_active(true);
        assert!(!ui.send_modes.strip.is_active(), "the choice for Original is kept within a message");
        ui.reset_send_modes();
        assert!(ui.send_modes.strip.is_active(), "a new message starts with metadata removed");
        assert_eq!(ui.store.pref(MODE_PREF, ""), "original", "Remove metadata is never saved, the mode only on send");
        ui.window.close();
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn the_spoiler_check_follows_the_composer_action() {
        let ui = open_ui("com.negzero.SendModesSpoiler");
        ui.send_modes.spoiler.set_active(true);
        assert_eq!(ui.composer_spoiler.state().and_then(|v| v.get::<bool>()), Some(true));
        ui.composer_spoiler.set_state(&false.to_variant());
        assert!(!ui.send_modes.spoiler.is_active());
        ui.window.close();
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn a_renamed_attachment_is_sent_under_its_new_name_and_the_mode_is_remembered() {
        let ui = open_ui("com.negzero.SendModesRename");
        live(&ui);
        ui.store.set_pref(MODE_PREF, "compressed").unwrap();
        ui.reset_send_modes();
        let staged = file("IMG_0001.png", PNG);
        assert!(ui.stage_attachment_files(vec![staged.clone(), file("notes.txt", b"words")]));
        let name = named(&card(&ui, 0), "attachment-name").and_downcast::<gtk::EditableLabel>().expect("an editable name");
        name.start_editing();
        name.set_text("  Beach day/2 ");
        name.stop_editing(true);
        settle();
        let expected = crate::attachment_names::edited("IMG_0001.png", "  Beach day/2 ");
        assert_eq!(name.text(), expected);
        assert!(expected.ends_with(".png"), "{expected}");
        assert_eq!(crate::send_queue::upload_name(&staged), expected);
        ui.send_modes.original.set_active(true);
        ui.send_modes.strip.set_active(false);
        ui.send();
        settle();
        assert_eq!(uploads(&ui), [expected, "notes.txt".to_string()]);
        assert_eq!(ui.store.pref(MODE_PREF, ""), "original");
        assert!(ui.attachments.borrow().is_empty());
        assert!(ui.send_modes.strip.is_active(), "the next message removes metadata again");
        ui.window.close();
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn a_file_that_cannot_be_processed_stops_the_send_and_offers_the_original() {
        let ui = open_ui("com.negzero.SendModesFailure");
        live(&ui);
        ui.store.set_pref(MODE_PREF, "compressed").unwrap();
        ui.reset_send_modes();
        let broken = file("broken.png", b"\x89PNG\r\n\x1a\nthis is not a picture at all");
        assert!(ui.stage_attachment_files(vec![file("notes.txt", b"words"), broken]));
        ui.send();
        assert!(ui.send_modes.busy() || named(&card(&ui, 1), "attachment-error").unwrap().is_visible());
        assert!(wait_until(120, || named(&card(&ui, 1), "attachment-error").unwrap().is_visible()), "the failure is shown");
        let reason = named(&card(&ui, 1), "attachment-error-text").and_downcast::<gtk::Label>().unwrap().label();
        assert!(!reason.is_empty());
        assert!(!named(&card(&ui, 0), "attachment-error").unwrap().is_visible(), "only on the file that failed");
        assert!(!ui.send_modes.busy() && ui.composer.is_sensitive());
        assert!(uploads(&ui).is_empty(), "nothing in the message was sent");
        assert_eq!(ui.attachments.borrow().len(), 2, "the attachments stay");
        let original = named(&card(&ui, 1), "attachment-send-original").and_downcast::<gtk::Button>().unwrap();
        assert_eq!(original.label().as_deref(), Some(SEND_ORIGINAL_LABEL));
        original.emit_clicked();
        assert!(named(&card(&ui, 1), "attachment-original-note").unwrap().is_visible());
        ui.send();
        settle();
        assert_eq!(uploads(&ui), ["notes.txt", "broken.png"], "sent unchanged only after choosing it");
        ui.window.close();
    }
}
