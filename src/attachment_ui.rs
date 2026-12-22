use crate::{downloads::Status, model::Message, ui::Ui, widgets::*};
use adw::prelude::*;
use gtk::{gio, glib};
use std::{
    cell::Cell,
    rc::Rc,
    time::Duration,
};
/// Encryption alone is not trust: a stranger can encrypt, so only own, contact or joined-room chats qualify.
pub(crate) fn automatic_media_allowed(smoke: bool, own: bool, _encrypted: bool, chat: &crate::model::Chat) -> bool {
    !smoke && (own || chat.contact || chat.group && chat.room_joined)
}
pub(crate) fn download_status(status: Option<&Status>) -> String {
    match status {
        Some(Status::Running { bytes, total, reconnecting }) => {
            let mut text = match total {
                Some(total) => format!("{} / {}", glib::format_size(*bytes), glib::format_size(*total)),
                None => format!("{} downloaded", glib::format_size(*bytes)),
            };
            if *reconnecting { text.push_str(" · Reconnecting…"); }
            text
        }
        Some(Status::Ready(_)) => "Preparing preview…".into(),
        Some(Status::Failed(reason) | Status::Deferred { reason, .. }) => (*reason).into(),
        Some(Status::Cancelled) => "Download cancelled".into(),
        None => "Preparing download…".into(),
    }
}
/// Whether a bubble offers "Play while downloading": a video (not a sticker) that is not in the
/// cache yet and is not already playing in its bubble.
fn offers_play(file: &crate::file_share::Attachment, status: Option<&Status>, inline: bool) -> bool {
    file.video_candidate()
        && !file.sticker
        && !inline
        && matches!(status, None | Some(Status::Running { .. } | Status::Deferred { .. }))
}
/// While the video downloads, tapping the bubble plays it there; the separate ▶ is only for a video
/// whose download has not started.
pub(crate) fn plays_on_tap(file: &crate::file_share::Attachment, status: Option<&Status>, inline: bool) -> bool {
    offers_play(file, status, inline) && matches!(status, Some(Status::Running { .. }))
}
impl Ui {
    pub fn attachment_content(self: &Rc<Self>, message: &Message) -> gtk::Box {
        let file = message.attachment.as_ref().unwrap().clone();
        // The sandboxed, strictly checked player takes the formats it supports; the rest fall back
        // to the media player, as before.
        if file.audio_candidate() {
            return self.audio_attachment(message);
        }
        if file.player_audio_candidate() {
            return self.player_audio_attachment(message);
        }
        if file.media_candidate() {
            // Not auto-downloaded, over the limit, or "open in apps": a file row with a download
            // button, never a preview and never a tap that launches another program.
            if let Some(card) = self.download_card_policy(message) {
                return self.download_card(message, card);
            }
            return self.media_attachment(message);
        }
        let owner = self.state.borrow().account.clone();
        let id = message.id.clone();
        let pack = crate::pack_files::is_pack(&file.name, &file.mime);
        let media = file.media_candidate();
        let video = file.video_candidate();
        let content = bx(true, 4);
        let controls = bx(true, 4);
        controls.add_css_class("attachment-controls");
        if file.video_candidate() {
            self.attach_video(message, &content, &controls, None);
        } else {
            self.attach_image(message, &content, &controls);
        }
        content.append(&controls);
        content.add_css_class("document-attachment");
        let line = bx(false, 8);
        let icon = if media {
            "image-x-generic-symbolic"
        } else {
            "document-save-symbolic"
        };
        let image = gtk::Image::from_icon_name(icon);
        image.set_pixel_size(24);
        line.append(&image);
        let words = bx(true, 2);
        let name = text(&file.name, "heading");
        name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        name.set_max_width_chars(30);
        words.set_hexpand(true);
        words.set_valign(gtk::Align::Center);
        words.append(&name);
        let detail = match (media, file.size) {
            (true, Some(size)) => glib::format_size(size).to_string(),
            (true, None) => String::new(),
            (false, Some(size)) => format!("{} · {}", glib::format_size(size), file.mime),
            (false, None) => file.mime.clone(),
        };
        let info = text(&detail, "caption dim-label");
        info.set_ellipsize(gtk::pango::EllipsizeMode::End);
        info.set_max_width_chars(30);
        info.set_visible(!detail.is_empty());
        words.append(&info);
        line.append(&words);
        let action = gtk::Button::with_label("Download");
        action.set_valign(gtk::Align::Center);
        line.append(&action);
        controls.append(&line);
        let progress = gtk::ProgressBar::new();
        progress.set_visible(false);
        controls.append(&progress);
        let weak = Rc::downgrade(self);
        let source = file.clone();
        let account = owner.clone();
        let open_requested=Rc::new(Cell::new(false));
        let pending_open=open_requested.clone();
        action.connect_clicked(move |_| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if ui.state.borrow().account != account {
                return;
            }
            match ui.downloads.borrow().status(&account, &source) {
                Some(Status::Running { .. }) => {}
                Some(Status::Ready(path)) if path.is_file() => {
                    if pack {
                        ui.open_pack_file(gio::File::for_path(&path));
                    } else if video && crate::focus_pause::previews_off() {
                        ui.open_in_app(&id);
                    } else if !media {
                        ui.save_attachment(&id, &path);
                    }
                    return;
                }
                _ => {}
            }
            if !pack && !matches!(ui.downloads.borrow().status(&account, &source), Some(Status::Running { .. })) {
                ui.save_attachment_picker(&id, None);
                return;
            }
            let running = matches!(
                ui.downloads.borrow().status(&account, &source),
                Some(Status::Running { .. })
            );
            if running {
                pending_open.set(false);
                ui.downloads.borrow_mut().cancel(&account, &source);
            } else {
                let result = ui.downloads.borrow_mut().start(&account, source.clone());
                if let Err(reason) = result {
                    ui.notice(reason);
                } else if pack {pending_open.set(true);}
            }
        });
        let weak = Rc::downgrade(self);
        let a = action.downgrade();
        let p = progress.downgrade();
        let l = info.downgrade();
        let visible = controls.downgrade();
        glib::timeout_add_local(Duration::from_millis(150), move || {
            let (Some(ui), Some(action), Some(progress), Some(info)) =
                (weak.upgrade(), a.upgrade(), p.upgrade(), l.upgrade())
            else {
                return glib::ControlFlow::Break;
            };
            if ui.state.borrow().account != owner {
                return glib::ControlFlow::Break;
            }
            let Some(_controls) = visible.upgrade().filter(|controls| controls.is_visible()) else {
                return glib::ControlFlow::Break;
            };
            let status = ui.downloads.borrow().status(&owner, &file);
            if open_requested.get() {
                match &status {
                    Some(Status::Ready(path))=>{open_requested.set(false);ui.open_pack_file(gio::File::for_path(path));}
                    Some(Status::Failed(_) | Status::Cancelled)=>open_requested.set(false),
                    _=>{}
                }
            }

            let ready = matches!(status, Some(Status::Ready(_)));
            let no_preview = video && crate::focus_pause::previews_off();
            action.set_visible(!media || !ready || no_preview);
            progress.set_visible(matches!(status, Some(Status::Running { .. })));
            let (title, subtitle) = match status {
                Some(Status::Running {
                    bytes,
                    total,
                    reconnecting,
                }) => {
                    if let Some(total) = total.filter(|n| *n > 0) {
                        progress.set_fraction((bytes as f64 / total as f64).clamp(0., 1.));
                    } else {
                        progress.pulse();
                    }
                    (
                        "Cancel",
                        if reconnecting {
                            "Reconnecting to download server…".into()
                        } else {
                            match total {
                                Some(total) => format!(
                                    "{} of {}",
                                    glib::format_size(bytes),
                                    glib::format_size(total)
                                ),
                                None => format!("{} downloaded", glib::format_size(bytes)),
                            }
                        },
                    )
                }
                Some(Status::Ready(_)) if no_preview => ready_without_preview(),
                Some(Status::Ready(_)) if media => ("", "Preparing preview…".into()),
                Some(Status::Ready(_)) if pack => ("Open Pack", "Downloaded".into()),
                Some(Status::Ready(_)) => ("Save As…", "Downloaded".into()),
                Some(Status::Deferred { reason, total }) => (
                    "Download",
                    total.map_or_else(
                        || reason.into(),
                        |size| format!("{} · {reason}", glib::format_size(size)),
                    ),
                ),
                Some(Status::Failed(reason)) => ("Retry", reason.into()),
                Some(Status::Cancelled) => ("Retry", "Download cancelled".into()),
                None => ("Download", detail.clone()),
            };
            action.set_label(title);
            info.set_text(&subtitle);
            info.set_visible(!subtitle.is_empty());
            glib::ControlFlow::Continue
        });
        content
    }
    pub(crate) fn media_attachment(self: &Rc<Self>, message: &Message) -> gtk::Box {
        let file = message.attachment.as_ref().unwrap().clone();
        let owner = self.state.borrow().account.clone();
        let peer = self.state.borrow().current().jid.clone();
        let id = message.id.clone();
        let width = if file.sticker { 168 } else { 320 };
        let placeholder = AspectImage::thumbnail(width, file.sticker);
        let dimensions = self
            .store
            .media_dimensions(&owner, &peer, &message.id, &file);
        placeholder.set_ratio(
            dimensions
                .map_or(4. / 3., |(w, h)| f64::from(w) / f64::from(h))
                .clamp(0.3, 4.),
        );
        let overlay = gtk::Overlay::builder()
            .child(&placeholder)
            .halign(gtk::Align::Start)
            .build();
        overlay.add_css_class("media-download");
        if file.sticker {
            overlay.add_css_class("sticker-download");
        }
        let actual = bx(true, 0);
        overlay.add_overlay(&actual);
        let controls = bx(true, 4);
        controls.set_halign(gtk::Align::Center);
        controls.set_valign(gtk::Align::Center);
        controls.add_css_class("media-download-controls");
        let button = gtk::Button::from_icon_name("process-stop-symbolic");
        button.add_css_class("circular");
        button.add_css_class("media-download-action");
        button.set_tooltip_text(Some("Cancel download"));
        let fraction = Rc::new(Cell::new(None::<f64>));
        let displayed_fraction = Rc::new(Cell::<f64>::new(0.));
        let disk = transfer_progress_ring(fraction.clone(), displayed_fraction.clone());
        let action = gtk::Overlay::builder().child(&disk).build();
        button.set_halign(gtk::Align::Center);
        button.set_valign(gtk::Align::Center);
        action.add_overlay(&button);
        // "Play while downloading", next to the download button: plays the video in the bubble.
        let play = gtk::Button::from_icon_name("media-playback-start-symbolic");
        play.add_css_class("circular");
        play.add_css_class("media-download-action");
        play.set_tooltip_text(Some("Play while downloading"));
        play.update_property(&[gtk::accessible::Property::Label("Play while downloading")]);
        play.set_valign(gtk::Align::Center);
        {
            let status = self.downloads.borrow().status(&owner, &file);
            let inline = self.progressive.is_inline(&id);
            play.set_visible(offers_play(&file, status.as_ref(), inline) && !plays_on_tap(&file, status.as_ref(), inline));
            overlay.set_cursor_from_name(plays_on_tap(&file, status.as_ref(), inline).then_some("pointer"));
        }
        let row = bx(false, 8);
        row.set_halign(gtk::Align::Center);
        row.append(&action);
        row.append(&play);
        controls.append(&row);
        let status = wrap("", "caption");
        status.set_visible(false);
        status.set_max_width_chars(26);
        status.set_justify(gtk::Justification::Center);
        controls.append(&status);
        overlay.add_overlay(&controls);
        // A click the download button or the player's own controls did not take.
        let tap = gtk::GestureClick::new();
        {
            let (weak, play, stage, file, owner, id) = (
                Rc::downgrade(self),
                play.downgrade(),
                overlay.downgrade(),
                file.clone(),
                owner.clone(),
                id.clone(),
            );
            tap.connect_released(move |gesture, _, _, _| {
                let (Some(ui), Some(play), Some(stage)) = (weak.upgrade(), play.upgrade(), stage.upgrade()) else { return };
                let status = ui.downloads.borrow().status(&owner, &file);
                if plays_on_tap(&file, status.as_ref(), ui.progressive.is_inline(&id)) {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    play.emit_clicked();
                    if ui.progressive.is_inline(&id) {
                        stage.set_cursor_from_name(None);
                    }
                }
            });
        }
        overlay.add_controller(tap);
        if file.video_candidate() {
            self.attach_video(message, &actual, &controls, Some(&play));
        } else {
            self.attach_image(message, &actual, &controls);
        }
        // A RAM-cached preview may already have completed before its overlay was parented.
        fn painted(widget: &gtk::Widget) -> Option<gtk::gdk::Paintable> {
            if let Some(image) = widget.downcast_ref::<AspectImage>()
                && let Some(paintable) = image.paintable()
            {
                return Some(paintable);
            }
            let mut child = widget.first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                if let Some(image) = painted(&widget) {
                    return Some(image);
                }
            }
            None
        }
        if !controls.is_visible()
            && let Some(image) = painted(actual.upcast_ref())
        {
            placeholder.set_ratio(image.intrinsic_aspect_ratio());
        }
        let auto_flags = (message.own, message.encrypted);
        let cancelled = Rc::new(Cell::new(false));
        let cancelled_action = cancelled.clone();
        let weak = Rc::downgrade(self);
        let account = owner.clone();
        let source = file.clone();
        let error_panel = controls.downgrade();
        let action_peer = peer.clone();
        let action_id = id.clone();
        button.connect_clicked(move |_| {
            let Some(ui) = weak
                .upgrade()
                .filter(|ui| ui.attachment_is_current(&account, &action_peer, &action_id, &source))
            else {
                return;
            };
            let preview_error = error_panel.upgrade().is_some_and(|controls| {
                let failed = controls.has_css_class("media-preview-error");
                controls.remove_css_class("media-preview-error");
                failed
            });
            if preview_error {
                cancelled_action.set(false);
                ui.images.borrow_mut().invalidate(&source);
                ui.downloads.borrow_mut().invalidate(&account, &source);
                if let Err(reason) = ui.downloads.borrow_mut().start(&account, source.clone()) {
                    ui.notice(reason);
                }
                return;
            }
            let allow_auto = ui.auto_download_enabled.get() && !source.manual && automatic_media_allowed(ui.smoke, auto_flags.0, auto_flags.1, ui.state.borrow().current());
            let state = ui.downloads.borrow().status(&account, &source);
            if matches!(state, Some(Status::Running { .. } | Status::Ready(_)))
                || state.is_none() && allow_auto && !cancelled_action.get()
            {
                cancelled_action.set(true);
                ui.progressive.stop_for(&account, &source);
                ui.downloads.borrow_mut().cancel(&account, &source);
                ui.images.borrow_mut().invalidate(&source);
            } else {
                cancelled_action.set(false);
                if let Err(reason) = ui.downloads.borrow_mut().start(&account, source.clone()) {
                    ui.notice(reason);
                }
            }
        });

        let weak = Rc::downgrade(self);
        let panel = controls.downgrade();
        let action = button.downgrade();
        let ring = disk.downgrade();
        let feedback = status.downgrade();
        let offer = play.downgrade();
        let stage = overlay.downgrade();
        let animating = Rc::new(Cell::new(false));
        let tick_running = Rc::new(Cell::new(false));
        let last_frame = Rc::new(Cell::new(None::<i64>));
        glib::timeout_add_local(Duration::from_millis(80), move || {
            let (Some(ui), Some(controls), Some(button), Some(ring), Some(label)) = (
                weak.upgrade(),
                panel.upgrade(),
                action.upgrade(),
                ring.upgrade(),
                feedback.upgrade(),
            ) else {
                animating.set(false);
                return glib::ControlFlow::Break;
            };
            if ui.state.borrow().account != owner {
                animating.set(false);
                return glib::ControlFlow::Break;
            }
            // Cached rows are detached and their chat's loaded messages are cleared.
            // Keep the poll alive until remapped, then validate the restored attachment.
            if !controls.is_visible() || !ui.in_chat_viewport(&controls) {
                animating.set(false);
                return glib::ControlFlow::Continue;
            }
            if !ui.attachment_is_current(&owner, &peer, &id, &file) {
                animating.set(false);
                return glib::ControlFlow::Break;
            }
            let mut state = if cancelled.get() {
                Some(Status::Cancelled)
            } else {
                ui.downloads.borrow().status(&owner, &file)
            };
            let allow_auto = ui.auto_download_enabled.get() && !file.manual && automatic_media_allowed(ui.smoke, auto_flags.0, auto_flags.1, ui.state.borrow().current());
            if state.is_none() && allow_auto {
                ui.downloads
                    .borrow_mut()
                    .start_automatic(&owner, file.clone(), if ui.auto_download_enabled.get(){ui.auto_download_limit.get()}else{0});
                state = ui.downloads.borrow().status(&owner, &file);
            }
            let detail = download_status(state.as_ref());
            let preview_error = controls.has_css_class("media-preview-error");
            let active = !preview_error
                && (matches!(
                    state.as_ref(),
                    Some(Status::Running { .. } | Status::Ready(_))
                ) || state.is_none() && allow_auto);
            // While the video plays in the bubble, the download button moves to the corner so the
            // player's own controls stay reachable.
            let inline = ui.progressive.is_inline(&id) || controls.has_css_class("progressive-preview");
            if let Some(play) = offer.upgrade() {
                play.set_visible(!preview_error && offers_play(&file, state.as_ref(), inline) && !plays_on_tap(&file, state.as_ref(), inline));
            }
            if let Some(stage) = stage.upgrade() {
                stage.set_cursor_from_name((!preview_error && plays_on_tap(&file, state.as_ref(), inline)).then_some("pointer"));
            }
            controls.set_halign(if inline { gtk::Align::End } else { gtk::Align::Center });
            controls.set_valign(if inline { gtk::Align::Start } else { gtk::Align::Center });
            let (icon, title, reason, progress) = if preview_error {
                (
                    "view-refresh-symbolic",
                    "Retry preparation",
                    Some("Media preview unavailable"),
                    Some(0.),
                )
            } else {
                match state {
                    Some(Status::Running {
                        bytes,
                        total,
                        ..
                    }) => (
                        "process-stop-symbolic",
                        "Cancel download",
                        Some(detail.as_str()),
                        total
                            .filter(|total| *total > 0)
                            .map(|total| bytes as f64 / total as f64),
                    ),
                    Some(Status::Ready(_)) => {
                        ("process-stop-symbolic", "Cancel preparation", Some(detail.as_str()), None)
                    }
                    Some(Status::Failed(reason) | Status::Deferred { reason, .. }) => (
                        "view-refresh-symbolic",
                        "Retry download",
                        Some(reason),
                        Some(0.),
                    ),
                    Some(Status::Cancelled) => {
                        ("folder-download-symbolic", "Download media", None, Some(0.))
                    }
                    None if allow_auto => {
                        ("process-stop-symbolic", "Preparing download", None, None)
                    }
                    None => ("folder-download-symbolic", "Download media", None, Some(0.)),
                }
            };
            button.set_icon_name(icon);
            button.set_tooltip_text(Some(title));
            let previous = fraction.replace(progress);
            if progress.is_some() && previous.is_none() {
                displayed_fraction.set(progress.unwrap_or_default());
            }
            let was_animating = animating.replace(active);
            if !active {
                displayed_fraction.set(progress.unwrap_or_default());
                if was_animating || previous != progress {
                    ring.queue_draw();
                }
            } else if ring.is_mapped() && !tick_running.replace(true) {
                let fraction = fraction.clone();
                let displayed_fraction = displayed_fraction.clone();
                let animating = animating.clone();
                let tick_running = tick_running.clone();
                let last_frame = last_frame.clone();
                let panel = controls.downgrade();
                ring.add_tick_callback(move |ring, clock| {
                    let Some(controls) = panel.upgrade() else {
                        tick_running.set(false);
                        return glib::ControlFlow::Break;
                    };
                    if !animating.get() || !controls.is_visible() || !ring.is_mapped() {
                        last_frame.set(None);
                        tick_running.set(false);
                        return glib::ControlFlow::Break;
                    }
                    let now = clock.frame_time();
                    let previous = last_frame.replace(Some(now)).unwrap_or(now);
                    let elapsed = ((now - previous).max(0) as f64 / 1_000_000.).min(0.1);
                    if let Some(target) = fraction.get() {
                        let current = displayed_fraction.get();
                        let blend = 1. - (-12. * elapsed).exp();
                        displayed_fraction.set(current + (target - current) * blend);
                    }
                    ring.queue_draw();
                    glib::ControlFlow::Continue
                });
            }
            // In the corner over a playing video the text would run past the bubble; the ring
            // shows the progress.
            label.set_visible(reason.is_some() && !inline);
            if let Some(reason) = reason {
                label.set_text(reason);
            }
            glib::ControlFlow::Continue
        });
        let content = bx(true, 0);
        content.append(&overlay);
        content
    }
    pub(crate) fn save_attachment(self: &Rc<Self>, id: &str, path: &std::path::Path) {
        self.save_attachment_picker(id, Some(path.to_path_buf()));
    }
    fn save_attachment_picker(self: &Rc<Self>, id: &str, path: Option<std::path::PathBuf>) {
        let owner = self.state.borrow().account.clone();
        let peer = self.state.borrow().current().jid.clone();
        let Some(file) = self
            .store
            .message(&owner, &peer, id)
            .and_then(|m| m.attachment)
        else {
            return;
        };
        let chooser = gtk::FileDialog::builder()
            .title("Save Attachment")
            .initial_name(&file.name)
            .modal(true)
            .build();
        let owner = self.state.borrow().account.clone();
        let id = id.to_string();
        let key = file.key();
        let generation = self.generation.get();
        let weak = Rc::downgrade(self);
        let window = self.window.clone();
        glib::MainContext::default().spawn_local(async move {
            let destination = match chooser.save_future(Some(&window)).await {
                Ok(file) => file,
                Err(error) => {
                    if !error.matches(gtk::DialogError::Dismissed) {
                        if let Some(ui) = weak.upgrade() {
                            ui.notice("File selection unavailable");
                        }
                    }
                    return;
                }
            };
            let current =
                |ui: &Ui| ui.generation.get() == generation && ui.state.borrow().account == owner;
            let Some(ui) = weak.upgrade().filter(|ui| current(ui)) else {
                return;
            };
            if ui
                .store
                .message(&owner, &peer, &id)
                .filter(|m| !m.retracted)
                .and_then(|m| m.attachment)
                .is_none_or(|f| f.key() != key)
            {
                return;
            }
            if path.is_none() {
                if let Err(reason) = ui.downloads.borrow_mut().start(&owner, file.clone()) {
                    ui.notice(reason);
                    return;
                }
            }
            drop(ui);
            let path = if let Some(path) = path {
                path
            } else {
                loop {
                    let Some(ui) = weak.upgrade().filter(|ui| current(ui)) else {
                        return;
                    };
                    let status = ui.downloads.borrow().status(&owner, &file);
                    match status {
                        Some(Status::Ready(path)) => break path,
                        Some(Status::Running { .. }) => {}
                        _ => return,
                    }
                    drop(ui);
                    glib::timeout_future(Duration::from_millis(80)).await;
                }
            };
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Some(cancel) = ui.downloads.borrow().token(&owner, &file) else {
                return;
            };
            drop(ui);
            let source = path.clone();
            let expected = file.clone();
            let valid = gio::spawn_blocking(move || {
                crate::downloads::verified_input(&source, &expected, &cancel)
            })
            .await;
            let Some(ui) = weak.upgrade().filter(|ui| {
                ui.state.borrow().account == owner && ui.generation.get() == generation
            }) else {
                return;
            };
            let input = match valid {
                Ok(Ok(input)) => input,
                _ => {
                    ui.downloads.borrow_mut().invalidate(&owner, &file);
                    ui.images.borrow_mut().invalidate(&file);
                    ui.notice("Cached attachment failed verification. Download it again.");
                    return;
                }
            };
            drop(ui);
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if ui.state.borrow().account != owner
                || ui.generation.get() != generation
                || ui
                    .store
                    .message(&owner, &peer, &id)
                    .filter(|m| !m.retracted)
                    .and_then(|m| m.attachment)
                    .is_none_or(|f| f.key() != key)
            {
                return;
            }
            let _hold = ui.window.application().map(|app| app.hold());
            let weak = Rc::downgrade(&ui);
            drop(ui);
            let source = crate::image_loader::input_stream(input);
            let result = match destination
                .replace_future(
                    None,
                    false,
                    gio::FileCreateFlags::PRIVATE | gio::FileCreateFlags::REPLACE_DESTINATION,
                    glib::Priority::DEFAULT,
                )
                .await
            {
                Ok(output) => output
                    .splice_future(
                        &source,
                        gio::OutputStreamSpliceFlags::CLOSE_SOURCE
                            | gio::OutputStreamSpliceFlags::CLOSE_TARGET,
                        glib::Priority::DEFAULT,
                    )
                    .await
                    .map(|_| ()),
                Err(error) => Err(error),
            };
            if let Some(ui) = weak.upgrade().filter(|ui| {
                ui.state.borrow().account == owner && ui.generation.get() == generation
            }) {
                ui.notice(if result.is_ok() {
                    "Attachment saved"
                } else {
                    "Attachment could not be saved"
                });
            }
        });
    }
}

