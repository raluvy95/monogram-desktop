// SPDX-License-Identifier: GPL-3.0-or-later
//! The download card: a photo, GIF or video that is *not* shown as a preview is a plain file row
//! (type icon, name, size) with one round download button on the right.
//!
//! A message gets the card when any of these holds:
//!   * automatic download is off (or not allowed for this chat or this file),
//!   * "open in apps" is on, because a preview would be pointless and a tap must never launch
//!     another program by accident (a tap on a GIF used to open it in an app straight away),
//!   * the file is bigger than the configured automatic-download limit.
//!
//! The card never reacts to a tap on its body; only the button acts. [`DownloadCard`] holds the
//! rules as pure functions so they are tested without a display, and [`Ui::download_card`]
//! (below) only turns them into widgets.
use crate::{downloads::Status, model::Message, ui::Ui, widgets::*};
use adw::prelude::*;
use gtk::glib;
use std::{rc::Rc, time::Duration};

/// Why a file is offered as a card instead of a preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    AutoDownloadOff,
    OpenInApps,
    OverLimit,
}

/// What the round button looks like and does for one download status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Download,
    Retry,
    Cancel,
    /// Only with "open in apps": the person asks for it with this button, nothing else does.
    OpenInApp,
    /// No button: the card has given way to the preview.
    None,
}

impl Action {
    pub fn icon(self) -> &'static str {
        match self {
            Self::Download => "folder-download-symbolic",
            Self::Retry => "view-refresh-symbolic",
            Self::Cancel => "process-stop-symbolic",
            Self::OpenInApp => "document-open-symbolic",
            Self::None => "",
        }
    }
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Download => "Download",
            Self::Retry => "Retry download",
            Self::Cancel => "Cancel download",
            Self::OpenInApp => "Open in app",
            Self::None => "",
        }
    }
}

/// The three settings that decide whether media is a card. `auto_download` is already combined
/// with the per-chat and per-file checks (stranger chats, `manual` files).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DownloadCard {
    pub auto_download: bool,
    pub open_in_apps: bool,
    /// Largest automatic download in bytes.
    pub limit: u64,
}

impl DownloadCard {
    pub fn new(auto_download: bool, open_in_apps: bool, limit: u64) -> Self {
        Self { auto_download, open_in_apps, limit }
    }

    /// Why this file is a card, or `None` when it shows as a preview. An unknown size is not
    /// counted as too big; a download that turns out too big reports `Status::Deferred`.
    pub fn reason(&self, size: Option<u64>, status: Option<&Status>) -> Option<Reason> {
        if self.open_in_apps {
            Some(Reason::OpenInApps)
        } else if !self.auto_download {
            Some(Reason::AutoDownloadOff)
        } else if size.is_some_and(|size| size > self.limit) || matches!(status, Some(Status::Deferred { .. })) {
            Some(Reason::OverLimit)
        } else {
            None
        }
    }

    /// Whether the card is shown for a file in this state. Once a card-only file has been
    /// downloaded the card gives way to the preview, except with "open in apps", which has no
    /// preview.
    pub fn visible(&self, size: Option<u64>, status: Option<&Status>) -> bool {
        self.reason(size, status).is_some() && !self.yields_to_preview(size, status)
    }

    /// A downloaded file whose card is only there because of auto-download or its size: the
    /// person asked for it, so show it.
    pub fn yields_to_preview(&self, size: Option<u64>, status: Option<&Status>) -> bool {
        matches!(status, Some(Status::Ready(path)) if path.is_file()) && !self.open_in_apps && self.reason(size, status).is_some()
    }

    /// The button for a status. Nothing but this button starts a download or opens an app.
    pub fn action(&self, status: Option<&Status>) -> Action {
        match status {
            Some(Status::Running { .. }) => Action::Cancel,
            Some(Status::Ready(path)) if path.is_file() => {
                if self.open_in_apps { Action::OpenInApp } else { Action::None }
            }
            Some(Status::Failed(_)) => Action::Retry,
            // A manual download ignores the limit, so a deferred file can be fetched by hand.
            Some(Status::Deferred { .. } | Status::Cancelled | Status::Ready(_)) | None => Action::Download,
        }
    }

