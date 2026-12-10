// SPDX-License-Identifier: GPL-3.0-or-later
//! The SD (compressed) toggle and the click-to-rename name of each attachment card, and the
//! processing a send waits for: compressing media, or removing its metadata as Preferences say.
//!
//! Processing runs in the confined helper through `media_author_run::prepare_for_send`, one file
//! at a time, off the main loop. A failure stops the whole send and is shown on the file's card;
//! nothing ever falls back to the untouched original unless the user picks it for that file.

use crate::{
    media_author_run::{prepare_for_send_with, SendMode},
    send_prep::{Container, MediaKind},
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
/// Preferences → Privacy: remove metadata from media sent in original quality.
pub(crate) const STRIP_PREF: &str = "strip_media_metadata";
/// Preferences → General → Compression: (preference, default, [(stored value, shown)]).
pub(crate) const VIDEO_QUALITY: (&str, &str, &[(&str, &str)]) =
    ("compress_video_quality", "720", &[("480", "480p"), ("720", "720p"), ("1080", "1080p")]);
pub(crate) const PICTURE_SIZE: (&str, &str, &[(&str, &str)]) =
    ("compress_picture_size", "high", &[("standard", "Standard (1280 px)"), ("high", "High (2560 px)")]);
pub(crate) const AUDIO_QUALITY: (&str, &str, &[(&str, &str)]) = (
    "compress_audio_kbps",
    "128",
    &[("64", "64 kbit/s"), ("96", "96 kbit/s"), ("128", "128 kbit/s"), ("192", "192 kbit/s")],
);
/// Preferences → General → Compression: percent of the source video bitrate dropped (10–90).
pub(crate) const VIDEO_REDUCTION: (&str, &str) = ("compress_video_reduction", "50");
const KIND_KEY: &str = "monogram-media-kind";
const NAME_KEY: &str = "monogram-upload-name";
const ORIGINAL_KEY: &str = "monogram-send-original";
const COMPRESS_KEY: &str = "monogram-compress";
pub(crate) const SEND_ORIGINAL_LABEL: &str = "Send original with metadata";
const SD_ON: &str = "Compressed. Click to send in original quality";
const SD_OFF: &str = "Original quality. Click to compress";

/// The state of a send that is being prepared.
pub(crate) struct SendModes {
    busy: Cell<bool>,
    generation: Cell<u64>,
    cancel: RefCell<Arc<AtomicBool>>,
}

impl SendModes {
    pub(crate) fn new() -> Self {
        Self { busy: Cell::new(false), generation: Cell::new(0), cancel: RefCell::new(Arc::new(AtomicBool::new(false))) }
    }

    pub(crate) fn busy(&self) -> bool {
        self.busy.get()
    }
}

/// What `file` is from its first bytes: its kind and whether it can be sent compressed (a still
/// JPEG, PNG or WebP, a video, or audio). `None` for anything else and for voice messages, which
/// are never processed. Cached on the file.
fn probe(file: &gio::File) -> Option<(MediaKind, bool)> {
    // SAFETY: these keys are only ever set with the types read here.
    if unsafe { file.data::<bool>("monogram-voice-message").is_some_and(|value| *value.as_ref()) } {
        return None;
    }
    if let Some(cached) = unsafe { file.data::<Option<(MediaKind, bool)>>(KIND_KEY) } {
        return unsafe { *cached.as_ref() };
    }
    let found = file.path().and_then(|path| head(&path)).and_then(|head| {
        let (kind, container) = crate::send_prep::classify(&head)?;
        let compressible = match (kind, container) {
            (MediaKind::Image, Container::Jpeg | Container::Png | Container::Webp) => !crate::send_prep::animated(&head),
            (MediaKind::Image, _) => false,
            (MediaKind::Video, Container::Mp4 | Container::Matroska) => true,
            (MediaKind::Video, _) => false,
            (MediaKind::Audio, _) => true,
        };
        Some((kind, compressible))
    });
    unsafe { file.set_data(KIND_KEY, found) };
    found
}

/// The kind of media `file` is, or `None` for anything else and for voice messages.
pub(crate) fn media_kind(file: &gio::File) -> Option<MediaKind> {
    probe(file).map(|(kind, _)| kind)
}

/// Whether `file` can be sent compressed, so its card offers SD.
pub(crate) fn compressible(file: &gio::File) -> bool {
    probe(file).is_some_and(|(_, compressible)| compressible)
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

fn compress(file: &gio::File) -> bool {
    unsafe { file.data::<bool>(COMPRESS_KEY).is_some_and(|value| *value.as_ref()) }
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

/// The name of an attachment card, ellipsized to fit, inside a button: a click, Enter or Space
/// opens a small popover to rename the file as it will be sent. The full name is its tooltip.
pub(crate) fn name_label(card: &gtk::Overlay, file: &gio::File, name: &str) -> gtk::Button {
    let shown = label(name, "attachment-preview-name");
    shown.set_widget_name("attachment-name");
    shown.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    shown.set_max_width_chars(20);
    shown.set_single_line_mode(true);
    shown.set_halign(gtk::Align::Start);
    let button = gtk::Button::new();
    button.add_css_class("flat");
    button.add_css_class("attachment-preview-name-button");
    button.set_widget_name("attachment-name-button");
    button.set_child(Some(&shown));
    button.set_halign(gtk::Align::Start);
    button.set_valign(gtk::Align::End);
    button.set_tooltip_text(Some(name));
    button.set_cursor_from_name(Some("pointer"));
    button.update_property(&[gtk::accessible::Property::Label(&format!("Rename {name}"))]);
    let (original, card_weak, staged) = (name.to_string(), card.downgrade(), file.clone());
    button.connect_clicked(move |button| {
        open_rename(button, &original, card_weak.upgrade(), &staged);
    });
    button
}

/// The rename popover of `button`: the name without its extension is selected; Enter keeps the
/// cleaned name (with the original extension), Escape or closing keeps the old one.
fn open_rename(button: &gtk::Button, original: &str, card: Option<gtk::Overlay>, staged: &gio::File) {
    let Some(shown) = button.child().and_downcast::<gtk::Label>() else {
        return;
    };
    let entry = gtk::Entry::new();
    entry.set_widget_name("attachment-rename-entry");
    entry.set_text(&shown.label());
    entry.set_width_chars(24);
    entry.update_property(&[gtk::accessible::Property::Label("File name")]);
    let popover = gtk::Popover::new();
    popover.set_child(Some(&entry));
    popover.set_parent(button);
    popover.connect_closed(|popover| {
        let popover = popover.clone();
        glib::idle_add_local_once(move || popover.unparent());
    });
    let (original, card_weak, staged, popover_weak) = (original.to_string(), card.map(|card| card.downgrade()), staged.clone(), popover.downgrade());
    let label_weak = shown.downgrade();
    let button_weak = button.downgrade();
    entry.connect_activate(move |entry| {
        let name = crate::attachment_names::edited(&original, &entry.text());
        if let Some(shown) = label_weak.upgrade() {
            shown.set_label(&name);
        }
        if let Some(button) = button_weak.upgrade() {
            button.set_tooltip_text(Some(&name));
            button.update_property(&[gtk::accessible::Property::Label(&format!("Rename {name}"))]);
        }
        if let Some(card) = card_weak.as_ref().and_then(|card| card.upgrade()) {
            card.update_property(&[gtk::accessible::Property::Label(&name)]);
        }
        // SAFETY: read back as a `String` by `send_queue::upload_name`.
        unsafe { staged.set_data(NAME_KEY, name) };
        if let Some(popover) = popover_weak.upgrade() {
            popover.popdown();
        }
    });
    popover.popup();
    let select = move |entry: &gtk::Entry| {
        let text = entry.text();
        let stem = text.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map_or(text.as_str(), |(stem, _)| stem);
        entry.select_region(0, stem.chars().count() as i32);
    };
    entry.grab_focus();
    select(&entry);
    let entry_weak = entry.downgrade();
    glib::idle_add_local_once(move || {
        if let Some(entry) = entry_weak.upgrade() {
            select(&entry);
        }
    });
}

/// SD on the card of a file that can be compressed: on, the file is sent compressed; off, in
/// original quality. It starts from the last choice, and a change becomes the next default.
pub(crate) fn compress_toggle(ui: &Rc<Ui>, file: &gio::File) -> Option<gtk::ToggleButton> {
    if !compressible(file) {
        return None;
    }
    let on = ui.store.pref(MODE_PREF, "compressed") != "original";
    // SAFETY: read back as a `bool` by `compress`.
    unsafe { file.set_data(COMPRESS_KEY, on) };
    let toggle = gtk::ToggleButton::with_label("SD");
    toggle.set_widget_name("attachment-sd");
    toggle.add_css_class("flat");
    toggle.add_css_class("attachment-preview-remove");
    toggle.add_css_class("attachment-sd");
    toggle.set_valign(gtk::Align::Start);
    toggle.set_active(on);
    let describe = |toggle: &gtk::ToggleButton| {
        let text = if toggle.is_active() { SD_ON } else { SD_OFF };
        toggle.set_tooltip_text(Some(text));
        toggle.update_property(&[gtk::accessible::Property::Label(text)]);
    };
    describe(&toggle);
    let (weak, staged) = (Rc::downgrade(ui), file.clone());
    toggle.connect_toggled(move |toggle| {
        describe(toggle);
        let on = toggle.is_active();
        // SAFETY: read back as a `bool` by `compress`.
        unsafe { staged.set_data(COMPRESS_KEY, on) };
        if let Some(ui) = weak.upgrade() {
            let _ = ui.store.set_pref(MODE_PREF, if on { "compressed" } else { "original" });
        }
    });
    Some(toggle)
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
    /// A new message or conversation: stop any preparation in flight.
    pub(crate) fn reset_send_modes(&self) {
        if self.send_modes.busy.get() {
            self.stop_processing();
        }
    }

    /// A compression preference as stored, or its default when the stored value is unknown.
    pub(crate) fn compression_pref(&self, (key, default, choices): (&str, &str, &[(&str, &str)])) -> String {
        let stored = self.store.pref(key, default);
        if choices.iter().any(|(value, _)| *value == stored) { stored } else { default.to_string() }
    }

    /// Video quality, picture size, audio quality and video bitrate reduction for compressing, as
    /// Preferences say: the values `send_prep::Quality::from_prefs` takes (it normalizes the last).
    pub(crate) fn compression_prefs(&self) -> (String, String, String, String) {
        (
            self.compression_pref(VIDEO_QUALITY),
            self.compression_pref(PICTURE_SIZE),
            self.compression_pref(AUDIO_QUALITY),
            self.store.pref(VIDEO_REDUCTION.0, VIDEO_REDUCTION.1),
        )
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

    /// Send the staged `files` with `caption`. A file with SD on is compressed first; other media
    /// lose their metadata when Preferences → Privacy says so; everything else goes as it is.
    pub(crate) fn send_attachments(self: &Rc<Self>, files: Vec<gio::File>, caption: &str) {
        if self.send_modes.busy.get() {
            return;
        }
        let strip = self.store.pref(STRIP_PREF, "true") == "true";
        let quality = {
            let (v, p, a, r) = self.compression_prefs();
            crate::send_prep::Quality::from_prefs(&v, &p, &a, &r)
        };
        let jobs: Vec<(usize, SendMode)> = files
            .iter()
            .enumerate()
            .filter(|(_, file)| media_kind(file).is_some() && !send_original(file))
            .filter_map(|(index, file)| {
                if compressible(file) && compress(file) {
                    Some((index, SendMode::Compress))
                } else {
                    strip.then_some((index, SendMode::Strip))
                }
            })
            .collect();
        if jobs.is_empty() {
            if self.queue_local_files(files, caption, false, true) {
                self.reset_send_modes();
            }
            return;
        }
        let generation = self.send_modes.generation.get() + 1;
        self.send_modes.generation.set(generation);
        let cancel = Arc::new(AtomicBool::new(false));
        self.send_modes.cancel.replace(cancel.clone());
        self.freeze_composer();
        for index in 0..files.len() {
            if jobs.iter().any(|(job, _)| *job == index) {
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
            let mut prepared: Vec<(usize, SendMode, PathBuf, &'static str)> = Vec::new();
            for &(index, mode) in &jobs {
                let Some(ui) = current(&weak) else {
                    discard(prepared.into_iter().map(|(_, _, path, _)| path));
                    return;
                };
                let source = files[index].path();
                let (Some(source), Some(dir)) = (source, dir.clone()) else {
                    discard(prepared.into_iter().map(|(_, _, path, _)| path));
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
                    prepare_for_send_with(&source, mode, &dir, &|| worker_cancel.load(Ordering::Relaxed), &|permille| {
                        progress.store(permille, Ordering::Relaxed)
                    }, quality)
                    .map(|prepared| (prepared.path, prepared.extension))
                })
                .await
                .unwrap_or(Err("This file could not be prepared for sending"));
                ticker.remove();
                let Some(ui) = current(&weak) else {
                    discard(prepared.into_iter().map(|(_, _, path, _)| path).chain(result.ok().map(|(path, _)| path)));
                    return;
                };
                match result {
                    Ok((path, extension)) => prepared.push((index, mode, path, extension)),
                    Err(reason) => {
                        discard(prepared.into_iter().map(|(_, _, path, _)| path));
                        ui.unfreeze_composer();
                        ui.card_error(index, reason);
                        return;
                    }
                }
            }
            let Some(ui) = current(&weak) else {
                discard(prepared.into_iter().map(|(_, _, path, _)| path));
                return;
            };
            ui.unfreeze_composer();
            let still_here = {
                let state = ui.state.borrow();
                state.account == account && state.current().jid == peer
            };
            if !still_here {
                discard(prepared.into_iter().map(|(_, _, path, _)| path));
                return;
            }
            let mut outgoing = files.clone();
            for (index, mode, path, extension) in &prepared {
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
                discard(prepared.iter().filter_map(|(index, _, _, _)| files[*index].path()));
                ui.reset_send_modes();
            } else {
                discard(prepared.into_iter().map(|(_, _, path, _)| path));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Account, State};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0aIDATx\x9cc\x00\x01\x00\x00\x05\x00\x01\x0d\x0a\x2d\xb4\x00\x00\x00\x00IEND\xaeB\x60\x82";
    const MP4: &[u8] = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2";
    const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";

    #[test]
    fn a_file_is_media_by_its_header_and_voice_messages_never_are() {
        let dir = std::env::temp_dir().join(format!("send-modes-kind-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("named.txt");
        std::fs::write(&png, PNG).unwrap();
        let text = dir.join("picture.png");
        std::fs::write(&text, b"just words").unwrap();
        let gif = dir.join("loop.gif");
        std::fs::write(&gif, GIF).unwrap();
        let video = dir.join("clip.bin");
        std::fs::write(&video, MP4).unwrap();
        assert_eq!(media_kind(&gio::File::for_path(&png)), Some(MediaKind::Image));
        assert!(compressible(&gio::File::for_path(&png)));
        assert_eq!(media_kind(&gio::File::for_path(&gif)), Some(MediaKind::Image));
        assert!(!compressible(&gio::File::for_path(&gif)), "a GIF is never compressed");
        assert!(compressible(&gio::File::for_path(&video)));
        assert_eq!(media_kind(&gio::File::for_path(&text)), None);
        assert!(!compressible(&gio::File::for_path(&text)));
        assert_eq!(media_kind(&gio::File::for_path(dir.join("missing.png"))), None);
        let voice = gio::File::for_path(&png);
        unsafe { voice.set_data("monogram-voice-message", true) };
        assert_eq!(media_kind(&voice), None);
        assert!(!compressible(&voice));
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

    fn sd(ui: &Ui, index: usize) -> Option<gtk::ToggleButton> {
        named(&card(ui, index), "attachment-sd").and_downcast::<gtk::ToggleButton>()
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn sd_appears_only_on_files_that_can_be_compressed() {
        let ui = open_ui("com.negzero.SendModesVisible");
        let voice = file("voice.ogg", b"OggS\x00\x02");
        unsafe { voice.set_data("monogram-voice-message", true) };
        assert!(ui.stage_attachment_files(vec![
            file("dot.png", PNG),
            file("clip.mp4", MP4),
            file("notes.txt", b"plain text"),
            file("loop.gif", GIF),
            voice,
        ]));
        settle();
        assert!(sd(&ui, 0).is_some(), "a still picture can be compressed");
        assert!(sd(&ui, 1).is_some(), "a video can be compressed");
        assert!(sd(&ui, 2).is_none(), "nothing to compress in a text file");
        assert!(sd(&ui, 3).is_none(), "GIFs are sent as they are");
        assert!(sd(&ui, 4).is_none(), "voice messages are never processed");
        ui.window.close();
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn sd_starts_from_the_last_choice_and_remembers_a_change() {
        let ui = open_ui("com.negzero.SendModesPreference");
        ui.store.set_pref(MODE_PREF, "original").unwrap();
        assert!(ui.stage_attachment_files(vec![file("dot.png", PNG)]));
        settle();
        let toggle = sd(&ui, 0).expect("SD");
        assert!(!toggle.is_active());
        assert_eq!(toggle.tooltip_text().as_deref(), Some(SD_OFF));
        toggle.set_active(true);
        assert_eq!(toggle.tooltip_text().as_deref(), Some(SD_ON));
        assert_eq!(ui.store.pref(MODE_PREF, ""), "compressed");
        assert!(compress(&ui.attachments.borrow()[0]));
        assert!(ui.stage_attachment_files(vec![file("other.png", PNG)]));
        settle();
        assert!(sd(&ui, 1).expect("SD").is_active(), "a new card starts compressed again");
        ui.window.close();
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn a_renamed_attachment_is_sent_under_its_new_name() {
        let ui = open_ui("com.negzero.SendModesRename");
        live(&ui);
        ui.store.set_pref(MODE_PREF, "original").unwrap();
        ui.store.set_pref(STRIP_PREF, "false").unwrap();
        let staged = file("IMG_0001.png", PNG);
        assert!(ui.stage_attachment_files(vec![staged.clone(), file("notes.txt", b"words")]));
        settle();
        let button = named(&card(&ui, 0), "attachment-name-button").and_downcast::<gtk::Button>().expect("a name button");
        assert!(button.can_focus() && button.is_focusable(), "the name is reachable by keyboard");
        let name = named(button.upcast_ref(), "attachment-name").and_downcast::<gtk::Label>().expect("a name label");
        assert_eq!(name.ellipsize(), gtk::pango::EllipsizeMode::Middle);
        button.emit_clicked();
        settle();
        let entry = named(button.upcast_ref(), "attachment-rename-entry").and_downcast::<gtk::Entry>().expect("a rename entry");
        assert_eq!(entry.text(), "IMG_0001.png");
        assert_eq!(entry.selection_bounds(), Some((0, 8)), "the name without its extension is selected");
        entry.set_text("  Beach day/2 ");
        entry.emit_activate();
        settle();
        let expected = crate::attachment_names::edited("IMG_0001.png", "  Beach day/2 ");
        assert!(expected.ends_with(".png"), "{expected}");
        assert_eq!(name.label(), expected);
        assert_eq!(button.tooltip_text().as_deref(), Some(expected.as_str()));
        assert_eq!(name.ellipsize(), gtk::pango::EllipsizeMode::Middle);
        assert_eq!(crate::send_queue::upload_name(&staged), expected);
        assert!(named(button.upcast_ref(), "attachment-rename-entry").is_none(), "the popover is gone");
        ui.send();
        assert!(!ui.send_modes.busy(), "nothing to process");
        settle();
        assert_eq!(uploads(&ui), [expected, "notes.txt".to_string()]);
        assert!(ui.attachments.borrow().is_empty());
        ui.window.close();
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn a_long_name_stays_inside_its_card() {
        let ui = open_ui("com.negzero.SendModesLongName");
        let long = format!("{}.png", "a-very-long-holiday-picture-name".repeat(6));
        assert!(ui.stage_attachment_files(vec![file(&long, PNG)]));
        settle();
        let card = card(&ui, 0);
        let (_, natural, _, _) = card.measure(gtk::Orientation::Horizontal, -1);
        assert!(natural <= 180, "the card is {natural} px wide");
        let name = named(&card, "attachment-name").and_downcast::<gtk::Label>().unwrap();
        let button = named(&card, "attachment-name-button").and_downcast::<gtk::Button>().unwrap();
        assert_eq!(button.tooltip_text().as_deref(), Some(long.as_str()));
        assert!(name.width() <= card.width(), "the name is {} px in a {} px card", name.width(), card.width());
        assert!(card.width() <= 180, "the card is {} px wide", card.width());
        ui.window.close();
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn without_sd_or_metadata_removal_a_file_is_sent_unprocessed() {
        let ui = open_ui("com.negzero.SendModesUnprocessed");
        live(&ui);
        ui.store.set_pref(STRIP_PREF, "false").unwrap();
        assert!(ui.stage_attachment_files(vec![file("dot.png", PNG)]));
        settle();
        sd(&ui, 0).expect("SD").set_active(false);
        ui.send();
        assert!(!ui.send_modes.busy(), "nothing to process");
        settle();
        assert_eq!(uploads(&ui), ["dot.png"]);
        ui.window.close();
    }

    fn combo(root: &gtk::Widget, title: &str) -> Option<adw::ComboRow> {
        if let Some(row) = root.downcast_ref::<adw::ComboRow>().filter(|row| row.title() == title) {
            return Some(row.clone());
        }
        let mut child = root.first_child();
        while let Some(current) = child {
            if let Some(found) = combo(&current, title) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }

    fn action_row(root: &gtk::Widget, title: &str) -> Option<adw::ActionRow> {
        if let Some(row) = root.downcast_ref::<adw::ActionRow>().filter(|row| row.title() == title) {
            return Some(row.clone());
        }
        let mut child = root.first_child();
        while let Some(current) = child {
            if let Some(found) = action_row(&current, title) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }

    fn scale_in(root: &gtk::Widget) -> Option<gtk::Scale> {
        if let Some(scale) = root.downcast_ref::<gtk::Scale>() {
            return Some(scale.clone());
        }
        let mut child = root.first_child();
        while let Some(current) = child {
            if let Some(found) = scale_in(&current) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn compression_settings_sit_in_general_preferences_and_are_saved() {
        let ui = open_ui("com.negzero.SendModesCompressionPrefs");
        ui.store.set_pref(VIDEO_QUALITY.0, "nonsense").unwrap();
        ui.store.set_pref(VIDEO_REDUCTION.0, "nonsense").unwrap();
        let strings = |[v, p, a, r]: [&str; 4]| (v.to_string(), p.to_string(), a.to_string(), r.to_string());
        assert_eq!(ui.compression_prefs(), strings(["720", "high", "128", "nonsense"]));
        ui.preferences();
        settle();
        let dialog = ui.window.visible_dialog().and_downcast::<adw::PreferencesDialog>().expect("preferences");
        let page = dialog.visible_page().expect("a page");
        assert_eq!(page.downcast_ref::<adw::PreferencesPage>().unwrap().title(), "General");
        let video = combo(page.upcast_ref(), "Video quality").expect("Video quality");
        let picture = combo(page.upcast_ref(), "Picture size").expect("Picture size");
        let audio = combo(page.upcast_ref(), "Audio quality").expect("Audio quality");
        assert_eq!(video.selected(), 1, "an unknown value shows the default");
        assert_eq!(picture.selected(), 1);
        assert_eq!(audio.selected(), 2);
        video.set_selected(2);
        picture.set_selected(0);
        audio.set_selected(3);
        assert_eq!(ui.compression_prefs(), strings(["1080", "standard", "192", "nonsense"]));
        let reduction = action_row(page.upcast_ref(), "Video bitrate reduction").expect("Video bitrate reduction");
        assert_eq!(
            reduction.subtitle().as_deref(),
            Some("How much of the original video bitrate is dropped when compressing")
        );
        let scale = scale_in(reduction.upcast_ref()).expect("a slider");
        assert_eq!((scale.adjustment().lower(), scale.adjustment().upper()), (10.0, 90.0));
        assert_eq!(scale.value(), 50.0, "an unknown value shows the default");
        scale.set_value(73.0);
        assert_eq!(scale.value(), 75.0, "snapped to 5 %");
        assert_eq!(ui.compression_prefs().3, "75");
        scale.set_value(10.0);
        assert_eq!(ui.compression_prefs().3, "10");
        assert_eq!(crate::send_prep::Quality::from_prefs("720", "high", "128", &ui.compression_prefs().3).video_reduction, 10);
        dialog.close();
        ui.window.close();
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn a_file_that_cannot_be_processed_stops_the_send_and_offers_the_original() {
        let ui = open_ui("com.negzero.SendModesFailure");
        live(&ui);
        ui.store.set_pref(MODE_PREF, "compressed").unwrap();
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