#[cfg(test)]
mod automatic_media_tests {
    use super::*;
    #[test]
    fn joined_room_media_follows_membership_without_rebuilding_rows() {
        let mut chat=crate::model::Chat { group:true, ..Default::default() };
        assert!(!automatic_media_allowed(false,false,false,&chat));
        chat.room_joined=true;
        assert!(automatic_media_allowed(false,false,false,&chat));
        assert!(!automatic_media_allowed(true,false,false,&chat));
        chat.room_joined=false;
        assert!(!automatic_media_allowed(false,false,false,&chat));
        chat.group=false;
        assert!(!automatic_media_allowed(false,false,false,&chat));
        chat.contact=true;
        assert!(automatic_media_allowed(false,false,false,&chat));
        chat.contact=false;
        assert!(automatic_media_allowed(false,true,false,&chat));
    }
    #[test]
    fn encrypted_stranger_media_is_not_automatic() {
        let chat = crate::model::Chat::default();
        assert!(!automatic_media_allowed(false,false,true,&chat));
        assert!(!automatic_media_allowed(false,false,false,&chat));
    }
}

#[cfg(test)]
pub(crate) mod bubble_progressive_tests {
    use super::*;
    use crate::{file_share::Attachment, model::Chat};
    use std::{sync::mpsc, time::Instant};