    /// The line under the name: the size, or the progress while downloading.
    pub fn detail(size: Option<u64>, status: Option<&Status>) -> String {
        let size_text = |n: u64| glib::format_size(n).to_string();
        match status {
            Some(Status::Running { bytes, total, reconnecting }) => {
                let mut text = match total.or(size) {
                    Some(total) => format!("{} of {}", size_text(*bytes), size_text(total)),
                    None => format!("{} downloaded", size_text(*bytes)),
                };
                if *reconnecting {
                    text.push_str(" · Reconnecting…");
                }
                text
            }
            Some(Status::Failed(reason)) => (*reason).into(),
            Some(Status::Cancelled) | Some(Status::Deferred { .. }) | Some(Status::Ready(_)) | None => size.map(size_text).unwrap_or_default(),
        }
    }
}

impl Ui {
    /// The settings that apply to `message`'s attachment, or `None` when it needs no card.
    pub(crate) fn download_card_policy(&self, message: &Message) -> Option<DownloadCard> {
        let file = message.attachment.as_ref()?;
        if !file.media_candidate() || file.sticker {
            return None;
        }
        let auto = self.auto_download_enabled.get()
            && !file.manual
            && crate::attachment_ui::automatic_media_allowed(self.smoke, message.own, message.encrypted, self.state.borrow().current());
        let open = crate::media::opens_externally(&self.store.pref(crate::media::OPEN_EXTERNALLY, "false"));
        let card = DownloadCard::new(auto, open, self.auto_download_limit.get());
        let status = self.downloads.borrow().status(&self.state.borrow().account, file);
        card.visible(file.size, status.as_ref()).then_some(card)
    }