    const OWNER: &str = "owner@fixture.invalid";
    const PEER: &str = "friend@fixture.invalid";

    /// GTK may only be used from the thread that initialized it, and each test runs on its own
    /// thread: every test body runs on one shared GTK thread instead.
    pub(crate) fn on_gtk_thread(test: fn()) {
        type Job = (fn(), mpsc::Sender<std::thread::Result<()>>);
        static RUNNER: std::sync::OnceLock<std::sync::Mutex<mpsc::Sender<Job>>> = std::sync::OnceLock::new();
        let runner = RUNNER.get_or_init(|| {
            let (jobs, queue) = mpsc::channel::<Job>();
            std::thread::spawn(move || {
                adw::init().unwrap();
                for (test, done) in queue {
                    let _ = done.send(std::panic::catch_unwind(test));
                }
            });
            std::sync::Mutex::new(jobs)
        });
        let (done, result) = mpsc::channel();
        runner.lock().unwrap().send((test, done)).unwrap();
        if let Err(panic) = result.recv().unwrap() {
            std::panic::resume_unwind(panic);
        }
    }

    fn wait(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let context = glib::MainContext::default();
        let end = Instant::now() + limit;
        while Instant::now() < end {
            if done() {
                return true;
            }
            context.iteration(false);
            std::thread::sleep(Duration::from_millis(5));
        }
        done()
    }

    fn fixture(name: &str) -> Rc<Ui> {
        let app = adw::Application::builder()
            .application_id(format!("com.negzero.MonogramDesktop.{name}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.state.borrow_mut().account = OWNER.into();
        ui
    }

    /// A chat with one video message, and that message's bubble.
    fn bubble(ui: &Rc<Ui>, file: Attachment) -> (Message, gtk::Box) {
        let message = Message { id: "clip".into(), attachment: Some(file), ..Default::default() };
        {
            let mut state = ui.state.borrow_mut();
            state.chats.retain(|chat| chat.id != "bubble-chat");
            state.chats.push(Chat { id: "bubble-chat".into(), jid: PEER.into(), messages: vec![message.clone()], ..Default::default() });
            state.active = "bubble-chat".into();
        }
        let content = ui.media_attachment(&message);
        (message, content)
    }

    fn video(wire: &str, bytes: &[u8]) -> Attachment {
        let mut file = Attachment::bare(wire).unwrap();
        file.mime = "video/mp4".into();
        file.size = Some(bytes.len() as u64);
        file.hashes.insert("sha-256".into(), openssl::sha::sha256(bytes).to_vec());
        file
    }

    fn find(root: &gtk::Widget, matches: &dyn Fn(&gtk::Widget) -> bool) -> Option<gtk::Widget> {
        if matches(root) {
            return Some(root.clone());
        }
        let mut child = root.first_child();
        while let Some(widget) = child {
            if let Some(found) = find(&widget, matches) {
                return Some(found);
            }
            child = widget.next_sibling();
        }
        None
    }

    /// The bubble's ▶ and its download (✕) button.
    fn buttons(content: &gtk::Box) -> (gtk::Button, gtk::Button) {
        let tooltip = |text: &'static str| move |widget: &gtk::Widget| widget.is::<gtk::Button>() && widget.tooltip_text().as_deref() == Some(text);
        let play = find(content.upcast_ref(), &tooltip("Play while downloading")).expect("the ▶ button").downcast().unwrap();
        let cancel = find(content.upcast_ref(), &|widget| widget.is::<gtk::Button>() && widget.has_css_class("media-download-action") && widget.tooltip_text().as_deref() == Some("Cancel download"))
            .expect("the download button")
            .downcast()
            .unwrap();
        (play, cancel)
    }

    #[test]
    #[ignore = "needs a display"]
    fn bubble_progressive_play_shows_next_to_cancel_only_while_downloading() {
        on_gtk_thread(|| {
            let ui = fixture("BubbleProgressiveOffer");
            let bytes = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/video-with-aac.mp4")).unwrap();
            // Not downloaded yet.
            let (_, content) = bubble(&ui, video("https://127.0.0.1:9/offer.mp4", &bytes));
            let (play, cancel) = buttons(&content);
            assert!(play.is_visible(), "▶ is offered while the video is not downloaded");
            assert_eq!(play.icon_name().as_deref(), Some("media-playback-start-symbolic"));
            let action = cancel.parent().expect("the button's ring");
            assert_eq!(play.parent(), action.parent(), "▶ sits next to the download button");
            assert_eq!(play.parent().unwrap().downcast::<gtk::Box>().unwrap().orientation(), gtk::Orientation::Horizontal);
            // Downloaded and verified: no ▶.
            let file = video("https://127.0.0.1:9/cached.mp4", &bytes);
            let root = crate::downloads::account_root(OWNER).unwrap();
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(file.key()), &bytes).unwrap();
            ui.downloads.borrow_mut().restore_cached(OWNER, file.clone()).unwrap();
            assert!(wait(Duration::from_secs(10), || matches!(ui.downloads.borrow().status(OWNER, &file), Some(Status::Ready(_)))), "the cached copy is verified");
            let (_, content) = bubble(&ui, file);
            let (play, _) = buttons(&content);
            assert!(!play.is_visible(), "no ▶ for a verified, cached video");
            assert!(!offers_play(&video("https://127.0.0.1:9/a.mp4", &bytes), Some(&Status::Ready(root.clone())), false));
            assert!(!offers_play(&video("https://127.0.0.1:9/a.mp4", &bytes), None, true), "hidden while it plays inline");
            assert!(offers_play(&video("https://127.0.0.1:9/a.mp4", &bytes), Some(&Status::Running { bytes: 1, total: None, reconnecting: false }), false));
            let running = Status::Running { bytes: 1, total: None, reconnecting: false };
            assert!(plays_on_tap(&video("https://127.0.0.1:9/a.mp4", &bytes), Some(&running), false), "a tap plays a downloading video");
            assert!(!plays_on_tap(&video("https://127.0.0.1:9/a.mp4", &bytes), None, false), "▶ before the download starts");
            assert!(!plays_on_tap(&video("https://127.0.0.1:9/a.mp4", &bytes), Some(&running), true), "not while it plays inline");
        });
    }

    #[test]
    #[ignore = "needs a display"]
    fn bubble_progressive_cancel_while_inline_stops_playback_and_the_download() {
        on_gtk_thread(|| {
            let ui = fixture("BubbleProgressiveCancel");
            // A local server that never answers keeps the download running.
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = server.local_addr().unwrap().port();
            let file = video(&format!("https://127.0.0.1:{port}/clip.mp4"), b"not downloaded");
            let (message, content) = bubble(&ui, file.clone());
            let (play, cancel) = buttons(&content);
            play.emit_clicked();
            assert!(ui.progressive.is_inline(&message.id), "▶ starts inline playback");
            assert!(!play.is_visible(), "▶ hides while it plays inline");
            assert!(matches!(ui.downloads.borrow().status(OWNER, &file), Some(Status::Running { .. })), "the download started");
            cancel.emit_clicked();
            assert!(!ui.progressive.is_inline(&message.id), "✕ stops inline playback");
            assert!(matches!(ui.downloads.borrow().status(OWNER, &file), Some(Status::Cancelled)), "✕ still cancels the download");
            drop(server);
        });
    }

    #[test]
    #[ignore = "needs a display"]
    fn bubble_progressive_tap_plays_a_downloading_video() {
        on_gtk_thread(|| {
            let ui = fixture("BubbleProgressiveTap");
            // Use the download module's explicit test-only trust root: production correctly
            // rejects IP-literal loopback URLs as unsafe attachment addresses.
            let bytes = vec![0; 100_000];
            let (port, pem) = throttled_server(bytes.clone(), 1, false);
            let previous = crate::downloads::TEST_ROOT.lock().unwrap().replace(pem);
            let file = video(&format!("https://localhost:{port}/auto.mp4"), &bytes);
            ui.downloads.borrow_mut().start(OWNER, file.clone()).unwrap();
            let (message, content) = bubble(&ui, file.clone());
            // In the chat's own scroller, so the bubble is in the chat's viewport.
            ui.scroll.set_child(Some(&content));
            let window = ui.window.clone();
            window.present();
            wait(Duration::from_millis(300), || false);
            let (play, _) = buttons(&content);
            assert!(!play.is_visible(), "no separate ▶ while it downloads");
            let stage = find(content.upcast_ref(), &|widget| widget.has_css_class("media-download")).expect("the bubble's stage");
            assert_eq!(stage.cursor().and_then(|cursor| cursor.name()).as_deref(), Some("pointer"));
            let tap = stage.observe_controllers().into_iter().flatten().find_map(|controller| controller.downcast::<gtk::GestureClick>().ok()).expect("the tap gesture");
            tap.emit_by_name::<()>("released", &[&1i32, &10f64, &10f64]);
            assert!(ui.progressive.is_inline(&message.id), "the tap starts inline playback");
            assert!(matches!(ui.downloads.borrow().status(OWNER, &file), Some(Status::Running { .. })), "the download goes on");
            wait(Duration::from_millis(300), || false);
            assert!(stage.cursor().is_none(), "no pointer while it plays inline");
            window.close();
            *crate::downloads::TEST_ROOT.lock().unwrap() = previous;
        });
    }

    /// A local HTTPS server sending `bytes` at `rate` bytes a second. Returns its port.
    fn throttled_server(bytes: Vec<u8>, rate: usize, ranges: bool) -> (u16, Vec<u8>) {
        use openssl::{asn1::Asn1Time, bn::BigNum, hash::MessageDigest, pkey::PKey, rsa::Rsa, ssl::{SslAcceptor, SslMethod}, x509::{X509, X509NameBuilder, extension::{BasicConstraints, SubjectAlternativeName}}};
        use std::io::{Read, Write};
        let key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
        let mut name = X509NameBuilder::new().unwrap();
        name.append_entry_by_text("CN", "localhost").unwrap();
        let name = name.build();
        let mut cert = X509::builder().unwrap();
        cert.set_version(2).unwrap();
        cert.set_serial_number(&BigNum::from_u32(1).unwrap().to_asn1_integer().unwrap()).unwrap();
        cert.set_subject_name(&name).unwrap();
        cert.set_issuer_name(&name).unwrap();
        cert.set_pubkey(&key).unwrap();
        cert.set_not_before(&Asn1Time::days_from_now(0).unwrap()).unwrap();
        cert.set_not_after(&Asn1Time::days_from_now(1).unwrap()).unwrap();
        cert.append_extension(BasicConstraints::new().critical().ca().build().unwrap()).unwrap();
        let san = SubjectAlternativeName::new().dns("localhost").build(&cert.x509v3_context(None, None)).unwrap();
        cert.append_extension(san).unwrap();
        cert.sign(&key, MessageDigest::sha256()).unwrap();
        let cert = cert.build();
        let mut acceptor = SslAcceptor::mozilla_intermediate(SslMethod::tls()).unwrap();
        acceptor.set_certificate(&cert).unwrap();
        acceptor.set_private_key(&key).unwrap();
        let acceptor = acceptor.build();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let (acceptor, bytes) = (acceptor.clone(), bytes.clone());
                std::thread::spawn(move || {
                    let Ok(mut socket) = acceptor.accept(socket) else { return };
                    let mut header = Vec::new();
                    let mut byte = [0];
                    while !header.ends_with(b"\r\n\r\n") {
                        if socket.read(&mut byte).ok() != Some(1) {
                            return;
                        }
                        header.push(byte[0]);
                    }
                    let header = String::from_utf8_lossy(&header).to_ascii_lowercase();
                    eprintln!("sample server: {}", header.lines().filter(|l| l.starts_with("get ") || l.starts_with("range")).collect::<Vec<_>>().join(" | "));
                    let start = header.lines().find_map(|l| l.strip_prefix("range: bytes=")).and_then(|r| r.trim().trim_end_matches('-').parse::<usize>().ok()).filter(|_| ranges);
                    let body = match start {
                        Some(start) => {
                            let _ = write!(socket, "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{}/{}\r\nConnection: close\r\n\r\n", bytes.len() - start, bytes.len() - 1, bytes.len());
                            &bytes[start..]
                        }
                        None => {
                            let _ = write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len());
                            &bytes[..]
                        }
                    };
                    let chunk = (rate / 20).max(1);
                    for part in body.chunks(chunk) {
                        if socket.write_all(part).is_err() {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                });
            }
        });
        (port, cert.to_pem().unwrap())
    }

    /// Not a check: a real bubble for `MONOGRAM_SAMPLE_VIDEO`, downloaded from a local server at
    /// `MONOGRAM_SAMPLE_RATE` bytes a second; presses its ▶ and writes the window to
    /// `MONOGRAM_SAMPLE_OUT/bubble-<seconds>.png` every 2 s while it downloads.
    #[test]
    #[ignore = "needs a display and a sample video"]
    fn bubble_progressive_sample_screenshots() {
        on_gtk_thread(|| {
            let Ok(source) = std::env::var("MONOGRAM_SAMPLE_VIDEO") else {
                eprintln!("skipped: set MONOGRAM_SAMPLE_VIDEO and MONOGRAM_SAMPLE_OUT");
                return;
            };
            let source = std::path::PathBuf::from(source);
            let out = std::path::PathBuf::from(std::env::var("MONOGRAM_SAMPLE_OUT").unwrap());
            let rate: usize = std::env::var("MONOGRAM_SAMPLE_RATE").ok().and_then(|r| r.parse().ok()).unwrap_or(200_000);
            let extension = source.extension().and_then(|e| e.to_str()).unwrap_or("mp4").to_ascii_lowercase();
            let seconds: u32 = std::env::var("MONOGRAM_SAMPLE_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(16);
            let bytes = std::fs::read(&source).unwrap();
            let (port, pem) = throttled_server(bytes.clone(), rate, std::env::var_os("MONOGRAM_SAMPLE_NO_RANGE").is_none());
            *crate::downloads::TEST_ROOT.lock().unwrap() = Some(pem);
            let ui = fixture("BubbleProgressiveSample");
            let mut file = video(&format!("https://localhost:{port}/sample.{extension}"), &bytes);
            file.mime = match extension.as_str() {
                "webm" => "video/webm",
                "mkv" => "video/x-matroska",
                "mov" => "video/quicktime",
                _ => "video/mp4",
            }
            .into();
            let (message, content) = bubble(&ui, file.clone());
            // In the app's own chat timeline, so the bubble is in the chat's viewport.
            ui.scroll.set_child(Some(&content));
            let window = ui.window.clone();
            window.set_default_size(900, 640);
            window.present();
            wait(Duration::from_millis(500), || false);
            let (play, _) = buttons(&content);
            assert!(play.is_visible(), "▶ is offered");
            play.emit_clicked();
            let renderer = window.native().unwrap().renderer().unwrap();
            for second in (2..=seconds).step_by(2) {
                wait(Duration::from_secs(2), || false);
                let status = match ui.downloads.borrow().status(OWNER, &file) {
                    Some(Status::Running { bytes, total, .. }) => format!("running {bytes} of {total:?}"),
                    Some(Status::Ready(_)) => "ready".into(),
                    other => format!("{:?}", other.map(|s| std::mem::discriminant(&s))),
                };
                let player = ui.progressive.player();
                eprintln!(
                    "sample {second} s: inline={} download={status} position={:?} ms fallback={:?} verified={:?}",
                    ui.progressive.is_inline(&message.id),
                    player.as_ref().map(|p| p.position_ms()),
                    player.as_ref().and_then(|p| p.fallback()),
                    ui.images.borrow().videos.iter().map(|(_, v)| (v.media.is_playing(), v.media.is_muted(), v.media.timestamp() / 1000)).collect::<Vec<_>>()
                );
                let shown = gtk::WidgetPaintable::new(Some(&window));
                let snapshot = gtk::Snapshot::new();
                shown.snapshot(&snapshot, f64::from(window.width()), f64::from(window.height()));
                if let Some(node) = snapshot.to_node() {
                    renderer.render_texture(&node, None).save_to_png(out.join(format!("bubble-{second:02}.png"))).unwrap();
                }
            }
            window.close();
            *crate::downloads::TEST_ROOT.lock().unwrap() = None;
        });
    }

}

/// A downloaded video while previews are off: no player is ever built for it, so it offers to
/// open in the other app instead of waiting for a preview that will not come.
fn ready_without_preview() -> (&'static str, String) {
    ("Open in App", "Downloaded".into())
}

#[cfg(test)]
mod no_preview_tests {
    use super::*;
    #[test]
    fn a_downloaded_video_without_previews_offers_an_action_not_a_wait() {
        let (title, subtitle) = ready_without_preview();
        assert_eq!(title, "Open in App");
        assert!(!title.is_empty(), "an empty title would hide the only way to open it");
        assert!(!subtitle.contains("Preparing") && !subtitle.contains('…'), "nothing that reads as loading");
    }
}