    /// The card row. When a download finishes and the card yields, the row is replaced by the
    /// normal media bubble.
    pub(crate) fn download_card(self: &Rc<Self>, message: &Message, card: DownloadCard) -> gtk::Box {
        let file = message.attachment.as_ref().unwrap().clone();
        let owner = self.state.borrow().account.clone();
        let id = message.id.clone();
        let host = bx(true, 0);
        let row = bx(false, 10);
        row.add_css_class("document-attachment");
        row.add_css_class("download-card");
        let icon = gtk::Image::from_icon_name(if file.video_candidate() { "video-x-generic-symbolic" } else { "image-x-generic-symbolic" });
        icon.set_pixel_size(32);
        row.append(&icon);
        let words = bx(true, 2);
        words.set_hexpand(true);
        words.set_valign(gtk::Align::Center);
        let name = text(&file.name, "heading");
        name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        name.set_max_width_chars(30);
        words.append(&name);
        let info = text(&DownloadCard::detail(file.size, None), "caption dim-label");
        info.set_ellipsize(gtk::pango::EllipsizeMode::End);
        info.set_max_width_chars(30);
        words.append(&info);
        row.append(&words);
        let button = gtk::Button::from_icon_name(Action::Download.icon());
        button.add_css_class("circular");
        button.set_valign(gtk::Align::Center);
        button.set_tooltip_text(Some(Action::Download.tooltip()));
        row.append(&button);
        host.append(&row);
        let progress = gtk::ProgressBar::new();
        progress.set_visible(false);
        host.append(&progress);

        let (weak, account, source) = (Rc::downgrade(self), owner.clone(), file.clone());
        button.connect_clicked(move |_| {
            let Some(ui) = weak.upgrade().filter(|ui| ui.state.borrow().account == account) else { return };
            let status = ui.downloads.borrow().status(&account, &source);
            match card.action(status.as_ref()) {
                Action::Cancel => ui.downloads.borrow_mut().cancel(&account, &source),
                Action::OpenInApp => ui.open_in_app(&id),
                Action::Download | Action::Retry => {
                    if let Err(reason) = ui.downloads.borrow_mut().start(&account, source.clone()) {
                        ui.notice(reason);
                    }
                }
                Action::None => {}
            }
        });

        let (weak, message) = (Rc::downgrade(self), message.clone());
        let (button, info, progress, row, host_weak) = (button.downgrade(), info.downgrade(), progress.downgrade(), row.downgrade(), host.downgrade());
        glib::timeout_add_local(Duration::from_millis(150), move || {
            let (Some(ui), Some(button), Some(info), Some(progress), Some(row), Some(host)) =
                (weak.upgrade(), button.upgrade(), info.upgrade(), progress.upgrade(), row.upgrade(), host_weak.upgrade())
            else {
                return glib::ControlFlow::Break;
            };
            if ui.state.borrow().account != owner {
                return glib::ControlFlow::Break;
            }
            let file = message.attachment.as_ref().unwrap();
            let status = ui.downloads.borrow().status(&owner, file);
            if card.yields_to_preview(file.size, status.as_ref()) {
                host.remove(&row);
                host.remove(&progress);
                host.append(&ui.media_attachment(&message));
                return glib::ControlFlow::Break;
            }
            let action = card.action(status.as_ref());
            button.set_icon_name(action.icon());
            button.set_tooltip_text(Some(action.tooltip()));
            button.set_visible(action != Action::None);
            if let Some(Status::Running { bytes, total, .. }) = &status {
                match total.filter(|n| *n > 0) {
                    Some(total) => progress.set_fraction((*bytes as f64 / total as f64).clamp(0., 1.)),
                    None => progress.pulse(),
                }
            }
            progress.set_visible(matches!(status, Some(Status::Running { .. })));
            info.set_text(&DownloadCard::detail(file.size, status.as_ref()));
            glib::ControlFlow::Continue
        });
        host
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const MB: u64 = 1024 * 1024;
    const LIMIT: u64 = 15 * MB;

    fn running() -> Status {
        Status::Running { bytes: 1, total: Some(10), reconnecting: false }
    }
    /// A real file, because a `Ready` status whose file vanished counts as not downloaded.
    fn ready() -> (Status, PathBuf) {
        let path = std::env::temp_dir().join(format!("monogram-card-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::write(&path, b"x").unwrap();
        (Status::Ready(path.clone()), path)
    }
    fn deferred() -> Status {
        Status::Deferred { reason: "too big", total: None }
    }

    #[test]
    fn a_small_file_with_everything_on_the_default_way_is_a_preview() {
        let card = DownloadCard::new(true, false, LIMIT);
        assert_eq!(card.reason(Some(MB), None), None);
        assert!(!card.visible(Some(MB), None));
        assert!(!card.visible(None, None), "an unknown size is not too big");
        assert!(!card.visible(Some(LIMIT), None), "exactly at the limit still downloads");
    }

    #[test]
    fn auto_download_off_gives_the_card_whatever_the_size() {
        let card = DownloadCard::new(false, false, LIMIT);
        for size in [None, Some(0), Some(1), Some(LIMIT * 10)] {
            assert_eq!(card.reason(size, None), Some(Reason::AutoDownloadOff));
            assert!(card.visible(size, None));
        }
    }

    #[test]
    fn open_in_apps_gives_the_card_even_for_tiny_files_and_with_auto_download_on() {
        let card = DownloadCard::new(true, true, LIMIT);
        assert_eq!(card.reason(Some(1), None), Some(Reason::OpenInApps));
        assert!(card.visible(Some(1), None));
        // It wins over the other reasons, so the person is told the real cause.
        assert_eq!(DownloadCard::new(false, true, LIMIT).reason(Some(LIMIT * 2), None), Some(Reason::OpenInApps));
    }

    #[test]
    fn exceeding_the_limit_gives_the_card_only_when_strictly_larger() {
        let card = DownloadCard::new(true, false, LIMIT);
        assert_eq!(card.reason(Some(LIMIT + 1), None), Some(Reason::OverLimit));
        assert_eq!(card.reason(Some(LIMIT), None), None);
        assert_eq!(card.reason(Some(LIMIT - 1), None), None);
        let tiny = DownloadCard::new(true, false, 1);
        assert_eq!(tiny.reason(Some(2), None), Some(Reason::OverLimit));
        // A limit of zero means nothing downloads by itself.
        assert_eq!(DownloadCard::new(true, false, 0).reason(Some(1), None), Some(Reason::OverLimit));
    }

    #[test]
    fn a_download_deferred_for_size_is_an_over_limit_card_even_without_a_known_size() {
        let card = DownloadCard::new(true, false, LIMIT);
        assert_eq!(card.reason(None, Some(&deferred())), Some(Reason::OverLimit));
        assert!(card.visible(None, Some(&deferred())));
        assert_eq!(card.action(Some(&deferred())), Action::Download, "it can still be fetched by hand");
    }

    #[test]
    fn the_button_follows_the_download_status() {
        let card = DownloadCard::new(false, false, LIMIT);
        assert_eq!(card.action(None), Action::Download);
        assert_eq!(card.action(Some(&Status::Cancelled)), Action::Download);
        assert_eq!(card.action(Some(&running())), Action::Cancel);
        assert_eq!(card.action(Some(&Status::Failed("nope"))), Action::Retry);
        assert_eq!(card.action(Some(&Status::Ready(PathBuf::from("/definitely/not/here")))), Action::Download, "a vanished file is downloaded again");
    }

    #[test]
    fn downloading_by_hand_swaps_the_card_for_the_preview_unless_open_in_apps_is_on() {
        let (done, path) = ready();
        for (auto, size) in [(false, Some(MB)), (true, Some(LIMIT + 1))] {
            let card = DownloadCard::new(auto, false, LIMIT);
            assert!(card.visible(size, None));
            assert!(card.yields_to_preview(size, Some(&done)));
            assert!(!card.visible(size, Some(&done)));
            assert_eq!(card.action(Some(&done)), Action::None);
            assert!(card.visible(size, Some(&running())), "a running download keeps the card until it is ready");
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn with_open_in_apps_the_card_stays_and_opens_only_through_its_button() {
        let (done, path) = ready();
        let card = DownloadCard::new(true, true, LIMIT);
        assert!(card.visible(Some(MB), Some(&done)), "the card stays after the download");
        assert!(!card.yields_to_preview(Some(MB), Some(&done)));
        assert_eq!(card.action(Some(&done)), Action::OpenInApp);
        // Until then nothing may open an app: the button downloads or cancels.
        for status in [None, Some(running()), Some(Status::Cancelled), Some(deferred()), Some(Status::Failed("x"))] {
            assert_ne!(card.action(status.as_ref()), Action::OpenInApp, "{status:?}");
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn no_state_combination_opens_an_app_unless_open_in_apps_is_on_and_the_file_is_downloaded() {
        let (done, path) = ready();
        let statuses = [None, Some(running()), Some(Status::Cancelled), Some(deferred()), Some(Status::Failed("x")), Some(done)];
        for auto in [false, true] {
            for open in [false, true] {
                for size in [None, Some(1), Some(LIMIT + 1)] {
                    for status in &statuses {
                        let card = DownloadCard::new(auto, open, LIMIT);
                        let opens = card.action(status.as_ref()) == Action::OpenInApp;
                        let downloaded = matches!(status, Some(Status::Ready(_)));
                        assert_eq!(opens, open && downloaded, "auto={auto} open={open} size={size:?} status={status:?}");
                        if card.reason(size, status.as_ref()).is_none() {
                            assert!(!card.visible(size, status.as_ref()));
                        }
                    }
                }
            }
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn the_card_is_enforced_in_every_combination_of_the_three_conditions() {
        // (auto, open_in_apps, size) -> is a card
        let cases = [
            (true, false, 1, false),
            (true, false, LIMIT + 1, true),
            (false, false, 1, true),
            (false, false, LIMIT + 1, true),
            (true, true, 1, true),
            (true, true, LIMIT + 1, true),
            (false, true, 1, true),
            (false, true, LIMIT + 1, true),
        ];
        for (auto, open, size, expected) in cases {
            assert_eq!(DownloadCard::new(auto, open, LIMIT).visible(Some(size), None), expected, "auto={auto} open={open} size={size}");
        }
    }

    #[test]
    fn the_buttons_have_an_icon_and_a_tooltip_except_when_there_is_no_button() {
        for action in [Action::Download, Action::Retry, Action::Cancel, Action::OpenInApp] {
            assert!(action.icon().ends_with("-symbolic") && !action.tooltip().is_empty(), "{action:?}");
        }
        assert!(Action::None.icon().is_empty() && Action::None.tooltip().is_empty());
        assert_eq!(Action::Download.icon(), "folder-download-symbolic");
    }

    #[test]
    fn the_detail_line_shows_the_size_then_the_progress_then_the_failure() {
        assert_eq!(DownloadCard::detail(None, None), "");
        assert_eq!(DownloadCard::detail(Some(2 * MB), None), glib::format_size(2 * MB).to_string());
        let progress = DownloadCard::detail(Some(2 * MB), Some(&Status::Running { bytes: MB, total: Some(2 * MB), reconnecting: false }));
        assert_eq!(progress, format!("{} of {}", glib::format_size(MB), glib::format_size(2 * MB)));
        assert!(DownloadCard::detail(None, Some(&Status::Running { bytes: MB, total: None, reconnecting: true })).ends_with("Reconnecting…"));
        assert_eq!(DownloadCard::detail(Some(1), Some(&Status::Failed("Download interrupted"))), "Download interrupted");
    }

    #[test]
    fn the_card_never_gives_way_before_the_file_is_really_on_disk() {
        let (done, path) = ready();
        let gone = Status::Ready(PathBuf::from("/definitely/not/here"));
        for (auto, size) in [(false, Some(1)), (true, Some(LIMIT + 1))] {
            let card = DownloadCard::new(auto, false, LIMIT);
            for status in [None, Some(running()), Some(Status::Cancelled), Some(deferred()), Some(Status::Failed("x")), Some(gone.clone())] {
                assert!(!card.yields_to_preview(size, status.as_ref()), "{status:?}");
                assert!(card.visible(size, status.as_ref()), "{status:?}");
            }
            assert!(card.yields_to_preview(size, Some(&done)));
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_file_that_would_preview_never_turns_into_a_card_by_changing_status() {
        // Plain auto-download of a small file: the card must not flash up while it downloads,
        // fails or is cancelled (the preview bubble has its own controls for those).
        let card = DownloadCard::new(true, false, LIMIT);
        for status in [None, Some(running()), Some(Status::Cancelled), Some(Status::Failed("x"))] {
            assert!(!card.visible(Some(MB), status.as_ref()), "{status:?}");
        }
    }

    #[test]
    fn huge_and_zero_values_do_not_overflow_or_panic() {
        let card = DownloadCard::new(true, false, u64::MAX);
        assert_eq!(card.reason(Some(u64::MAX), None), None, "at the limit is allowed");
        assert_eq!(DownloadCard::new(true, false, u64::MAX - 1).reason(Some(u64::MAX), None), Some(Reason::OverLimit));
        assert_eq!(DownloadCard::new(false, false, 0).reason(Some(0), None), Some(Reason::AutoDownloadOff));
        let text = DownloadCard::detail(Some(u64::MAX), Some(&Status::Running { bytes: u64::MAX, total: Some(0), reconnecting: false }));
        assert!(text.contains(" of "));
    }

    #[test]
    fn the_action_depends_on_the_status_and_open_in_apps_only() {
        // Size, limit and auto-download must not change what the button does.
        let statuses = [None, Some(running()), Some(Status::Cancelled), Some(deferred()), Some(Status::Failed("x"))];
        for open in [false, true] {
            for status in &statuses {
                let baseline = DownloadCard::new(true, open, LIMIT).action(status.as_ref());
                for (auto, limit) in [(false, 0), (false, LIMIT), (true, 1), (true, u64::MAX)] {
                    assert_eq!(DownloadCard::new(auto, open, limit).action(status.as_ref()), baseline);
                }
            }
        }
    }

    #[test]
    fn every_status_has_a_button_or_hands_over_to_the_preview() {
        let (done, path) = ready();
        for open in [false, true] {
            let card = DownloadCard::new(false, open, LIMIT);
            for status in [None, Some(running()), Some(Status::Cancelled), Some(deferred()), Some(Status::Failed("x")), Some(done.clone())] {
                let action = card.action(status.as_ref());
                let visible = card.visible(Some(1), status.as_ref());
                // No button only when the card is gone; a visible card always has a button.
                assert_eq!(action == Action::None, !visible, "open={open} {status:?}");
            }
        }
        let _ = std::fs::remove_file(path);
    }

    fn find_class(root: &gtk::Widget, class: &str) -> Option<gtk::Widget> {
        if root.has_css_class(class) {
            return Some(root.clone());
        }
        let mut child = root.first_child();
        while let Some(widget) = child {
            if let Some(found) = find_class(&widget, class) {
                return Some(found);
            }
            child = widget.next_sibling();
        }
        None
    }

    /// The real rows: which settings turn a message into a card, what a tap on it does, and that
    /// downloading by hand hands the row over to the preview.
    #[gtk::test]
    #[ignore = "requires private GTK display (tools/headless-gtk-test.sh)"]
    fn the_message_row_is_a_card_exactly_under_the_three_conditions() {
        use crate::model::*;
        let app = adw::Application::builder().application_id("com.negzero.MonogramDownloadCardFixture").flags(gtk::gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, false);
        let (owner, peer) = ("alice@example.invalid", "bob@example.invalid");
        ui.store.save_account(&Account { jid: owner.into(), host: String::new(), port: 5222, direct_tls: false }).unwrap();
        let attachment = |name: &str, mime: &str, size: u64, sticker: bool| crate::file_share::Attachment {
            wire_url: format!("https://example.invalid/{name}"), name: name.into(), mime: mime.into(), size: Some(size),
            width: None, height: None, hashes: Default::default(), manual: false, sticker, voice: false,
        };
        let message = |file: crate::file_share::Attachment| Message { id: "m1".into(), sender: owner.into(), own: true, timestamp: "2026-11-15T10:00:00Z".into(), attachment: Some(file), ..Default::default() };
        let state = State::live(owner, vec![Chat { id: "friend".into(), jid: peer.into(), name: "Friend".into(), ..Default::default() }]);
        ui.store.save(&state).unwrap();
        ui.activate_state(state);
        let limit = 15 * MB;
        let set = |auto: bool, open: bool| {
            ui.auto_download_enabled.set(auto);
            ui.auto_download_limit.set(limit);
            ui.store.set_pref(crate::media::OPEN_EXTERNALLY, if open { "true" } else { "false" }).unwrap();
        };
        let gif = |size| message(attachment("funny.gif", "image/gif", size, false));
        // Only the build's own `preview` feature can force "open in apps" on, so skip the
        // "off" rows when this build always opens externally.
        let can_be_off = !crate::media::opens_externally("false");
        let cases = [
            (true, false, 1, false),
            (true, false, limit + 1, true),
            (false, false, 1, true),
            (true, true, 1, true),
            (false, true, limit + 1, true),
        ];
        for (auto, open, size, card) in cases {
            if !open && !can_be_off {
                continue;
            }
            set(auto, open);
            let m = gif(size);
            assert_eq!(ui.download_card_policy(&m).is_some(), card, "auto={auto} open={open} size={size}");
            let row = ui.attachment_content(&m);
            assert_eq!(find_class(row.upcast_ref(), "download-card").is_some(), card, "auto={auto} open={open} size={size}");
        }
        // Stickers, audio, plain documents and videos over the limit.
        set(false, false);
        if can_be_off {
            assert!(ui.download_card_policy(&message(attachment("s.webp", "image/webp", 1, true))).is_none(), "stickers keep their own behaviour");
            assert!(ui.download_card_policy(&message(attachment("a.pdf", "application/pdf", 1, false))).is_none(), "documents have their own row");
            assert!(ui.download_card_policy(&message(attachment("v.mp4", "video/mp4", 1, false))).is_some(), "videos get the card");
            let mut manual = attachment("p.png", "image/png", 1, false);
            manual.manual = true;
            set(true, false);
            assert!(ui.download_card_policy(&message(manual)).is_some(), "a manually fetched file is never automatic");
        }
        // A tap on the card body does nothing: no download starts and nothing opens.
        set(false, can_be_off.then_some(false).unwrap_or(true));
        let mut m = gif(1);
        m.attachment.as_mut().unwrap().name = format!("{}.gif", "very-long-filename-".repeat(20));
        let row = ui.attachment_content(&m);
        let file = m.attachment.clone().unwrap();
        let card = find_class(row.upcast_ref(), "download-card").expect("card row");
        // The compact media card needs an inset and a clear lane for the timestamp.
        // Removing the card padding must fail this even when its filename is very long.
        let css = gtk::CssProvider::new();
        css.load_from_path(crate::widgets::asset("style.css"));
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(), &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let bubble = crate::components::MessageBubble::new(crate::components::BubbleKind::Media);
        let meta = bx(false, 4);
        meta.add_css_class("message-meta");
        meta.append(&text("15:09", ""));
        bubble.append(&crate::components::overlay_meta(&row, &meta));
        for width in [260, 380] {
            let height = bubble.measure(gtk::Orientation::Vertical, width).1;
            bubble.allocate(width, height, -1, None);
            let icon = card.first_child().unwrap();
            let button = card.last_child().unwrap();
            let icon_bounds = icon.compute_bounds(&bubble).unwrap();
            let button_bounds = button.compute_bounds(&bubble).unwrap();
            let meta_bounds = meta.compute_bounds(&bubble).unwrap();
            assert!(
                button_bounds.y() + button_bounds.height() <= meta_bounds.y(),
                "download button overlaps the timestamp at width {width}: {button_bounds:?} / {meta_bounds:?}",
            );
            assert!(icon_bounds.x() >= 8., "attachment icon touches the bubble edge");
            assert!(
                button_bounds.x() + button_bounds.width() <= bubble.width() as f32 - 8.,
                "download button touches the bubble edge",
            );
        }
        let mut gestures = 0;
        gestures += card.observe_controllers().into_iter().filter(|c| c.as_ref().is_ok_and(|c| c.is::<gtk::GestureClick>())).count();
        assert_eq!(gestures, 0, "the card body has no click handler of its own");
        assert!(ui.downloads.borrow().status(owner, &file).is_none(), "nothing started by itself");
        // Downloaded by hand: with "open in apps" off the row becomes the preview.
        if can_be_off {
            let path = std::env::temp_dir().join(format!("monogram-card-row-{}.gif", std::process::id()));
            std::fs::write(&path, b"GIF89a").unwrap();
            ui.downloads.borrow_mut().insert_ready(owner, &file, path.clone());
            let ctx = gtk::glib::MainContext::default();
            let end = std::time::Instant::now() + Duration::from_secs(3);
            while find_class(row.upcast_ref(), "download-card").is_some() && std::time::Instant::now() < end {
                ctx.iteration(false);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(find_class(row.upcast_ref(), "download-card").is_none(), "the card hands over to the preview once downloaded");
            let _ = std::fs::remove_file(path);
        }
    }
}
