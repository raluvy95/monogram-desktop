use crate::{
    folders::FolderBar,
    model::*,
    protocol::{BackendEvent, Command, Envelope, Session},
    storage::Store,
    widgets::*,
};
use adw::prelude::*;
#[path = "archive_sync.rs"]
mod archive_sync;
#[path = "favorite_order.rs"]
pub(crate) mod favorite_order;
#[path = "selection_ui.rs"]
mod selection_ui;
use gtk::{gdk, gio, glib};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};
pub struct Ui {
    pub avatars: RefCell<crate::avatar_ui::Avatars>,
    pub contact_load_serial: Cell<u64>,
    pub local_contacts: RefCell<HashMap<String, crate::contact_details::LocalContact>>,
    pub local_contact_avatars: RefCell<HashMap<String, gtk::gdk::Texture>>,
    pub images: RefCell<crate::image_ui::Images>,
    pub uploads: RefCell<crate::upload_ui::Uploads>,
    pub downloads: RefCell<crate::downloads::Downloads>,
    pub window: adw::ApplicationWindow,
    pub toast: adw::ToastOverlay,
    pub(crate) feedback: RefCell<crate::toast_routing::Feedback>,
    pub overlay: gtk::Overlay,
    pub(crate) picker_zoom: Rc<crate::picker_zoom::PickerZoom>,
    pub(crate) send_animation: crate::send_animation::SendAnimation,
    shell: gtk::Stack,
    welcome_status: gtk::Label,
    welcome_progress: gtk::Spinner,
    welcome_sign_in: gtk::Button,
    welcome_cancel: gtk::Button,
    welcome_register: gtk::LinkButton,
    welcome_account: RefCell<Option<Account>>,
    login_secret: RefCell<Option<zeroize::Zeroizing<String>>>,
    pub split: adw::OverlaySplitView,
    pub utility: adw::OverlaySplitView,
    pub pages: gtk::Stack,
    pub state: RefCell<State>,
    pub(crate) folder_snapshot: RefCell<String>,
    pub(crate) saved_rows: RefCell<crate::storage::SavedRows>,
    pub demo: RefCell<State>,
    pub store: Store,
    pub folder_bar: FolderBar,
    pub chat_stack: gtk::Stack,
    pub stories: gtk::Box,
    /// Avatars of whoever has a story, shown in the sidebar title once the story strip scrolls away.
    pub story_peek: gtk::Box,
    pub sidebar_titles: gtk::Stack,
    pub sidebar_scroll: gtk::ScrolledWindow,
    pub story_reveal: RefCell<Option<adw::TimedAnimation>>,
    pub title: gtk::Button,
    pub titles: gtk::Stack,
    pub section_title: gtk::Label,
    pub search: gtk::SearchEntry,
    pub search_toggle: gtk::ToggleButton,
    pub search_page: gtk::Box,
    pub timeline: gtk::ListBox,
    pub history: gtk::Spinner,
    pub history_latest: gtk::Button,
    pub history_window: crate::history_window::HistoryWindow,
    pub search_revision: Cell<u64>,
    pub scroll: gtk::ScrolledWindow,
    pub message_scroll: RefCell<Option<crate::messages::ScrollTarget>>,
    pub composer: gtk::TextView,
    pub composer_spoiler: gio::SimpleAction,
    pub(crate) composer_inline: Rc<crate::inline_emoji_ui::ComposerInlineEmoji>,
    composer_placeholder: gtk::Label,
    pub send_button: gtk::Button,
    pub input_scroll: gtk::ScrolledWindow,
    pub reply_bar: gtk::Revealer,
    pub reply_label: gtk::Label,
    pub replying: RefCell<Option<String>>,
    pub attachments: RefCell<Vec<gio::File>>,
    pub chips: gtk::Box,
    /// The processing (compressing, removing metadata) a send of attachments waits for.
    pub(crate) send_modes: crate::send_modes_ui::SendModes,
    pub selection: gtk::ActionBar,
    pub selection_count: gtk::Label,
    pub selected: RefCell<HashSet<String>>,
    pub anchor: RefCell<Option<String>>,
    pub bubbles: RefCell<HashMap<String, gtk::Widget>>,
    pub(crate) rendered_rows: RefCell<crate::messages::RenderedRows>,
    pub(crate) recent_timelines:
        RefCell<std::collections::VecDeque<crate::messages::CachedTimeline>>,
    pub(crate) reply_scroll: RefCell<Option<adw::TimedAnimation>>,
    chat_refresh_pending: Cell<bool>,
    pub media_stack: gtk::Stack,
    pub(crate) media_initialized: Cell<bool>,
    pub(crate) media_search: gtk::SearchEntry,
    pub media_pane: adw::ToolbarView,
    pub media_mode: RefCell<String>,
    pub media_tabs: adw::ToggleGroup,
    pub media_toggles: RefCell<HashMap<String, adw::Toggle>>,
    pub(crate) primary_menu: gtk::MenuButton,
    /// Header bar shortcut to the room participants; shown for group chats only.
    pub(crate) participants_button: gtk::Button,
    pub request_button: gtk::Button,
    pub request_badge: gtk::Label,
    pub session: RefCell<Option<Session>>,
    pub generation: Cell<u64>,
    quitting: Cell<bool>,
    pub online: Cell<bool>,
    tray_host_available: Rc<Cell<bool>>,
    _tray: RefCell<Option<crate::tray::Tray>>,
    pub crypto: RefCell<crate::crypto::service::Status>,
    pub legacy_crypto: RefCell<crate::crypto::service::Status>,
    pub pq_crypto: RefCell<crate::crypto::service::Status>,
    pub pq_reviews: RefCell<HashMap<String, Vec<crate::crypto::pq::service::Review>>>,
    pub encryption_checks: RefCell<HashMap<String, String>>,
    pub encryption_revision: Cell<u64>,
    /// Rooms where the user chose Send Anyway, and until when: messages to them skip members whose
    /// keys cannot be used without asking again. In memory only, so it ends with the session.
    pub(crate) send_anyway_until: RefCell<HashMap<String, std::time::Instant>>,
    pub room_syncing: RefCell<Option<(u64, String, u64)>>,
    pub room_sync_retry: RefCell<HashMap<String, (Instant, u8)>>,
    pub(crate) active_audio: RefCell<Option<std::rc::Weak<crate::video_ui::Playback>>>,
    pub(crate) active_profile: RefCell<Option<gtk::Popover>>,
    pub(crate) profile_controls: RefCell<Option<crate::profile_ui::ProfileControls>>,
    pub(crate) profile_cache: RefCell<HashMap<String, (Instant, crate::profiles::Profile)>>,
    pub(crate) requests_revision: Cell<u64>,
    pub request_secrets: RefCell<crate::request_logic::SecretJobs>,
    pub security_widgets: RefCell<Option<crate::dialogs::SecurityControls>>,
    pub link_preview_jobs: RefCell<crate::link_preview_logic::Jobs>,
    pub send_queue: RefCell<crate::send_queue::Queue>,
    pub read_ui: RefCell<crate::read_state::ReadState>,
    pub contact_access_widgets: RefCell<Option<crate::contact_access_ui::ContactAccessControls>>,
    pub blocking_snapshot: RefCell<crate::blocking::Snapshot>,
    pub blocking_loading: Cell<bool>,
    pub(crate) last_activity: RefCell<crate::last_activity_ui::Cache>,
    /// The open camera dialog, if any: only one at a time.
    pub(crate) camera_dialog: RefCell<Option<glib::WeakRef<adw::Dialog>>>,
    /// The microphone button and recording bar.
    pub(crate) voice: RefCell<Option<Rc<crate::voice_ui::VoiceUi>>>,
    /// The most reachable device's `show` and idle time for each contact who is online.
    pub(crate) contact_status: RefCell<HashMap<String, crate::contact_status::Detail>>,
    /// The status circle on the open conversation's avatar.
    pub(crate) header_presence: RefCell<Option<crate::profile_avatar::ProfileAvatar>>,
    pub blocking_error: RefCell<Option<String>>,
    pub blocking_list: RefCell<Option<crate::blocking_ui::ListControls>>,
    pub review_request: RefCell<Option<(String, crate::encryption_policy::Mode)>>,
    pub status: RefCell<String>,
    pub event_tx: mpsc::Sender<Envelope>,
    pub event_rx: RefCell<mpsc::Receiver<Envelope>>,
    pub loading: Cell<bool>,
    pub draft_timer: RefCell<Option<glib::SourceId>>,
    pub big_emoji: Cell<bool>,
    pub auto_download_enabled: Cell<bool>,
    pub auto_download_limit: Cell<u64>,
    pub typing: RefCell<HashMap<(String, String), Instant>>,
    pub(crate) header_subtitle: RefCell<Option<gtk::Label>>,
    pub typing_input: RefCell<Option<(String, Instant, bool)>>,
    pub history_pages: RefCell<HashMap<String, (String, bool)>>,
    pub history_pending: RefCell<HashSet<String>>,
    archive_sync: RefCell<archive_sync::ArchiveSync>,
    startup_history_started: Cell<bool>,
    search_result_keys: RefCell<HashSet<String>>,
    search_history_failed: RefCell<HashSet<String>>,
    /// Latest occupant list per joined room, and the open participants panel, if any.
    pub room_rosters: RefCell<HashMap<String, Vec<crate::rooms::members::Participant>>>,
    pub participants: RefCell<Option<Rc<crate::room_members_ui::ParticipantsView>>>,
    /// The open participants pane was shown automatically (so it may also hide automatically).
    pub participants_auto: Cell<bool>,
    /// Cached "open participants by itself on wide windows" choice; None until first read.
    pub participants_pref: Cell<Option<bool>>,
    pub cards: RefCell<Vec<Rc<crate::wallet::WalletCard>>>,
    pub dialogs: RefCell<Vec<adw::Dialog>>,
    pub smoke: bool,
    pub folder_serial: Cell<u32>,
    pub active_media: RefCell<Option<Rc<crate::media::MediaViewer>>>,
    /// The app's one progressive video player, in the viewer or in a chat bubble.
    pub progressive: crate::progressive_video_ui::Slot,
    pub active_story: RefCell<Option<Rc<crate::media::StoryViewer>>>,
    pub sidebar_cards: RefCell<Vec<Rc<crate::wallet::WalletCard>>>,
    pub(crate) pack_library: RefCell<Option<crate::packs::Library>>,
    pub(crate) pending_pack_files: RefCell<Vec<gio::File>>,
    pub(crate) pack_pages: RefCell<Vec<Rc<crate::media_library_ui::PackLibraryPage>>>,
    pub(crate) gif_library: RefCell<Option<crate::gifs::Library>>,
    pub(crate) gif_page: RefCell<Option<Rc<crate::media_library_ui::GifLibraryPage>>>,
    pub(crate) favorite_orders: RefCell<HashMap<favorite_order::Kind, favorite_order::Order>>,
    pub(crate) favorite_reorder_pending: Cell<bool>,
}

/// Runs `run` again `gap` after it returns, until it breaks. A repeating timer is already due
/// when a slow run returns, and GTK never draws while a timer is waiting.
pub(crate) fn repeat_after_gap(
    gap: Duration,
    mut run: impl FnMut() -> glib::ControlFlow + 'static,
) {
    glib::timeout_add_local_once(gap, move || {
        if run().is_continue() {
            repeat_after_gap(gap, run);
        }
    });
}

impl Ui {
    #[cfg(test)]
    pub fn new(app: &adw::Application, smoke: bool) -> Rc<Self> {
        Self::new_with_window(app, smoke, Self::new_window(app))
    }
    pub fn new_window(app: &adw::Application) -> adw::ApplicationWindow {
        adw::ApplicationWindow::builder()
            .application(app)
            .title("Monogram")
            .default_width(1380)
            .default_height(900)
            .width_request(430)
            .height_request(480)
            .build()
    }
    pub fn new_with_window(
        _app: &adw::Application,
        smoke: bool,
        window: adw::ApplicationWindow,
    ) -> Rc<Self> {
        let memory = smoke && !std::env::args().any(|s| s == "--crypto-smoke-test");
        // Only an on-disk store reads on a worker thread, as the real app does.
        #[cfg(test)]
        let memory = memory && !crate::history_window_ui::tests::DISK_STORE.get();
        let store = Store::open(memory).expect("private local history database");
        let demo = State::demo();
        let owner = store.pref("active_account", "");
        let accounts = store.accounts();
        let has_owner = accounts.iter().any(|a| a.jid == owner);
        let live_smoke = std::env::args().any(|arg| arg == "--live-smoke-test");
        let welcome = (!smoke || live_smoke) && !has_owner && accounts.is_empty();
        let state = match (has_owner, welcome) {
            (true, _) => store.load_windowed(&owner),
            (_, true) => State::live("", vec![]),
            _ => demo.clone(),
        };
        let toast = adw::ToastOverlay::new();
        let utility = adw::OverlaySplitView::builder()
            .sidebar_position(gtk::PackType::End)
            .min_sidebar_width(360.)
            .max_sidebar_width(400.)
            .sidebar_width_fraction(0.3)
            .show_sidebar(false)
            .pin_sidebar(true)
            .build();
        utility.set_sidebar_width_unit(adw::LengthUnit::Px);
        let overlay = gtk::Overlay::builder().child(&utility).build();
        let send_animation = crate::send_animation::SendAnimation::new();
        overlay.add_overlay(&send_animation);
        overlay.set_measure_overlay(&send_animation, false);
        let picker_zoom = crate::picker_zoom::PickerZoom::new();
        overlay.add_overlay(&picker_zoom.scrim);
        overlay.set_measure_overlay(&picker_zoom.scrim, false);
        overlay.add_overlay(&picker_zoom.root);
        overlay.set_measure_overlay(&picker_zoom.root, false);
        let shell = gtk::Stack::new();
        shell.set_hhomogeneous(false);
        shell.set_vhomogeneous(false);
        shell.add_named(&overlay, Some("main"));
        toast.set_child(Some(&shell));
        let welcome_view = crate::components::titled_page();
        let welcome_sign_in = gtk::Button::with_label("Sign In");
        welcome_sign_in.add_css_class("suggested-action");
        let welcome_sync = gtk::Button::with_label("Sync from Another Device");
        let welcome_cancel = gtk::Button::with_label("Cancel");
        welcome_cancel.set_visible(false);
        let welcome_register = gtk::LinkButton::with_label(
            "https://jabber.hot-chilli.net/forms/create/",
            "Create an XMPP Account on Hot-Chilli",
        );
        let welcome_status = label("", "dim-label");
        welcome_status.set_wrap(true);
        welcome_status.set_justify(gtk::Justification::Center);
        welcome_status.set_visible(false);
        let welcome_progress = gtk::Spinner::new();
        welcome_progress.set_visible(false);
        let controls = bx(true, 12);
        controls.set_halign(gtk::Align::Center);
        controls.append(&welcome_sign_in);
        controls.append(&welcome_sync);
        controls.append(&welcome_progress);
        controls.append(&welcome_status);
        controls.append(&welcome_cancel);
        controls.append(&welcome_register);
        let landing = adw::StatusPage::builder()
            .icon_name("mail-unread-symbolic")
            .title("Welcome to Monogram")
            .description("Sign in with your XMPP account to start messaging.")
            .child(&controls)
            .build();
        welcome_view.set_content(Some(&scroll(&landing)));
        shell.add_named(&welcome_view, Some("welcome"));
        if welcome {
            shell.set_visible_child_name("welcome");
        }
        let split = adw::OverlaySplitView::builder()
            .min_sidebar_width(290.)
            .max_sidebar_width(360.)
            .sidebar_width_fraction(0.25)
            .build();
        split.set_sidebar_width_unit(adw::LengthUnit::Px);
        let bin = adw::BreakpointBin::builder()
            .child(&split)
            .width_request(375)
            .height_request(360)
            .build();
        utility.set_content(Some(&bin));
        let bp = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 760sp").unwrap());
        bp.add_setter(&split, "collapsed", Some(&true.to_value()));
        bp.add_setter(&split, "show-sidebar", Some(&false.to_value()));
        bin.add_breakpoint(bp);
        let bp =
            adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 1240sp").unwrap());
        bp.add_setter(&utility, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(bp);
        let (tx, rx) = mpsc::channel();
        let composer = crate::composer_view::ComposerView::new();
        let composer_inline = crate::inline_emoji_ui::ComposerInlineEmoji::new(&composer.buffer());
        let request_button = icon_button("contact-new-symbolic", "Requests and invitations");
        request_button.set_visible(false);
        let request_badge = label("", "request-badge");
        request_badge.set_visible(false);
        let ui = Rc::new(Self {
            avatars: RefCell::new(Default::default()),
            contact_load_serial: Cell::new(0),
            local_contacts: RefCell::new(HashMap::new()),
            local_contact_avatars: RefCell::new(HashMap::new()),
            images: RefCell::new(Default::default()),
            uploads: RefCell::new(Default::default()),
            downloads: RefCell::new(Default::default()),
            window,
            toast,
            feedback: RefCell::new(crate::toast_routing::Feedback::default()),
            overlay,
            send_animation,
            picker_zoom,
            shell,
            welcome_status,
            welcome_progress,
            welcome_sign_in,
            welcome_cancel,
            welcome_register,
            welcome_account: RefCell::new(None),
            login_secret: RefCell::new(None),
            split,
            utility,
            pages: gtk::Stack::builder()
                .hhomogeneous(false)
                .vhomogeneous(false)
                .transition_type(gtk::StackTransitionType::Crossfade)
                .transition_duration(160)
                .build(),
            folder_snapshot: RefCell::new(crate::lan_sync_ui::folder_signature(&state)),
            saved_rows: RefCell::default(),
            state: RefCell::new(state),
            demo: RefCell::new(demo),
            store,
            folder_bar: FolderBar::new(),
            chat_stack: gtk::Stack::builder()
                .vexpand(true)
                .transition_duration(220)
                .vhomogeneous(false)
                .hhomogeneous(true)
                .build(),
            stories: bx(false, 8),
            story_peek: bx(false, 2),
            sidebar_titles: gtk::Stack::builder()
                .transition_type(gtk::StackTransitionType::Crossfade)
                .transition_duration(150)
                .build(),
            sidebar_scroll: gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vexpand(true)
                .build(),
            story_reveal: RefCell::new(None),
            title: gtk::Button::new(),
            titles: gtk::Stack::new(),
            section_title: label("", "heading"),
            search: gtk::SearchEntry::builder()
                .placeholder_text("Search chats and messages")
                .hexpand(true)
                .build(),
            search_toggle: gtk::ToggleButton::builder()
                .icon_name("system-search-symbolic")
                .tooltip_text("Search chats and messages")
                .build(),
            search_page: bx(true, 18),
            timeline: gtk::ListBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .valign(gtk::Align::Start)
                .vexpand(false)
                .build(),
            history: gtk::Spinner::builder()
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Start)
                .margin_top(8)
                .can_target(false)
                .visible(false)
                .build(),
            history_latest: gtk::Button::builder()
                .icon_name("go-bottom-symbolic")
                .tooltip_text("Jump to latest message")
                .halign(gtk::Align::End)
                .valign(gtk::Align::End)
                .margin_bottom(12)
                .margin_end(16)
                .css_classes(["circular", "osd"])
                .visible(false)
                .build(),
            history_window: Default::default(),
            search_revision: Cell::new(0),
            message_scroll: RefCell::new(None),
            scroll: gtk::ScrolledWindow::builder()
                .vexpand(true)
                .hscrollbar_policy(gtk::PolicyType::Never)
                .build(),
            composer,
            composer_spoiler: gio::SimpleAction::new_stateful(
                "spoiler-all",
                None,
                &false.to_variant(),
            ),
            composer_inline,
            composer_placeholder: gtk::Label::builder()
                .label("Message…")
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .xalign(0.)
                .halign(gtk::Align::Fill)
                .valign(gtk::Align::Center)
                .margin_start(4)
                .can_target(false)
                .css_classes(["dim-label"])
                .build(),
            send_button: icon_button("mail-send-symbolic", "Send"),
            input_scroll: gtk::ScrolledWindow::builder()
                .min_content_height(0)
                .propagate_natural_height(true)
                .hexpand(true)
                .build(),
            reply_bar: gtk::Revealer::new(),
            reply_label: text("", ""),
            replying: RefCell::new(None),
            attachments: RefCell::new(vec![]),
            chips: bx(false, 6),
            send_modes: crate::send_modes_ui::SendModes::new(),
            selection: gtk::ActionBar::builder().revealed(false).build(),
            selection_count: label("", "heading"),
            selected: RefCell::new(HashSet::new()),
            anchor: RefCell::new(None),
            bubbles: RefCell::new(HashMap::new()),
            rendered_rows: RefCell::new(Default::default()),
            recent_timelines: RefCell::new(Default::default()),
            reply_scroll: RefCell::new(None),
            chat_refresh_pending: Cell::new(false),
            media_stack: gtk::Stack::builder()
                .hhomogeneous(false)
                .vhomogeneous(false)
                .vexpand(true)
                .transition_type(gtk::StackTransitionType::SlideLeftRight)
                .transition_duration(150)
                .build(),
            media_initialized: Cell::new(false),
            media_search: gtk::SearchEntry::builder()
                .placeholder_text("Search")
                .build(),
            media_pane: adw::ToolbarView::new(),
            media_mode: RefCell::new("media".into()),
            media_tabs: adw::ToggleGroup::builder()
                .homogeneous(false)
                .can_shrink(false)
                .build(),
            media_toggles: RefCell::new(HashMap::new()),
            primary_menu: gtk::MenuButton::builder()
                .icon_name("open-menu-symbolic")
                .build(),
            participants_button: {
                let button = icon_button("system-users-symbolic", "Participants");
                button.set_action_name(Some("win.participants"));
                button.set_visible(false);
                button.update_property(&[gtk::accessible::Property::Label("Participants")]);
                button
            },
            request_button,
            request_badge,
            session: RefCell::new(None),
            generation: Cell::new(0),
            quitting: Cell::new(false),
            online: Cell::new(false),
            tray_host_available: Rc::new(Cell::new(false)),
            _tray: RefCell::new(None),
            crypto: RefCell::new(Default::default()),
            legacy_crypto: RefCell::new(Default::default()),
            pq_crypto: RefCell::new(Default::default()),
            pq_reviews: RefCell::new(HashMap::new()),
            encryption_checks: RefCell::new(HashMap::new()),
            encryption_revision: Cell::new(0),
            send_anyway_until: RefCell::new(HashMap::new()),
            room_syncing: RefCell::new(None),
            room_sync_retry: RefCell::new(HashMap::new()),
            active_audio: RefCell::new(None),
            active_profile: RefCell::new(None),
            profile_controls: RefCell::new(None),
            profile_cache: RefCell::new(HashMap::new()),
            requests_revision: Cell::new(0),
            request_secrets: RefCell::new(Default::default()),
            security_widgets: RefCell::new(None),
            contact_access_widgets: RefCell::new(None),
            blocking_snapshot: RefCell::new(Default::default()),
            blocking_loading: Cell::new(false),
            last_activity: RefCell::new(Default::default()),
            camera_dialog: RefCell::new(None),
            voice: RefCell::new(None),
            contact_status: RefCell::new(HashMap::new()),
            header_presence: RefCell::new(None),
            blocking_error: RefCell::new(None),
            blocking_list: RefCell::new(None),
            link_preview_jobs: RefCell::new(Default::default()),
            send_queue: RefCell::new(Default::default()),
            read_ui: RefCell::new(Default::default()),
            review_request: RefCell::new(None),
            status: RefCell::new("Not connected".into()),
            event_tx: tx,
            event_rx: RefCell::new(rx),
            loading: Cell::new(false),
            draft_timer: RefCell::new(None),
            big_emoji: Cell::new(true),
            auto_download_enabled: Cell::new(true),
            auto_download_limit: Cell::new(crate::downloads::DEFAULT_AUTO_MAX),
            typing: RefCell::new(HashMap::new()),
            header_subtitle: RefCell::new(None),
            typing_input: RefCell::new(None),
            history_pages: RefCell::new(HashMap::new()),
            history_pending: RefCell::new(HashSet::new()),
            archive_sync: Default::default(),
            startup_history_started: Cell::new(false),
            search_result_keys: RefCell::new(HashSet::new()),
            search_history_failed: RefCell::new(HashSet::new()),
            room_rosters: RefCell::new(HashMap::new()),
            participants: RefCell::new(None),
            participants_auto: Cell::new(false),
            participants_pref: Cell::new(None),
            cards: RefCell::new(vec![]),
            dialogs: RefCell::new(vec![]),
            smoke,
            folder_serial: Cell::new(0),
            active_media: RefCell::new(None),
            progressive: Default::default(),
            active_story: RefCell::new(None),
            sidebar_cards: RefCell::new(Vec::new()),
            pack_library: RefCell::new(None),
            pack_pages: RefCell::new(Vec::new()),
            pending_pack_files: RefCell::new(Vec::new()),
            gif_library: RefCell::new(None),
            gif_page: RefCell::new(None),
            favorite_orders: RefCell::new(HashMap::new()),
            favorite_reorder_pending: Cell::new(false),
        });
        ui.make_sidebar();
        ui.weak_button(&ui.welcome_sign_in, |ui| {
            let account = ui.welcome_account.borrow().clone();
            ui.login(account);
        });
        ui.weak_button(&ui.welcome_cancel, |ui| {
            ui.session.borrow_mut().take();
            ui.login_secret.borrow_mut().take();
            ui.generation.set(ui.generation.get() + 1);
            ui.show_welcome_status("", false, false);
        });
        ui.make_content();
        ui.load_favorite_orders();
        let weak = Rc::downgrade(&ui);
        welcome_sync.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                crate::lan_sync_ui::show(&ui);
            }
        });
        ui.actions();
        ui.rebuild_folders();
        ui.refresh_chats(None);
        ui.refresh_stories();
        ui.load_current();
        ui.update_mode();
        // TEMP-MEASURE: remove once the widget forcing a wide minimum is found.
        if std::env::var_os("MONOGRAM_MEASURE").is_some() {
            fn walk(w: &gtk::Widget, depth: usize, out: &mut Vec<String>) {
                let min = w.measure(gtk::Orientation::Horizontal, -1).0;
                if min >= 450 {
                    out.push(format!(
                        "{}{} name={:?} classes={:?} min={}",
                        "  ".repeat(depth),
                        w.type_().name(),
                        w.widget_name(),
                        w.css_classes(),
                        min
                    ));
                }
                let mut child = w.first_child();
                while let Some(c) = child {
                    if c.is_visible() {
                        walk(&c, depth + 1, out);
                    }
                    child = c.next_sibling();
                }
            }
            let weak = Rc::downgrade(&ui);
            let last = Cell::new(0);
            glib::timeout_add_local(Duration::from_secs(2), move || {
                let Some(ui) = weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                let min = ui.split.measure(gtk::Orientation::Horizontal, -1).0;
                if min != last.get() {
                    last.set(min);
                    let mut out = Vec::new();
                    walk(ui.split.upcast_ref(), 0, &mut out);
                    eprintln!(
                        "MEASURE split_min={min} split_width={} window_width={}\n{}",
                        ui.split.width(),
                        ui.window.width(),
                        out.join("\n")
                    );
                }
                glib::ControlFlow::Continue
            });
        }
        crate::focus_pause::apply_external_setting(&ui);
        let weak = Rc::downgrade(&ui);
        ui.window.connect_is_active_notify(move |_| {
            if let Some(ui) = weak.upgrade() {
                crate::focus_pause::recheck(&ui);
                ui.mark_visible_chat_read();
            }
        });
        // Focus can move to another window of the app (a dialog, a viewer window) without this
        // one hearing about it, and any press in the window shows the person is here.
        let weak = Rc::downgrade(&ui);
        if let Some(app) = ui.window.application() {
            app.connect_active_window_notify(move |_| {
                if let Some(ui) = weak.upgrade() {
                    crate::focus_pause::recheck(&ui);
                }
            });
        }
        let weak = Rc::downgrade(&ui);
        let press = gtk::GestureClick::new();
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        press.connect_pressed(move |_, _, _, _| {
            if let Some(ui) = weak.upgrade() {
                crate::focus_pause::interaction(&ui);
            }
        });
        ui.window.add_controller(press);
        // Hidden to the tray or minimized: no chat is on screen, so automatic downloads stop.
        let off_screen = |ui: &Ui, window: &adw::ApplicationWindow| {
            if window.is_visible() && !window.is_suspended() {
                ui.downloads.borrow_mut().resume_automatic();
            } else {
                ui.downloads.borrow_mut().pause_automatic();
            }
        };
        let weak = Rc::downgrade(&ui);
        ui.window.connect_visible_notify(move |window| {
            if let Some(ui) = weak.upgrade() {
                off_screen(&ui, window);
            }
        });
        let weak = Rc::downgrade(&ui);
        ui.window.connect_suspended_notify(move |window| {
            if let Some(ui) = weak.upgrade() {
                off_screen(&ui, window);
            }
        });
        let weak = Rc::downgrade(&ui);
        ui.pages.connect_visible_child_name_notify(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.mark_visible_chat_read();
            }
        });
        ui.auto_download_enabled
            .set(ui.store.pref("auto_download_files", "true") == "true");
        ui.auto_download_limit.set(
            ui.store
                .pref("auto_download_limit_mb", "15")
                .parse::<u64>()
                .ok()
                .filter(|n| (1..=4000).contains(n))
                .unwrap_or(15)
                * 1024
                * 1024,
        );
        ui.big_emoji
            .set(ui.store.pref("big_emoji", "true") == "true");
        crate::emoji_completion::set_discord_style(
            ui.store.pref("discord_emoji_completion", "false") == "true",
        );
        adw::StyleManager::default().set_color_scheme(
            match ui.store.pref("style", "system").as_str() {
                "dark" => adw::ColorScheme::ForceDark,
                "light" => adw::ColorScheme::ForceLight,
                _ => adw::ColorScheme::Default,
            },
        );
        let weak = Rc::downgrade(&ui);
        glib::timeout_add_local(Duration::from_millis(220), move || {
            let Some(ui) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            ui.poll_avatars();
            glib::ControlFlow::Continue
        });
        let weak = Rc::downgrade(&ui);
        repeat_after_gap(Duration::from_millis(30), move || {
            let Some(ui) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let batch = Instant::now();
            while batch.elapsed() < Duration::from_millis(4) {
                let Ok((g, a, e)) = ui.event_rx.borrow().try_recv() else {
                    break;
                };
                let kind = std::mem::discriminant(&e);
                let started = Instant::now();
                ui.backend_event(g, &a, e);
                if started.elapsed() >= Duration::from_millis(250) {
                    eprintln!(
                        "Monogram slow backend event {kind:?}: {} ms",
                        started.elapsed().as_millis()
                    );
                }
            }
            ui.poll_uploads();
            glib::ControlFlow::Continue
        });
        if !smoke {
            // Telegram packs are checked after startup and then every half hour; each pack
            // is only re-imported once its own six-hour interval has passed.
            let updates = Rc::downgrade(&ui);
            glib::timeout_add_seconds_local(30 * 60, move || {
                let Some(ui) = updates.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                ui.update_due_packs();
                glib::ControlFlow::Continue
            });
            let first = Rc::downgrade(&ui);
            glib::timeout_add_seconds_local_once(90, move || {
                if let Some(ui) = first.upgrade() {
                    ui.update_due_packs();
                }
            });
        }
        let weak = Rc::downgrade(&ui);
        let typing_ui = Rc::downgrade(&ui);
        glib::timeout_add_local(Duration::from_secs(1), move || {
            let Some(ui) = typing_ui.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let paused = ui
                .typing_input
                .borrow()
                .as_ref()
                .filter(|(_, at, composing)| *composing && at.elapsed() >= Duration::from_secs(5))
                .map(|(peer, _, _)| peer.clone());
            if let Some(peer) = paused {
                ui.typing_input.borrow_mut().as_mut().unwrap().2 = false;
                ui.command(Command::Typing {
                    peer,
                    composing: false,
                });
            }
            let before = ui.typing.borrow().len();
            ui.sync_room_bookmarks();
            ui.retry_request_cleanup();
            ui.typing
                .borrow_mut()
                .retain(|_, t| t.elapsed() < crate::chat_states::TIMEOUT);
            if before != ui.typing.borrow().len() {
                if ui.pages.visible_child_name().as_deref() == Some("chat") {
                    ui.update_chat_subtitle();
                }
                ui.update_typing_rows();
            }
            glib::ControlFlow::Continue
        });
        let keys = gtk::EventControllerKey::new();
        let weak_keys = Rc::downgrade(&ui);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(ui) = weak_keys.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if ui.selected.borrow().is_empty() {
                return glib::Propagation::Proceed;
            }
            match key {
                gdk::Key::Escape => ui.clear_selection(),
                gdk::Key::Delete => ui.selection_action("delete"),
                gdk::Key::a if modifiers.contains(gdk::ModifierType::CONTROL_MASK) => {
                    ui.selection_action("select-all")
                }
                gdk::Key::c if modifiers.contains(gdk::ModifierType::CONTROL_MASK) => {
                    ui.selection_action("copy")
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        ui.window.add_controller(keys);
        let typing_keys = gtk::EventControllerKey::new();
        typing_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak_keys = Rc::downgrade(&ui);
        typing_keys.connect_key_pressed(move |controller, key, _, modifiers| {
            let Some(ui) = weak_keys.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let blocked_modifiers = gdk::ModifierType::CONTROL_MASK
                | gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK
                | gdk::ModifierType::META_MASK;
            let printable = key
                .to_unicode()
                .is_some_and(|character| !character.is_control());
            let compose_control = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
                || key == gdk::Key::Escape
                    && (!ui.composer_text().is_empty() || ui.replying.borrow().is_some());
            let focus_is_editable =
                gtk::prelude::GtkWindowExt::focus(&ui.window).is_some_and(|focus| {
                    let mut current = Some(focus);
                    while let Some(widget) = current {
                        if widget.is::<gtk::Editable>()
                            || widget.is::<gtk::TextView>()
                            || widget.is::<gtk::Popover>()
                            || key == gdk::Key::space && widget.has_css_class("reaction")
                        {
                            return true;
                        }
                        current = widget.parent();
                    }
                    false
                });
            if !(printable || compose_control)
                || modifiers.intersects(blocked_modifiers)
                || focus_is_editable
                || ui.pages.visible_child_name().as_deref() != Some("chat")
                || ui.active_media.borrow().is_some()
                || ui.active_story.borrow().is_some()
                || ui.window.visible_dialog().is_some()
            {
                return glib::Propagation::Proceed;
            }
            ui.composer.grab_focus();
            if controller.forward(&ui.composer) {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        ui.window.add_controller(typing_keys);
        ui.install_formatting();
        ui.picker_zoom.install(&ui);
        ui.window.connect_close_request(move |_| {
            if let Some(u) = weak.upgrade() {
                if crate::tray::should_hide_on_close(
                    u.store.pref("keep-running-in-background", "true") == "true",
                    u.tray_host_available.get(),
                    u.quitting.get(),
                ) {
                    u.hide_to_background();
                    return glib::Propagation::Stop;
                }
                u.save_draft();
                u.stop_uploads();
                u.images.borrow_mut().clear();
                u.avatars.borrow_mut().clear();
                let media = u.active_media.borrow().clone();
                if let Some(media) = media {
                    media.close_immediate();
                }
                u.downloads.borrow_mut().clear();
                u.session.borrow_mut().take();
                u.generation.set(u.generation.get() + 1);
            }
            glib::Propagation::Proceed
        });
        ui.install_tray();
        // Keep the already-painted startup page visible until the complete interface is ready.
        ui.window.set_content(Some(&ui.toast));
        ui
    }
    fn install_tray(self: &Rc<Self>) {
        let host_available = self.tray_host_available.clone();
        let host_ui = Rc::downgrade(self);
        let activate_ui = Rc::downgrade(self);
        let action_ui = Rc::downgrade(self);
        let state_ui = Rc::downgrade(self);
        let context_menu_ui = Rc::downgrade(self);
        use crate::tray::MenuAction;
        for action in [
            MenuAction::Open,
            MenuAction::NewConversation,
            MenuAction::MuteNotifications,
            MenuAction::Preferences,
            MenuAction::Quit,
        ] {
            let handler = if action == MenuAction::MuteNotifications {
                gio::SimpleAction::new_stateful(action.name(), None, &false.to_variant())
            } else {
                gio::SimpleAction::new(action.name(), None)
            };
            let weak = Rc::downgrade(self);
            handler.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.tray_action(action);
                }
            });
            self.window.add_action(&handler);
        }
        let status_action = gio::SimpleAction::new("tray-status", None);
        status_action.set_enabled(false);
        self.window.add_action(&status_action);
        self.tray_menu_state();
        match crate::tray::Tray::install(
            move || {
                if let Some(ui) = activate_ui.upgrade() {
                    ui.toggle_tray_window();
                }
            },
            move |action| {
                if let Some(ui) = action_ui.upgrade() {
                    ui.tray_action(action);
                }
            },
            move || {
                if let Some(ui) = context_menu_ui.upgrade() {
                    ui.show_tray_context_menu();
                }
            },
            move || {
                state_ui
                    .upgrade()
                    .map_or_else(crate::tray::MenuState::default, |ui| ui.tray_menu_state())
            },
            move |available| {
                host_available.set(available);
                if !available
                    && let Some(ui) = host_ui.upgrade()
                    && !ui.window.is_visible()
                {
                    ui.window.present();
                }
            },
        ) {
            Ok(tray) => {
                self._tray.replace(Some(tray));
            }
            Err(error) => {
                eprintln!("Monogram tray unavailable: {error}");
            }
        }
        if let Some(app) = self.window.application() {
            let weak = Rc::downgrade(self);
            app.connect_shutdown(move |_| {
                if let Some(ui) = weak.upgrade()
                    && let Some(tray) = ui._tray.borrow().as_ref()
                {
                    tray.clear_badge();
                }
            });
        }
    }
    fn tray_menu_state(&self) -> crate::tray::MenuState {
        let account = self.state.borrow().account.clone();
        let muted = !account.is_empty() && !self.preference("notifications", true);
        for name in ["tray-new-chat", "tray-mute"] {
            if let Some(action) = self
                .window
                .lookup_action(name)
                .and_downcast::<gio::SimpleAction>()
            {
                action.set_enabled(!account.is_empty());
                if name == "tray-mute" {
                    action.set_state(&muted.to_variant());
                }
            }
        }
        crate::tray::MenuState {
            account: crate::text_safety::visible(&account, 200),
            status: crate::text_safety::visible(&self.status.borrow(), 120),
            notifications_muted: muted,
            unread_count: crate::tray::notification_unread(
                &self.state.borrow().chats,
                !account.is_empty() && !self.quitting.get(),
            ),
        }
    }
    fn tray_action(self: &Rc<Self>, action: crate::tray::MenuAction) {
        use crate::tray::MenuAction;
        match action {
            MenuAction::Open => self.window.present(),
            MenuAction::Quit => self.quit(),
            MenuAction::NewConversation => {
                if !self.state.borrow().account.is_empty() {
                    self.window.present();
                    self.new_chat();
                }
            }
            MenuAction::Preferences => {
                self.window.present();
                self.preferences();
            }
            MenuAction::MuteNotifications => {
                let owner = self.state.borrow().account.clone();
                if !owner.is_empty() {
                    let enabled = self.preference("notifications", true);
                    if let Err(error) = self.store.set_pref(
                        &format!("notifications:{owner}"),
                        if enabled { "false" } else { "true" },
                    ) {
                        self.notice(&format!("Could not change notifications: {error}"));
                    }
                }
                self.tray_menu_state();
            }
        }
    }
    fn show_tray_context_menu(self: &Rc<Self>) {
        self.window.present();
        let menu = self.tray_menu_state().model();
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.set_parent(&self.window);
        popover.connect_closed(|popover| popover.unparent());
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if weak.upgrade().is_some() && popover.parent().is_some() {
                popover.popup();
            }
        });
    }
    fn toggle_tray_window(self: &Rc<Self>) {
        if self.window.is_visible() {
            self.hide_to_background();
        } else {
            self.window.present();
        }
    }
    fn hide_to_background(self: &Rc<Self>) {
        self.save_draft();
        if let Some(voice) = self.voice.borrow().as_ref() {
            voice.cancel_all(self);
        }
        self.images.borrow_mut().clear();
        self.avatars.borrow_mut().clear();
        if let Some(media) = self.active_media.borrow_mut().take() {
            media.close_immediate();
        }
        if let Some(story) = self.active_story.borrow().clone() {
            story.close();
        }
        if self.store.pref("background-notice-shown", "false") != "true" {
            // Persist before presenting either notification so a crash cannot repeat it.
            let _ = self.store.set_pref("background-notice-shown", "true");
            let message = "Monogram is still running in the background. To quit it, choose Quit from the tray icon or the application menu.";
            self.notice(message);
            if let Some(app) = self.window.application() {
                let notification = gio::Notification::new("Monogram");
                notification.set_body(Some(message));
                app.send_notification(Some("background-running"), &notification);
            }
        }
        self.window.set_visible(false);
    }
    pub fn weak_button(self: &Rc<Self>, b: &gtk::Button, f: impl Fn(&Rc<Self>) + 'static) {
        let weak = Rc::downgrade(self);
        b.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                f(&ui)
            }
        });
    }
    /// Earlier versions pinned a room to Legacy OMEMO for a day when the user chose Send Anyway, and
    /// Legacy OMEMO refuses reactions. Forget those cached choices once; the next send simply asks
    /// again, and automatic selection picks the protocol as usual.
    fn clear_legacy_room_pins(&self, state: &mut State) {
        let key = format!("legacy_room_pins_cleared:{}", state.account);
        if state.account.is_empty() || self.store.pref(&key, "false") == "true" {
            return;
        }
        for chat in state.chats.iter_mut().filter(|chat| chat.group) {
            if chat
                .automatic_encryption
                .is_some_and(|selection| selection.mode == crate::encryption_policy::Mode::Legacy)
            {
                chat.automatic_encryption = None;
            }
        }
        let _ = self.store.set_pref(&key, "true");
    }
    /// The toast for a message that did not go out. In a group chat, when the cause is one member's
    /// keys that cannot be used, it offers Send Anyway: the same message, still encrypted, for
    /// everyone who can be reached. Otherwise it is [`Self::notice_resolving_authorization`].
    pub(crate) fn notice_send_failure(
        self: &Rc<Self>,
        peer: &str,
        ids: Vec<String>,
        reason: &str,
        title: String,
    ) {
        let in_group = self
            .state
            .borrow()
            .chats
            .iter()
            .any(|chat| chat.jid == peer && chat.group);
        if in_group {
            if let Some(fix) = crate::rooms::fix_for(reason) {
                let toast = adw::Toast::builder()
                    .title(title)
                    .button_label("Resolve")
                    .build();
                let weak = Rc::downgrade(self);
                let peer = peer.to_owned();
                toast.connect_button_clicked(move |_| {
                    if let Some(ui) = weak.upgrade() {
                        ui.resolve_room_failure(&peer, fix);
                    }
                });
                return self.show_toast(toast);
            }
        }
        if !in_group
            || ids.is_empty()
            || !self.offers_send_anyway()
            || !crate::crypto::skippable_reason(reason)
        {
            return self.notice_resolving_authorization(reason, title);
        }
        let toast = adw::Toast::builder()
            .title(title)
            .button_label("Send Anyway")
            .build();
        let weak = Rc::downgrade(self);
        let peer = peer.to_owned();
        toast.connect_button_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.send_anyway(&peer, &ids);
            }
        });
        self.show_toast(toast);
    }
    /// The toast for a conversation whose automatic encryption ended at plaintext. In a group with
    /// messages to resend it offers Send Anyway; a 1:1 chat has no one to leave out, so it only
    /// explains how to send unencrypted.
    pub(crate) fn notice_downgrade_blocked(self: &Rc<Self>, peer: &str, ids: Vec<String>) {
        let in_group = self
            .state
            .borrow()
            .chats
            .iter()
            .any(|chat| chat.jid == peer && chat.group);
        if !in_group || ids.is_empty() || !self.offers_send_anyway() {
            return self.notice(crate::send_policy_ui::DOWNGRADE_NOTICE);
        }
        let toast = adw::Toast::builder()
            .title(crate::send_policy_ui::DOWNGRADE_TOAST)
            .button_label("Send Anyway")
            .build();
        let weak = Rc::downgrade(self);
        let peer = peer.to_owned();
        toast.connect_button_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.send_anyway(&peer, &ids);
            }
        });
        self.show_toast(toast);
    }
    /// Open what deals with a room that cannot be encrypted: Conversation Security to choose how it
    /// is sent, or the participants to see who is in it. The room is shown first if it is not open.
    pub(crate) fn resolve_room_failure(self: &Rc<Self>, room: &str, fix: crate::rooms::Fix) {
        let id = self
            .state
            .borrow()
            .chats
            .iter()
            .find(|chat| chat.jid == room && chat.group)
            .map(|chat| chat.id.clone());
        let Some(id) = id else { return };
        if self.state.borrow().current().jid != room {
            self.select_chat(&id);
        }
        match fix {
            crate::rooms::Fix::Security => self.security(),
            crate::rooms::Fix::Participants => self.show_participants(),
        }
    }
    /// A toast for `title`. When `reason` is a Legacy OMEMO contact-authorization refusal, it names
    /// the contact who refused and carries a Resolve button that opens Control Access for them
    /// (in a room too, where the contact is a member and `peer` is the room).
    pub(crate) fn notice_resolving_authorization(self: &Rc<Self>, reason: &str, title: String) {
        let owner = self.state.borrow().account.clone();
        let Some(contact) = crate::crypto::legacy::denied_contact(reason)
            .filter(|contact| crate::contact_access::valid_peer(&owner, contact))
            .map(str::to_owned)
        else {
            return self.notice(&title);
        };
        let toast = adw::Toast::builder()
            .title(title)
            .button_label("Resolve")
            .build();
        let weak = Rc::downgrade(self);
        toast.connect_button_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.contact_access(&contact);
            }
        });
        self.show_toast(toast);
    }
    pub fn notice(&self, message: &str) {
        self.show_toast(adw::Toast::new(message));
    }
    /// Show a toast where it is visible: above any open dialog rather than behind it.
    pub fn show_toast(&self, toast: adw::Toast) {
        let Some(dismissed) = self.feedback.borrow_mut().admit(
            toast.title().as_deref().unwrap_or_default(),
            toast.button_label().as_deref(),
        ) else {
            return;
        };
        toast.connect_dismissed(move |_| dismissed.set(true));
        crate::toast_routing::show(&self.window, &self.toast, toast);
    }
    pub(crate) fn queue_chat_refresh(self: &Rc<Self>) {
        if self.chat_refresh_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(ui) = weak.upgrade() {
                ui.chat_refresh_pending.set(false);
                ui.refresh_chats(None);
            }
        });
    }
    pub fn persist(&self) -> bool {
        let signature = crate::lan_sync_ui::folder_signature(&self.state.borrow());
        let changed = *self.folder_snapshot.borrow() != signature;
        let result = if changed {
            self.store
                .save_delta(&self.state.borrow(), &mut self.saved_rows.borrow_mut())
        } else {
            self.store
                .save_chat_state_delta(&self.state.borrow(), &mut self.saved_rows.borrow_mut())
        };
        if result.is_err() {
            self.notice("Local history could not be saved. Check free space and permissions.");
            false
        } else {
            if changed {
                self.folder_snapshot.replace(signature);
            }
            true
        }
    }
    /// Saves only the current chat's metadata and, when given, one message. Unlike `persist` the
    /// cost does not depend on how much history is loaded, which keeps drafting, replying and
    /// sending instant. A full `persist` later simply sees these rows as changed once more.
    pub fn persist_current(&self, message: Option<&Message>) -> bool {
        let state = self.state.borrow();
        if state.account.is_empty() {
            return true;
        }
        let result = self
            .store
            .save_chat_message(&state.account, state.current(), message);
        drop(state);
        if result.is_err() {
            self.notice("Local history could not be saved. Check free space and permissions.");
            false
        } else {
            true
        }
    }
    pub fn action(self: &Rc<Self>, name: &str, f: impl Fn(&Rc<Self>) + 'static) {
        let action = gio::SimpleAction::new(name, None);
        let weak = Rc::downgrade(self);
        action.connect_activate(move |_, _| {
            if let Some(ui) = weak.upgrade().filter(|ui| !ui.on_welcome()) {
                f(&ui)
            }
        });
        self.window.add_action(&action);
    }
    fn actions(self: &Rc<Self>) {
        crate::chat_navigation::install(self);
        self.install_message_scroll_input();
        crate::lan_sync_ui::install(self);
        self.action("search", |s| {
            s.search_toggle.set_active(!s.search_toggle.is_active())
        });
        self.action("media", |s| s.toggle_media());
        self.action("emoji-panel", |s| s.toggle_media_tab("emoji"));
        self.action("sticker-panel", |s| s.toggle_media_tab("stickers"));
        self.action("gif-panel", |s| s.toggle_media_tab("gifs"));
        self.action("shared-media", |s| s.shared_media());
        self.action("new-chat", |s| s.new_chat());
        self.action("accounts", |s| s.accounts_dialog());
        self.action("preferences", |s| s.preferences());
        self.action("about", |s| s.about());
        self.action("quit", |s| s.quit());
        self.action("device-sync", |s| crate::lan_sync_ui::show(s));
        self.action("shortcuts", |s| s.shortcuts());
        self.action("security", |s| s.security());
        self.action("info", |s| s.show_info());
        self.action("participants", |s| s.show_participants());
        self.action("blocked-contacts", |s| s.blocked_contacts());
        self.action("requests", |s| s.requests());
        self.action("sync-history", |s| s.sync_history());
        self.action("contacts", |s| s.contacts());
        self.action("archives", |s| s.archives());
        self.action("saved", |s| s.select_chat("saved"));
        self.action("wallet", |s| s.wallet());
        self.action("stories", |s| s.show_stories());
        self.action("spaces", |s| {
            s.preview_form("Spaces and Channels", &["Service", "Channel name"])
        });
        self.action("profile", |s| {
            let owner = s.state.borrow().account.clone();
            if owner.is_empty() {
                s.notice("Sign in to view your profile.");
            } else {
                let weak = Rc::downgrade(s);
                glib::idle_add_local_once(move || {
                    if let Some(ui) = weak
                        .upgrade()
                        .filter(|ui| ui.state.borrow().account == owner)
                    {
                        ui.profile_card(&ui.primary_menu, &owner, &owner);
                    }
                });
            }
        });
        self.action("call", |s| s.call_preview());
        self.action("attach-file", |s| s.choose_files(false));
        self.action("attach-media", |s| s.choose_files(true));
        self.action("attach-camera", |s| s.open_camera());
        self.action("poll", |s| s.new_poll());
        self.action("article", |s| s.article());
        self.action("location", |s| {
            s.send_content("Riverside Park", "location");
        });
        self.action("payment", |s| s.payment(true));
        self.action("archive", |s| s.organize("archive"));
        let mute = gio::SimpleAction::new_stateful(
            "notifications",
            Some(glib::VariantTy::STRING),
            &"all".to_variant(),
        );
        let weak = Rc::downgrade(self);
        mute.connect_activate(move |a, value| {
            if let (Some(ui), Some(v)) = (weak.upgrade(), value) {
                if let Some(mode) = v.str() {
                    ui.state.borrow_mut().current_mut().notifications = mode.into();
                    a.set_state(v);
                    ui.persist();
                }
            }
        });
        self.window.add_action(&mute);
        if let Some(app) = self.window.application() {
            for (name, keys) in [
                ("search", vec!["<Control>f"]),
                ("media", vec!["F9"]),
                ("emoji-panel", vec!["<Control>e"]),
                ("sticker-panel", vec!["<Control>s"]),
                ("gif-panel", vec!["<Control>g"]),
                ("new-chat", vec!["<Control>n"]),
                ("attach-file", vec!["<Control>o"]),
                ("preferences", vec!["<Control>comma"]),
                ("shortcuts", vec!["<Control>question"]),
                ("quit", vec!["<Control>q"]),
            ] {
                app.set_accels_for_action(&format!("win.{name}"), &keys)
            }
        }
    }
    fn make_sidebar(self: &Rc<Self>) {
        let view = adw::ToolbarView::new();
        view.add_css_class("chat-sidebar");
        let header = adw::HeaderBar::builder()
            .show_end_title_buttons(false)
            .title_widget(&self.sidebar_titles)
            .build();
        header.pack_start(&self.search_toggle);
        let menu = gio::Menu::new();
        for (title, action) in [
            ("New Conversation…", "new-chat"),
            ("Contacts", "contacts"),
            ("Saved Messages", "saved"),
            ("Archived Chats", "archives"),
            ("Wallet", "wallet"),
            ("Stories", "stories"),
            ("Spaces and Channels", "spaces"),
            ("Your Profile", "profile"),
        ] {
            menu.append(Some(title), Some(&format!("win.{action}")))
        }
        let section = gio::Menu::new();
        for (title, action) in [
            ("Accounts", "accounts"),
            ("Preferences", "preferences"),
            ("Keyboard Shortcuts", "shortcuts"),
            ("About Monogram", "about"),
            ("Quit", "quit"),
        ] {
            section.append(Some(title), Some(&format!("win.{action}")))
        }
        menu.append_section(None, &section);
        let primary = self.primary_menu.clone();
        primary.set_menu_model(Some(&menu));
        header.pack_end(&primary);
        let icon = gtk::Overlay::builder()
            .child(&gtk::Image::from_icon_name("contact-new-symbolic"))
            .build();
        self.request_badge.set_halign(gtk::Align::End);
        self.request_badge.set_valign(gtk::Align::Start);
        icon.add_overlay(&self.request_badge);
        self.request_button.set_child(Some(&icon));
        self.request_badge
            .bind_property("visible", &self.request_button, "visible")
            .sync_create()
            .build();
        self.weak_button(&self.request_button, |s| s.requests());
        header.pack_end(&self.request_button);
        view.add_top_bar(&header);
        let content = bx(true, 6);
        let folders = horizontal_strip(&self.folder_bar);
        content.append(&folders);
        let body = bx(true, 0);
        margins(&self.stories, 12);
        self.stories.set_margin_top(8);
        self.stories.set_margin_bottom(8);
        body.append(&horizontal_strip(&self.stories));
        body.append(&self.chat_stack);
        self.sidebar_scroll.set_child(Some(&body));
        content.append(&self.sidebar_scroll);
        self.sidebar_titles
            .add_named(&label("Monogram", "heading"), Some("title"));
        let mini = gtk::Button::builder().tooltip_text("Show stories").build();
        mini.add_css_class("flat");
        mini.set_child(Some(&self.story_peek));
        self.weak_button(&mini, |ui| ui.show_stories());
        self.sidebar_titles.add_named(&mini, Some("stories"));
        let weak = Rc::downgrade(self);
        self.sidebar_scroll
            .vadjustment()
            .connect_value_changed(move |a| {
                if let Some(ui) = weak.upgrade() {
                    ui.sidebar_titles.set_visible_child_name(
                        if ui.stories.is_visible()
                            && a.value() >= 80.
                            && ui.story_peek.first_child().is_some()
                        {
                            "stories"
                        } else {
                            "title"
                        },
                    );
                }
            });
        view.set_content(Some(&content));
        self.split.set_sidebar(Some(&view));
        let weak = Rc::downgrade(self);
        self.search_toggle.connect_toggled(move |b| {
            if let Some(ui) = weak.upgrade() {
                ui.search_mode(b.is_active())
            }
        });
        let weak = Rc::downgrade(self);
        self.search.connect_search_changed(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.search_results();
                ui.refresh_chats(None);
            }
        });
        let weak = Rc::downgrade(self);
        self.search.connect_stop_search(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.search_toggle.set_active(false)
            }
        });
        self.chat_stack.connect_transition_running_notify(|stack| {
            if !stack.is_transition_running() {
                let current = stack.visible_child();
                let pages = stack.pages();
                let children: Vec<gtk::Widget> = (0..pages.n_items())
                    .filter_map(|i| {
                        pages
                            .item(i)
                            .and_downcast::<gtk::StackPage>()
                            .map(|p| p.child())
                    })
                    .collect();
                for c in children {
                    if Some(&c) != current.as_ref() {
                        stack.remove(&c)
                    }
                }
            }
        });
    }
    pub(crate) fn folder_tab_style(&self) -> crate::folder_tab_style::TabStyle {
        crate::folder_tab_style::TabStyle::from_key(
            &self.store.pref(crate::folder_tab_style::PREF_KEY, "both"),
        )
    }
    pub fn rebuild_folders(self: &Rc<Self>) {
        while let Some(c) = self.folder_bar.first_child() {
            self.folder_bar.remove(&c)
        }
        let style = self.folder_tab_style();
        let state = self.state.borrow();
        let visible_names = state.visible_folder_names();
        let all_visible = state.folder_visible("All");
        let mut first: Option<gtk::ToggleButton> = None;
        for name in &visible_names {
            let b = gtk::ToggleButton::new();
            b.add_css_class("flat");
            b.set_widget_name(name);
            let rule = state.folders.get(name);
            let glyph = rule.and_then(|rule| crate::folders::icon(&rule.icon));
            let named_icon = rule
                .map(|rule| rule.icon_name.as_str())
                .filter(|icon| !icon.is_empty());
            let parts = style.parts(named_icon.is_some() || glyph.is_some());
            let icon: Option<gtk::Widget> = if parts.icon {
                if let Some(icon_name) = named_icon {
                    let image = gtk::Image::from_icon_name(icon_name);
                    image.set_pixel_size(16);
                    Some(image.upcast())
                } else {
                    glyph.map(|glyph| label(glyph, "").upcast())
                }
            } else {
                None
            };
            match (icon, parts.text) {
                (Some(icon), true) => {
                    let child = bx(false, 6);
                    child.append(&icon);
                    child.append(&label(name, ""));
                    b.set_child(Some(&child));
                }
                (Some(icon), false) => {
                    b.set_child(Some(&icon));
                    b.set_tooltip_text(Some(name));
                    b.update_property(&[gtk::accessible::Property::Label(name)]);
                }
                (None, _) => b.set_child(Some(&label(name, ""))),
            }
            if rule.is_some() {
                let weak = Rc::downgrade(self);
                let target = name.clone();
                let click = gtk::GestureClick::new();
                click.connect_pressed(move |gesture, presses, _, _| {
                    if presses == 2 {
                        gesture.set_state(gtk::EventSequenceState::Claimed);
                        if let Some(ui) = weak.upgrade() {
                            ui.begin_folder_rename(&target);
                        }
                    }
                });
                b.add_controller(click);
            }
            if let Some(ref first) = first {
                b.set_group(Some(first))
            } else {
                first = Some(b.clone())
            }
            b.set_active(name == &state.folder);
            let weak = Rc::downgrade(self);
            let name = name.clone();
            let n = name.clone();
            b.connect_toggled(move |b| {
                if b.is_active() {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_folder(&n)
                    }
                }
            });
            let weak = Rc::downgrade(self);
            self.folder_bar.bind(&b, move |name, index| {
                if let Some(ui) = weak.upgrade() {
                    ui.reorder_visible_folder(name, index);
                }
            });
            let mut actions = vec![
                ("Edit folder…".into(), format!("folder-edit:{name}")),
                ("Move Left".into(), format!("folder-left:{name}")),
                ("Move Right".into(), format!("folder-right:{name}")),
                ("New folder…".into(), "folder-new".into()),
            ];
            if state.folders.contains_key(&name) {
                actions.push(("Rename".into(), format!("folder-rename:{name}")));
                actions.push(("Delete folder…".into(), format!("folder-delete:{name}")));
            }
            if name == "All" {
                actions.push(("Hide All".into(), "folder-hide-all".into()));
            } else if !all_visible {
                actions.push(("Show All".into(), "folder-show-all".into()));
            }
            self.context_actions(&b, actions);
            self.folder_bar.append(&b);
        }
        drop(state);
        let weak = Rc::downgrade(self);
        self.folder_bar.append_add_button(move || {
            if let Some(ui) = weak.upgrade() {
                ui.create_folder();
            }
        });
    }
    pub fn set_folder(self: &Rc<Self>, name: &str) {
        let changed = {
            let mut state = self.state.borrow_mut();
            if state.folder == name {
                None
            } else {
                let old = state
                    .folder_order
                    .iter()
                    .position(|n| n == &state.folder)
                    .unwrap_or(0);
                let new = state
                    .folder_order
                    .iter()
                    .position(|n| n == name)
                    .unwrap_or(0);
                state.folder = name.into();
                Some(new >= old)
            }
        };
        let mut child = self.folder_bar.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if let Some(button) = widget
                .downcast_ref::<gtk::ToggleButton>()
                .filter(|button| button.widget_name() == name)
            {
                button.set_active(true);
                if let Some(scroll) = self
                    .folder_bar
                    .ancestor(gtk::ScrolledWindow::static_type())
                    .and_downcast::<gtk::ScrolledWindow>()
                {
                    if let Some(bounds) = button.compute_bounds(&self.folder_bar) {
                        let adjustment = scroll.hadjustment();
                        let start = f64::from(bounds.x());
                        let end = start + f64::from(bounds.width());
                        if start < adjustment.value() {
                            adjustment.set_value(start);
                        } else if end > adjustment.value() + adjustment.page_size() {
                            adjustment.set_value(end - adjustment.page_size());
                        }
                    }
                }
                break;
            }
        }
        if let Some(direction) = changed {
            self.refresh_chats(Some(direction));
            self.persist();
        }
    }
    /// Chat-row context menu: the flat items plus an "Add to Group" submenu listing the custom
    /// groups the conversation is not shown in, each with its icon when one is set, then an
    /// "Add to new group" entry (so the submenu is never empty).
    pub(crate) fn chat_menu(
        &self,
        chat: &Chat,
    ) -> (
        Vec<(String, String)>,
        Vec<(String, Vec<(String, String, String)>)>,
    ) {
        let actions = vec![
            ("Open".into(), format!("chat-open:{}", chat.id)),
            (
                (if chat.pinned { "Unpin" } else { "Pin" }).into(),
                format!("chat-pin:{}", chat.id),
            ),
            (
                (if chat.unread > 0 || chat.unread_mark {
                    "Mark read"
                } else {
                    "Mark unread"
                })
                .into(),
                format!("chat-unread:{}", chat.id),
            ),
            (
                (if chat.archived {
                    "Unarchive"
                } else {
                    "Archive"
                })
                .into(),
                format!("chat-archive:{}", chat.id),
            ),
            (
                (if chat.notifications == "all" {
                    "Mute"
                } else {
                    "Unmute"
                })
                .into(),
                format!("chat-mute:{}", chat.id),
            ),
        ];
        let state = self.state.borrow();
        let mut groups: Vec<(String, String, String)> = state
            .addable_folders(&chat.id)
            .into_iter()
            .map(|group| {
                let key = format!("chat-addgroup:{}\u{1f}{}", chat.id, group);
                let icon = state
                    .folders
                    .get(&group)
                    .map(|f| f.icon_name.clone())
                    .unwrap_or_default();
                (group, key, icon)
            })
            .collect();
        groups.push((
            "Add to new group".into(),
            format!("chat-newgroup:{}", chat.id),
            "list-add-symbolic".into(),
        ));
        (actions, vec![("Add to Group".to_string(), groups)])
    }
    pub fn refresh_chats(self: &Rc<Self>, direction: Option<bool>) {
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.add_css_class("chat-list");
        list.set_valign(gtk::Align::Start);
        list.set_vexpand(false);
        let pending = self.request_count();
        if pending > 0 {
            self.request_badge.set_label(&pending.to_string());
        } else {
            self.request_badge.set_label("");
        }
        self.request_badge.set_visible(pending > 0);
        self.request_button.set_visible(pending > 0);
        let state = self.state.borrow();
        for chat in state.filtered(self.search.text().as_str()) {
            let latest = chat.latest_preview();
            let avatar = self.chat_avatar(&chat, 44);
            let leading: gtk::Widget = if !chat.has_status_circle() {
                avatar.upcast()
            } else {
                let dot = crate::profile_avatar::ProfileAvatar::new(&avatar);
                dot.set_presence(self.contact_presence(&chat));
                dot.set_dot_visible(self.shows_contact_status());
                self.profile_button(&dot, &chat.jid, chat.display_name())
                    .upcast()
            };
            let row = crate::components::ChatRow::new(&chat.id, &leading);
            row.set_title(chat.display_name());
            row.set_time(latest.as_ref().map(|m| m.time.as_str()).unwrap_or("Now"));
            let typing = self.typing_text(&chat);
            let preview = typing
                .clone()
                .unwrap_or_else(|| crate::typing_ui::preview_text(&chat, latest.as_ref()));
            row.set_preview(preview.as_str());
            row.set_typing(typing.is_some());
            row.set_unread(chat.unread);
            row.set_unread_mark(chat.unread_mark);
            row.set_pinned(chat.pinned);
            row.set_muted(!matches!(chat.notifications.as_str(), "" | "all"));
            let (actions, submenus) = self.chat_menu(&chat);
            self.context_actions_with_submenus(&row, actions, submenus);
            list.append(&row);
            if chat.id == state.active {
                list.select_row(Some(&row))
            }
        }
        drop(state);
        let weak = Rc::downgrade(self);
        list.connect_row_activated(move |_, row| {
            if let Some(ui) = weak.upgrade() {
                ui.select_chat(row.widget_name().as_str())
            }
        });
        let page: gtk::Widget = if list.first_child().is_none() {
            let searching = !self.search.text().trim().is_empty();
            let empty = adw::StatusPage::builder()
                .icon_name(if searching {
                    "system-search-symbolic"
                } else {
                    "folder-symbolic"
                })
                .title(if searching {
                    "No Results"
                } else {
                    "No Conversations"
                })
                .description(if searching {
                    "Try a different search."
                } else {
                    "Conversations in this folder will appear here."
                })
                .vexpand(true)
                .build();
            empty.add_css_class("compact");
            empty.upcast()
        } else {
            list.upcast()
        };
        let serial = self.folder_serial.get() + 1;
        self.folder_serial.set(serial);
        self.chat_stack.set_transition_type(match direction {
            Some(true) => gtk::StackTransitionType::SlideLeft,
            Some(false) => gtk::StackTransitionType::SlideRight,
            None => gtk::StackTransitionType::None,
        });
        self.chat_stack
            .add_named(&page, Some(&format!("list-{serial}")));
        self.chat_stack.set_visible_child(&page);
        if !self.chat_stack.is_transition_running() {
            let pages = self.chat_stack.pages();
            for i in (0..pages.n_items()).rev() {
                if let Some(page) = pages.item(i).and_downcast::<gtk::StackPage>() {
                    if Some(page.child()) != self.chat_stack.visible_child() {
                        self.chat_stack.remove(&page.child());
                    }
                }
            }
        }
    }
    fn make_content(self: &Rc<Self>) {
        let view = adw::ToolbarView::new();
        view.set_top_bar_style(adw::ToolbarStyle::Flat);
        view.add_css_class("conversation-view");
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .build();
        let sidebar = icon_button("sidebar-show-symbolic", "Show conversations");
        sidebar.set_visible(false);
        let split = self.split.downgrade();
        sidebar.connect_clicked(move |_| {
            if let Some(split) = split.upgrade() {
                split.set_show_sidebar(!split.shows_sidebar())
            }
        });
        header.pack_start(&sidebar);
        let weak = sidebar.downgrade();
        self.split.connect_collapsed_notify(move |s| {
            if let Some(b) = weak.upgrade() {
                b.set_visible(s.is_collapsed())
            }
        });
        // The utility pane is pinned from 1240sp up: show the participants there by itself.
        let weak = Rc::downgrade(self);
        self.utility.connect_collapsed_notify(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.sync_participants();
            }
        });
        self.title.add_css_class("flat");
        self.title.add_css_class("conversation-title");
        self.weak_button(&self.title, |s| {
            let chat = s.state.borrow().current().clone();
            if chat.group {
                s.show_info();
            } else {
                s.profile_card(&s.title, &chat.jid, chat.display_name());
            }
        });
        header.pack_start(&self.title);
        self.titles.add_named(&self.section_title, Some("normal"));
        self.titles.add_named(&self.search, Some("search"));
        self.titles.set_hexpand(true);
        header.set_title_widget(Some(&self.titles));
        let menu = gio::Menu::new();
        for (t, a) in [
            ("Conversation Security", "security"),
            ("Conversation Info", "info"),
            ("Participants", "participants"),
        ] {
            menu.append(Some(t), Some(&format!("win.{a}")))
        }
        let mute = gio::Menu::new();
        for (t, v) in [
            ("All Messages", "all"),
            ("Mentions Only", "mentions"),
            ("For 1 Hour", "1h"),
            ("For 8 Hours", "8h"),
            ("For 2 Days", "2d"),
            ("Until I Turn It On", "forever"),
        ] {
            let item = gio::MenuItem::new(Some(t), None);
            item.set_action_and_target_value(Some("win.notifications"), Some(&v.to_variant()));
            mute.append_item(&item)
        }
        menu.append_submenu(Some("Mute"), &mute);
        for (t, a) in [
            ("Shared Media", "shared-media"),
            ("Call", "call"),
            ("Archive Conversation", "archive"),
        ] {
            menu.append(Some(t), Some(&format!("win.{a}")))
        }
        header.pack_end(
            &gtk::MenuButton::builder()
                .icon_name("view-more-symbolic")
                .menu_model(&menu)
                .build(),
        );
        header.pack_end(&self.participants_button);
        view.add_top_bar(&header);
        let chat = bx(true, 0);
        chat.add_css_class("conversation");
        self.timeline.add_css_class("messages");
        self.timeline.add_css_class("message-list");
        let timeline_clamp = adw::Clamp::builder()
            .child(&self.timeline)
            .maximum_size(TIMELINE_MAX_WIDTH)
            .tightening_threshold(840)
            .build();
        timeline_clamp.add_css_class("timeline-clamp");
        self.scroll.set_child(Some(&timeline_clamp));
        let history_view = gtk::Overlay::builder()
            .child(&self.scroll)
            .vexpand(true)
            .build();
        history_view.add_overlay(&self.history);
        history_view.add_overlay(&self.history_latest);
        self.weak_button(&self.history_latest, |ui| ui.load_timeline(None));
        let scroll_bounds = Rc::new(Cell::new(self.history_bounds()));
        let previous_bounds = scroll_bounds.clone();
        let weak = Rc::downgrade(self);
        self.scroll
            .vadjustment()
            .connect_value_changed(move |adjustment| {
                if let Some(ui) = weak.upgrade() {
                    let (previous_value, page, upper) = previous_bounds.get();
                    if adjustment.value() < previous_value
                        && adjustment.page_size() == page
                        && adjustment.upper() == upper
                        && !ui.history_window.moving.get()
                        && matches!(
                            ui.message_scroll.borrow().as_ref(),
                            Some(crate::messages::ScrollTarget::Bottom)
                        )
                    {
                        ui.message_scroll.borrow_mut().take();
                    }
                    previous_bounds.set((adjustment.value(), page, upper));
                    ui.schedule_history_maintenance();
                }
            });
        let weak = Rc::downgrade(self);
        self.scroll.vadjustment().connect_changed(move |_| {
            if let Some(ui) = weak.upgrade() {
                let (value, page, upper) = scroll_bounds.replace(ui.history_bounds());
                // Media can grow after its row is inserted; preserve the previous bottom position.
                if upper - page - value < 24.
                    && ui.history_window.newest()
                    && ui.active_media.borrow().is_none()
                    && ui.history_window.jump.borrow().is_none()
                {
                    ui.queue_message_scroll(crate::messages::ScrollTarget::Bottom);
                }
                ui.schedule_history_maintenance();
            }
        });
        chat.append(&history_view);
        let history_scroll =
            gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        history_scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        history_scroll.connect_scroll(move |_, _, dy| {
            if dy != 0. {
                if let Some(ui) = weak.upgrade() {
                    ui.history_edge(if dy < 0. {
                        crate::history_window::Side::Older
                    } else {
                        crate::history_window::Side::Newer
                    });
                }
            }
            glib::Propagation::Proceed
        });
        self.scroll.add_controller(history_scroll);
        self.install_brush_selection();
        let clear = icon_button("window-close-symbolic", "Clear selection");
        self.weak_button(&clear, |s| s.clear_selection());
        self.selection.pack_start(&clear);
        self.selection.pack_start(&self.selection_count);
        for (icon, title, action) in [
            (
                "org.gnome.Calendar-symbolic",
                "Select this day",
                "select-day",
            ),
            ("edit-copy-symbolic", "Copy selected", "copy"),
            ("mail-forward-symbolic", "Forward selected", "forward"),
            ("user-trash-symbolic", "Delete selected", "delete"),
        ] {
            let b = icon_button(icon, title);
            self.weak_button(&b, move |s| s.selection_action(action));
            self.selection.pack_end(&b)
        }
        chat.append(&self.selection);
        let shell = bx(true, 0);
        shell.add_css_class("composer-shell");
        let context = bx(false, 8);
        self.reply_label.set_hexpand(true);
        context.append(&self.reply_label);
        let cancel = icon_button("window-close-symbolic", "Cancel reply");
        self.weak_button(&cancel, |s| s.cancel_reply());
        context.append(&cancel);
        self.reply_bar.set_child(Some(&context));
        shell.append(&self.reply_bar);
        self.chips.set_visible(false);
        let attachments = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&self.chips)
            .build();
        attachments.add_css_class("attachment-preview-strip");
        self.chips
            .bind_property("visible", &attachments, "visible")
            .sync_create()
            .build();
        let line = bx(false, 8);
        let composer = bx(true, 2);
        composer.set_hexpand(true);
        composer.set_valign(gtk::Align::Center);
        composer.add_css_class("composer");
        composer.append(&attachments);
        let composer_row = bx(false, 2);
        let attach = gtk::MenuButton::builder()
            .icon_name("mail-attachment-symbolic")
            .valign(gtk::Align::Center)
            .build();
        attach.add_css_class("flat");
        let menu = gio::Menu::new();
        for (t, a) in [
            ("Photo or Video…", "attach-media"),
            ("Take Photo…", "attach-camera"),
            ("File…", "attach-file"),
            ("Poll…", "poll"),
            ("Payment…", "payment"),
            ("Location…", "location"),
            ("Article…", "article"),
        ] {
            menu.append(Some(t), Some(&format!("win.{a}")))
        }
        attach.set_menu_model(Some(&menu));
        composer_row.append(&attach);
        self.input_scroll.set_child(Some(&self.composer));
        self.input_scroll
            .set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        let input = gtk::Overlay::builder()
            .child(&self.input_scroll)
            .hexpand(true)
            .build();
        input.add_overlay(&self.composer_placeholder);
        composer_row.append(&input);
        let emoji = icon_button("face-smile-symbolic", "Emoji, stickers and GIFs · F9");
        self.weak_button(&emoji, |s| s.toggle_media());
        composer_row.append(&emoji);
        // The microphone button sits right after the emoji button, in the same style; while
        // recording, the rest of the box makes way for the recording bar.
        let voice = crate::voice_ui::install(
            self,
            &composer_row,
            crate::voice_ui::Parts {
                hide: vec![
                    attach.clone().upcast(),
                    input.clone().upcast(),
                    emoji.clone().upcast(),
                    attachments.clone().upcast(),
                    self.send_button.clone().upcast(),
                ],
                after: input.clone().upcast(),
            },
        );
        self.voice.replace(Some(voice));
        composer.append(&composer_row);
        line.append(&composer);
        self.send_button.remove_css_class("flat");
        self.send_button.add_css_class("suggested-action");
        self.send_button.add_css_class("send");
        self.update_send_button();
        let plane = gtk::Image::from_file(asset("paper-plane-symbolic.svg"));
        plane.set_pixel_size(20);
        self.send_button.set_child(Some(&plane));
        self.weak_button(&self.send_button, |s| s.send());
        self.install_send_menu();
        self.start_scheduled_timer();
        line.append(&self.send_button);
        shell.append(&line);
        // Toolbars wrap their children in a WindowHandle; text drags belong to the editor.
        let conversation = bx(true, 0);
        chat.set_vexpand(true);
        conversation.append(&chat);
        conversation.append(&shell);
        crate::drop_files::install(self, &conversation);
        self.pages.add_named(&conversation, Some("chat"));
        self.pages
            .add_named(&scroll(&self.search_page), Some("search"));
        view.set_content(Some(&self.pages));
        self.split.set_content(Some(&view));
        let weak = Rc::downgrade(self);
        self.composer.buffer().connect_changed(move |_| {
            if let Some(s) = weak.upgrade() {
                s.compose_changed()
            }
        });
        let emoji_completion = crate::emoji_completion::attach_for_chat(&self.composer, self);
        crate::clipboard_upload::attach(self);
        crate::link_cleaner::attach(self);
        let key = gtk::EventControllerKey::new();
        key.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        key.connect_key_pressed(move |_, key, _, state| {
            if emoji_completion.key(key, state) {
                return glib::Propagation::Stop;
            }
            let Some(s) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if key == gdk::Key::Up && state.is_empty() && s.composer_text().is_empty() {
                let id = s
                    .state
                    .borrow()
                    .current()
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.own && !m.retracted && !m.unavailable && !m.text.is_empty())
                    .map(|m| m.id.clone());
                if let Some(id) = id {
                    s.edit_message(&id);
                    return glib::Propagation::Stop;
                }
            }
            if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
                && !state.contains(gdk::ModifierType::SHIFT_MASK)
            {
                s.send();
                glib::Propagation::Stop
            } else if key == gdk::Key::Escape {
                s.clear_composer_inline_emoji();
                s.composer.buffer().set_text("");
                s.cancel_reply();
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.composer.add_controller(key);
    }
    pub fn composer_text(&self) -> String {
        let b = self.composer.buffer();
        b.text(&b.start_iter(), &b.end_iter(), true).into()
    }
    pub fn compose_changed(self: &Rc<Self>) {
        let composer_text = self.composer_text();
        self.composer_placeholder
            .set_visible(composer_text.is_empty());
        self.update_send_button();
        if self.loading.get() {
            return;
        }
        if let Some(id) = self.draft_timer.borrow_mut().take() {
            id.remove()
        }
        let weak = Rc::downgrade(self);
        self.draft_timer.replace(Some(glib::timeout_add_local_once(
            Duration::from_millis(750),
            move || {
                if let Some(s) = weak.upgrade() {
                    s.draft_timer.borrow_mut().take();
                    s.save_draft();
                    s.refresh_chats(None)
                }
            },
        )));
        self.notify_typing(!composer_text.is_empty());
    }
    pub fn notify_typing(&self, composing: bool) {
        if !self.online.get() || !self.preference("typing", true) {
            return;
        }
        let peer = self.state.borrow().current().jid.clone();
        let changed = self
            .typing_input
            .borrow()
            .as_ref()
            .is_none_or(|(p, _, c)| p != &peer || *c != composing);
        self.typing_input
            .replace(Some((peer.clone(), Instant::now(), composing)));
        // XEP-0085: say "composing" once and again only after the state has changed (the idle
        // timer sends "paused"); repeating it while typing is noise for every recipient.
        if changed {
            self.command(Command::Typing { peer, composing });
        }
    }

    pub fn save_draft(&self) {
        if self.loading.get() || self.on_welcome() {
            return;
        }
        if let Some(id) = self.draft_timer.borrow_mut().take() {
            id.remove()
        }
        let text = self.composer_text();
        let formatting = self.composer_formatting();
        let mut state = self.state.borrow_mut();
        let chat = state.current_mut();
        chat.draft = text;
        chat.draft_formatting = Some(formatting);
        chat.draft_reply = self.replying.borrow().clone().unwrap_or_default();
        drop(state);
        self.persist_current(None);
    }
    pub fn select_chat(self: &Rc<Self>, id: &str) {
        if !self.state.borrow().chats.iter().any(|c| c.id == id) {
            return;
        }
        let visible_sidebar = self
            .utility
            .shows_sidebar()
            .then(|| {
                let mode = self.media_mode.borrow();
                matches!(mode.as_str(), "info" | "shared-media" | "participants")
                    .then(|| mode.clone())
            })
            .flatten();
        self.save_draft();
        let switched = self.state.borrow().active != id;
        if switched {
            // Automatic downloads belong to the chat on screen.
            self.downloads.borrow_mut().cancel_running_automatic();
            // A recording belongs to the conversation it was made in.
            self.voice_cancel();
        }
        let newest = self.history_window.newest();
        self.timeline_scope_changed();
        if switched {
            self.switch_cached_timeline(id, newest);
        }
        {
            let mut state = self.state.borrow_mut();
            if switched && !state.account.is_empty() {
                let previous = state.current_mut();
                previous.remember_latest();
                previous.messages.clear();
            }
            state.active = id.into();
        }
        self.clear_selection();
        self.attachments.borrow_mut().clear();
        clear(&self.chips);
        self.chips.set_visible(false);
        self.reset_send_modes();
        self.load_current();
        let local_avatar = self
            .local_contacts
            .borrow()
            .get(&self.state.borrow().current().jid)
            .is_some_and(|contact| contact.avatar.is_some());
        if local_avatar
            && !self
                .local_contact_avatars
                .borrow()
                .contains_key(&self.state.borrow().current().jid)
        {
            self.reload_contact_details();
        }
        if switched {
            match visible_sidebar.as_deref() {
                Some("info") => self.show_info(),
                Some("shared-media") => self.shared_media(),
                Some("participants") => {
                    let auto = self.participants_auto.get();
                    if self.state.borrow().current().group {
                        self.open_participants(auto)
                    } else if auto {
                        // Shown automatically for a room; a non-room chat has nothing to list.
                        self.participants_auto.set(false);
                        self.utility.set_show_sidebar(false);
                    } else {
                        self.show_info()
                    }
                }
                _ => {}
            }
        }
        if !self.state.borrow().account.is_empty() {
            self.load_timeline(None);
        }
        self.refresh_last_activity_current();
        self.refresh_chats(None);
        self.persist();
        if self.split.is_collapsed() {
            self.split.set_show_sidebar(false)
        }
        self.sync_participants();
        self.resume_current_chat();
    }
    fn resume_current_chat(self: &Rc<Self>) {
        if !self.online.get() {
            return;
        }
        let state = self.state.borrow();
        let chat = state.current();
        if chat.group && !chat.room_joined {
            let request = Command::JoinRoom {
                peer: chat.jid.clone(),
                nick: chat.room_nick.clone(),
            };
            drop(state);
            if self.command(request) {
                self.state.borrow_mut().current_mut().subtitle = "Joining…".into();
                if self.pages.visible_child_name().as_deref() == Some("chat") {
                    self.show_chat();
                }
            }
        } else {
            drop(state);
            self.fetch_latest_history();
        }
    }
    pub fn load_current(self: &Rc<Self>) {
        let chat = self.state.borrow().current().clone();
        self.loading.set(true);
        self.composer.buffer().set_text(&chat.draft);
        self.restore_composer_formatting(chat.draft_formatting.as_ref());
        self.replying
            .replace((!chat.draft_reply.is_empty()).then_some(chat.draft_reply));
        self.loading.set(false);
        self.update_reply();
        self.update_encryption_check();
        self.render_messages(true);
        self.show_chat();
    }
    pub fn show_chat(&self) {
        self.search_toggle.set_active(false);
        self.pages.set_visible_child_name("chat");
        self.title.set_visible(true);
        self.section_title.set_text("");
        let state = self.state.borrow();
        let chat = state.current();
        self.participants_button.set_visible(chat.group);
        self.composer_placeholder
            .set_text(&format!("Message {}…", chat.display_name()));
        self.composer_placeholder
            .set_visible(self.composer_text().is_empty());
        let title = bx(false, 8);
        if !chat.has_status_circle() {
            self.header_presence.replace(None);
            title.append(&self.chat_avatar(chat, 28));
        } else {
            let dot = crate::profile_avatar::ProfileAvatar::new(&self.chat_avatar(chat, 28));
            dot.set_dot_visible(self.shows_contact_status());
            title.append(&dot);
            self.header_presence.replace(Some(dot));
        }
        let words = bx(true, 0);
        // The full room name must not become the conversation's minimum width.
        let name = text(chat.display_name(), "chat-title");
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        words.append(&name);
        let subtitle = text("", "chat-subtitle dim-label");
        subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
        words.append(&subtitle);
        self.header_subtitle.replace(Some(subtitle));
        self.update_chat_subtitle();
        title.append(&words);
        self.title.set_child(Some(&title));
        self.title.set_tooltip_text(Some(chat.display_name()));
        if let Some(a) = self
            .window
            .lookup_action("notifications")
            .and_downcast::<gio::SimpleAction>()
        {
            a.set_state(&chat.notifications.to_variant())
        }
    }
    pub(crate) fn update_chat_subtitle(&self) {
        let state = self.state.borrow();
        let chat = state.current();
        let typing_text = self.typing_text(chat);
        let composing = typing_text.is_some();
        if let Some(dot) = self.header_presence.borrow().as_ref() {
            dot.set_presence(self.contact_presence(chat));
            dot.set_dot_visible(self.shows_contact_status());
        }
        if let Some(label) = self.header_subtitle.borrow().as_ref() {
            let shown = if composing || chat.group {
                None
            } else {
                Some(self.status_text(&chat.jid, &chat.subtitle))
            };
            label.set_text(
                typing_text
                    .as_deref()
                    .unwrap_or_else(|| shown.as_deref().unwrap_or(&chat.subtitle)),
            );
            crate::typing_ui::animate(label, composing);
        }
    }

    pub fn show_page(&self, title: &str, widget: &impl IsA<gtk::Widget>) {
        self.search_toggle.set_active(false);
        if let Some(old) = self.pages.child_by_name("section") {
            self.pages.remove(&old)
        }
        self.pages.add_named(widget, Some("section"));
        self.pages.set_visible_child_name("section");
        self.title.set_visible(false);
        self.participants_button.set_visible(false);
        self.section_title.set_text(title);
    }
    fn search_mode(self: &Rc<Self>, active: bool) {
        self.stories
            .set_visible(!active && self.state.borrow().account.is_empty());
        let in_group = {
            let state = self.state.borrow();
            state.chats.iter().any(|c| c.id == state.active && c.group)
        };
        self.participants_button.set_visible(!active && in_group);
        if active {
            self.title.set_visible(false);
            self.titles.set_visible_child_name("search");
            self.pages.set_visible_child_name("search");
            self.search_results();
            self.search.grab_focus();
        } else {
            self.titles.set_visible_child_name("normal");
            self.pages.set_visible_child_name("chat");
            self.title.set_visible(true);
            self.search.set_text("");
        }
    }
    pub fn search_results(self: &Rc<Self>) {
        clear(&self.search_page);
        self.search_result_keys.borrow_mut().clear();
        self.search_history_failed.borrow_mut().clear();
        margins(&self.search_page, 24);
        let revision = self.search_revision.get().wrapping_add(1);
        self.search_revision.set(revision);
        let query = self.search.text().to_lowercase();
        if query.trim().is_empty() {
            self.search_page.append(
                &adw::StatusPage::builder()
                    .title("Search Chats and Messages")
                    .icon_name("system-search-symbolic")
                    .build(),
            );
            return;
        }
        let state = self.state.borrow();
        let owner = state.account.clone();
        for c in &state.chats {
            if c.display_name().to_lowercase().contains(&query) {
                let row = adw::ActionRow::builder()
                    .title(c.display_name())
                    .subtitle(&c.subtitle)
                    .use_markup(false)
                    .activatable(true)
                    .build();
                let id = c.id.clone();
                let weak = Rc::downgrade(self);
                row.connect_activated(move |_| {
                    if let Some(s) = weak.upgrade() {
                        s.select_chat(&id)
                    }
                });
                self.append_search_row(&row);
            }
            if owner.is_empty() {
                for m in &c.messages {
                    if m.content_text().to_lowercase().contains(&query) {
                        self.append_search_match(c, m);
                    }
                }
            }
        }
        drop(state);
        if owner.is_empty() {
            self.empty_search_status();
            return;
        }
        self.load_search_matches();
    }
    fn load_search_matches(self: &Rc<Self>) {
        let revision = self.search_revision.get();
        let query = self.search.text().to_lowercase();
        let owner = self.state.borrow().account.clone();
        if query.trim().is_empty()
            || owner.is_empty()
            || self.pages.visible_child_name().as_deref() != Some("search")
        {
            return;
        }
        let mut child = self.search_page.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if matches!(
                widget.widget_name().as_str(),
                "archive-search-progress" | "archive-search-errors"
            ) {
                self.search_page.remove(&widget);
            }
        }
        let progress = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        progress.set_widget_name("archive-search-progress");
        let spinner = gtk::Spinner::builder()
            .spinning(true)
            .halign(gtk::Align::Center)
            .build();
        progress.append(&spinner);
        progress.append(&gtk::Label::new(Some("Searching message history…")));
        self.search_page.append(&progress);
        let weak = Rc::downgrade(self);
        let generation = self.generation.get();
        glib::MainContext::default().spawn_local(async move {
            let Some(ui) = weak.upgrade() else { return };
            let account = owner.clone();
            let matches = ui
                .store
                .read_snapshot(move |store| store.search_archive(&account, &query))
                .await;
            let state = ui.state.borrow();
            if ui.generation.get() != generation
                || state.account != owner
                || ui.search_revision.get() != revision
            {
                return;
            }
            match matches {
                Ok(matches) => {
                    let count=matches.len();
                    for (peer, message) in matches {
                        if let Some(chat) = state.chats.iter().find(|c| c.jid == peer)
                            && ui.search_result_keys.borrow_mut().insert(format!("{peer}\n{}",message.id)) {
                            ui.append_search_match(chat, &message);
                        }
                    }
                    let next=state.chats.iter().filter(|chat| chat.jid!=owner && !chat.jid.is_empty() && (!chat.group || chat.room_joined))
                        .find(|chat| !ui.search_history_failed.borrow().contains(&chat.jid) && !ui.history_pages.borrow().get(&chat.jid).is_some_and(|(_,complete)|*complete))
                        .map(|chat|chat.jid.clone());
                    drop(state);
                    if count<100 && ui.online.get() {
                        if ui.history_pending.borrow().is_empty() {
                            if let Some(peer)=next {ui.request_server_history(&peer);}
                        }
                        if !ui.history_pending.borrow().is_empty() {return;}
                    }
                    if progress.parent().is_some() {ui.search_page.remove(&progress);}
                    if !ui.search_history_failed.borrow().is_empty() {
                        let warning=gtk::Label::new(Some("Some server history is unavailable. Showing the messages that could be searched."));
                        warning.set_wrap(true);warning.set_widget_name("archive-search-errors");ui.search_page.append(&warning);
                    }
                    ui.empty_search_status();
                }
                Err(_) => {if progress.parent().is_some(){ui.search_page.remove(&progress);}ui.notice("History search could not be loaded");},
            }
        });
    }
    fn append_search_match(self: &Rc<Self>, chat: &Chat, message: &Message) {
        let row = adw::ActionRow::builder()
            .title(message.preview())
            .subtitle(format!(
                "{} · {} · {}",
                chat.name, message.author, message.time
            ))
            .title_lines(2)
            .use_markup(false)
            .activatable(true)
            .build();
        let chat = chat.id.clone();
        let id = message.id.clone();
        let weak = Rc::downgrade(self);
        row.connect_activated(move |_| {
            if let Some(s) = weak.upgrade() {
                s.select_chat(&chat);
                s.highlight(&id);
            }
        });
        self.append_search_row(&row);
    }
    /// A row only activates inside a list box: in a plain box, clicking it does nothing.
    fn append_search_row(&self, row: &adw::ActionRow) {
        let mut child = self.search_page.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if let Some(list) = widget.downcast_ref::<gtk::ListBox>() {
                list.append(row);
                return;
            }
        }
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .valign(gtk::Align::Start)
            .css_classes(["boxed-list"])
            .build();
        list.append(row);
        self.search_page.append(&list);
    }
    fn empty_search_status(&self) {
        if self.search_page.first_child().is_none() {
            self.search_page.append(
                &adw::StatusPage::builder()
                    .title("No Results")
                    .description("Try another search")
                    .icon_name("system-search-symbolic")
                    .build(),
            );
        }
    }
    pub fn command(&self, mut c: Command) -> bool {
        if let Command::Send { peer, message, .. } = &mut c {
            self.apply_send_anyway_cooldown(peer, message);
        }
        self.session.borrow().as_ref().is_some_and(|s| s.send(c))
    }
    /// How long Send Anyway keeps applying to a room after the user chose it.
    pub(crate) const SEND_ANYWAY_COOLDOWN: Duration = Duration::from_secs(30 * 60);
    /// Whether the Send Anyway button is offered at all (Preferences > Offer Send Anyway).
    pub(crate) fn offers_send_anyway(&self) -> bool {
        self.preference("offer_send_anyway", true)
    }
    /// Within the cooldown after Send Anyway, a message to that room is sent without the members
    /// whose keys cannot be used, as the user already chose, instead of failing again.
    pub(crate) fn apply_send_anyway_cooldown(&self, peer: &str, message: &mut Message) {
        if self.send_anyway_active(peer) {
            message.skip_unreachable = true;
        }
    }
    /// Whether Send Anyway is on for `peer` right now: offered, chosen, and not yet expired.
    pub(crate) fn send_anyway_active(&self, peer: &str) -> bool {
        self.offers_send_anyway()
            && self
                .send_anyway_until
                .borrow()
                .get(peer)
                .is_some_and(|until| *until > std::time::Instant::now())
    }
    pub fn send_content(self: &Rc<Self>, value: &str, kind: &str) -> Option<String> {
        if kind == "article" {
            return self.queue_formatted_text(
                value,
                Some(crate::formatting::Markup {
                    body: value.into(),
                    markdown: true,
                    unstyled: true,
                    ..Default::default()
                }),
            );
        }
        self.send_content_attribution(value, kind, None)
    }
    pub fn send_content_attribution(
        self: &Rc<Self>,
        value: &str,
        kind: &str,
        attribution: Option<crate::forwarding::Attribution>,
    ) -> Option<String> {
        self.send_content_metadata(value, kind, attribution, None, None)
    }
    pub fn forward_content(
        self: &Rc<Self>,
        message: &Message,
        attribution: Option<crate::forwarding::Attribution>,
    ) -> Option<String> {
        let original = crate::formatting_ui::model(message);
        let displayed = original.display();
        let inline = message
            .inline_emoji
            .as_ref()
            .and_then(|e| e.without(&displayed.removed).ok());
        let markup = crate::formatting::Markup {
            body: displayed.body,
            ranges: displayed.ranges,
            mentions: displayed.mentions,
            spoiler: original.spoiler,
            markdown: original.markdown,
            unstyled: true,
        }
        .styled();
        let inline = inline.and_then(|e| crate::formatting::remap_inline(&markup, &e));
        self.send_content_metadata(
            &markup.body.clone(),
            &message.kind,
            attribution,
            Some(markup),
            inline,
        )
    }
    fn send_content_metadata(
        self: &Rc<Self>,
        value: &str,
        kind: &str,
        attribution: Option<crate::forwarding::Attribution>,
        formatting: Option<crate::formatting::Markup>,
        inline: Option<crate::packs::InlineEmoji>,
    ) -> Option<String> {
        let live = !self.state.borrow().account.is_empty();
        if live && (kind != "text" || !self.online.get()) {
            self.notice(if kind != "text" {
                "Live media and rich messages are not available yet."
            } else {
                "Connect before sending. Your draft is kept."
            });
            return None;
        }
        let mode = if live {
            self.sending_mode(self.state.borrow().current())?
        } else {
            crate::encryption_policy::Mode::Plain
        };
        let Some(fingerprint) = self.fingerprint_for_send(mode) else {
            self.notice("The selected OMEMO version is not ready");
            return None;
        };
        let wire = attribution
            .as_ref()
            .map(|a| a.wire_body(value))
            .unwrap_or_else(|| value.into());
        let id = self.state.borrow_mut().send(&wire, kind)?;
        {
            let mut state = self.state.borrow_mut();
            let message = state
                .current_mut()
                .messages
                .iter_mut()
                .find(|m| m.id == id)
                .unwrap();
            message.text = value.into();
            message.forwarded = attribution;
            message.preview_spoilers = formatting
                .as_ref()
                .map(crate::formatting::Markup::spoiler_context);
            message.formatting = formatting;
            message.inline_emoji = inline;
            if live {
                message.set_encryption(mode, fingerprint);
            }
            if kind == "text" {
                message.poll = None;
                message.poll_source = crate::polls::Source::None;
                message.poll_tally = None;
            }
            message.hydrate_compatibility();
        }
        if live {
            let state = self.state.borrow();
            let message = state.message(&id).unwrap().clone();
            let peer = state.current().jid.clone();
            drop(state);
            if !self.persist_current(Some(&message)) {
                self.state
                    .borrow_mut()
                    .current_mut()
                    .messages
                    .retain(|m| m.id != id);
                return None;
            }
            let wire = message.wire_id.clone();
            if !self.command(Command::Send {
                peer,
                message,
                quote: String::new(),
            }) {
                let peer = self.state.borrow().current().jid.clone();
                self.delivery(&peer, &wire, "failed");
                return None;
            }
        }
        self.render_messages(true);
        self.refresh_chats(None);
        Some(id)
    }
    pub(crate) fn set_composer_send_hint(&self, hidden: bool) {
        self.composer_placeholder
            .set_opacity(if hidden { 0. } else { 1. });
    }
    pub fn send(self: &Rc<Self>) {
        let value = self.composer_text();
        if value.trim().is_empty() && self.attachments.borrow().is_empty() {
            return;
        }
        // Client commands such as /neofetch are handled here and never queued or sent.
        if self.attachments.borrow().is_empty() && self.run_client_command(&value) {
            return;
        }
        if !self.state.borrow().account.is_empty() {
            let files = self.attachments.borrow().clone();
            if files.is_empty() {
                self.queue_text(&value);
            } else {
                // Compressing or removing metadata first, when the message has media.
                self.send_attachments(files, &value);
            }
            return;
        }
        let files = self.attachments.borrow().clone();
        let reply = self.replying.borrow().clone();
        self.choose_sending(move |ui, mode| {
            if ui.composer_text() == value
                && *ui.replying.borrow() == reply
                && *ui.attachments.borrow() == files
            {
                ui.send_with_mode(&value, mode);
            }
        });
    }
    fn send_with_mode(self: &Rc<Self>, value: &str, mode: crate::encryption_policy::Mode) {
        let reply = self
            .replying
            .borrow()
            .as_ref()
            .and_then(|id| self.active_message(id));
        let live = !self.state.borrow().account.is_empty();
        if live && !self.online.get() {
            self.notice("Connect before sending. Your draft is kept.");
            return;
        }
        let fingerprint = if live {
            let Some(fingerprint) = self.fingerprint_for_send(mode) else {
                self.notice("The selected OMEMO version is not ready. Your draft is kept.");
                return;
            };
            fingerprint
        } else {
            String::new()
        };
        let files_sent = live && !self.attachments.borrow().is_empty();
        if files_sent && !self.send_files(value, mode) {
            return;
        }
        let authored = self.composer_formatting().trim().styled();
        if !files_sent && !value.trim().is_empty() {
            let Some(id) = self.state.borrow_mut().send(&authored.body, "text") else {
                return;
            };
            let mut state = self.state.borrow_mut();
            let peer = state.current().jid.clone();
            let group = state.current().group;
            let owner = state.account.clone();
            let message = state
                .current_mut()
                .messages
                .iter_mut()
                .find(|m| m.id == id)
                .unwrap();
            message.formatting = Some(authored.clone());
            message.preview_spoilers = Some(authored.spoiler_context());
            if live {
                message.set_encryption(mode, fingerprint);
            }
            if let Some(ref r) = reply {
                message.reply = format!("{} · {}", r.author, r.reply_preview());
                message.reply_id = if live {
                    crate::message_actions::stanza_reference(r).unwrap_or_default()
                } else {
                    r.id.clone()
                };
                message.reply_to = if group {
                    crate::message_actions::room_reply_address(r, &peer)
                } else if r.own {
                    owner
                } else {
                    peer.clone()
                };
            }
            let message = message.clone();
            drop(state);
            if !live && self.attachments.borrow().is_empty() {
                self.animate_sent_text(&id);
            }
            if live {
                if !self.persist_current(Some(&message)) {
                    self.state
                        .borrow_mut()
                        .current_mut()
                        .messages
                        .retain(|m| m.id != id);
                    return;
                }
                self.command(Command::Send {
                    peer,
                    message,
                    quote: reply.map(|r| r.preview()).unwrap_or_default(),
                });
            }
        }
        if !live {
            let files = self.attachments.borrow().clone();
            for file in files {
                self.state.borrow_mut().send(
                    file.basename()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .as_ref(),
                    "file",
                );
            }
        }
        self.loading.set(true);
        self.composer.buffer().set_text("");
        self.composer_spoiler.set_state(&false.to_variant());
        self.loading.set(false);
        self.attachments.borrow_mut().clear();
        clear(&self.chips);
        self.chips.set_visible(false);
        self.reset_send_modes();
        self.cancel_reply();
        self.update_send_button();
        self.save_draft();
        self.render_messages(true);
        self.refresh_chats(None);
    }
    pub fn update_reply(&self) {
        let reply = self
            .replying
            .borrow()
            .as_ref()
            .and_then(|id| self.active_message(id));
        if let Some(m) = reply {
            self.reply_label.set_text(&format!(
                "Reply to {} · {}",
                m.author,
                m.preview().chars().take(60).collect::<String>()
            ));
            self.reply_bar.set_reveal_child(true);
        } else {
            self.reply_bar.set_reveal_child(false)
        }
    }
    pub fn cancel_reply(&self) {
        self.replying.borrow_mut().take();
        self.reply_bar.set_reveal_child(false);
        if !self.loading.get() {
            self.save_draft()
        }
    }
    pub fn update_mode(&self) {
        let live = !self.state.borrow().account.is_empty();
        self.update_history_spinner();
        self.stories.set_visible(true);
        for name in [
            "wallet",
            "spaces",
            "developer",
            "call",
            "article",
            "location",
            "payment",
        ] {
            if let Some(a) = self
                .window
                .lookup_action(name)
                .and_downcast::<gio::SimpleAction>()
            {
                a.set_enabled(!live)
            }
        }
        if let Some(action) = self
            .window
            .lookup_action("poll")
            .and_downcast::<gio::SimpleAction>()
        {
            action.set_enabled(!live || self.online.get());
        }
        for (name, t) in self.media_toggles.borrow().iter() {
            t.set_enabled(
                matches!(name.as_str(), "emoji" | "stickers" | "gifs") || name == "monero" || !live,
            )
        }
        if self
            .media_stack
            .visible_child_name()
            .as_deref()
            .is_some_and(|name| {
                self.media_toggles
                    .borrow()
                    .get(name)
                    .is_none_or(|t| !t.is_enabled())
            })
        {
            self.media_stack.set_visible_child_name("emoji")
        }
    }
    pub fn on_welcome(&self) -> bool {
        self.shell.visible_child_name().as_deref() == Some("welcome")
    }
    pub fn show_main(&self) {
        self.shell.set_visible_child_name("main");
    }
    pub fn show_welcome(&self) {
        self.shell.set_visible_child_name("welcome");
        self.welcome_account.borrow_mut().take();
        self.show_welcome_status("", false, false);
    }
    fn show_welcome_status(&self, status: &str, connecting: bool, error: bool) {
        self.welcome_status.set_text(status);
        self.welcome_status.set_visible(!status.is_empty());
        if error {
            self.welcome_status.add_css_class("error");
        } else {
            self.welcome_status.remove_css_class("error");
        }
        self.welcome_progress.set_spinning(connecting);
        self.welcome_progress.set_visible(connecting);
        self.welcome_cancel.set_visible(connecting);
        self.welcome_sign_in.set_visible(!connecting);
        self.welcome_register.set_visible(!connecting);
        self.welcome_sign_in
            .set_label(if error { "Try Again" } else { "Sign In" });
    }
    pub fn activate_state(self: &Rc<Self>, mut state: State) {
        self.saved_rows.borrow_mut().clear();
        // Rosters belong to the previous account's rooms.
        self.room_rosters.borrow_mut().clear();
        self.contact_status.borrow_mut().clear();
        if self.participants.take().is_some() && self.media_mode.borrow().as_str() == "participants"
        {
            self.utility.set_show_sidebar(false);
        }
        let visible_sidebar = self
            .utility
            .shows_sidebar()
            .then(|| {
                let mode = self.media_mode.borrow();
                matches!(mode.as_str(), "info" | "shared-media").then(|| mode.clone())
            })
            .flatten();
        if visible_sidebar.is_some() {
            self.utility.set_sidebar(gtk::Widget::NONE);
        }
        self.stop_uploads();
        self.recent_timelines.borrow_mut().clear();
        self.rendered_rows.replace(Default::default());
        self.bubbles.borrow_mut().clear();
        while let Some(row) = self.timeline.first_child() {
            self.timeline.remove(&row);
        }
        self.timeline.set_opacity(0.);
        self.images.borrow_mut().clear();
        self.avatars.borrow_mut().clear();
        self.clear_legacy_room_pins(&mut state);
        for chat in &mut state.chats {
            for m in &mut chat.messages {
                if let Some(draft) = &mut m.upload {
                    if m.delivery == "sending" {
                        m.delivery = "failed".into();
                        draft.error = Some("Upload interrupted. Retry to send.".into());
                    }
                }
            }
        }
        self.downloads.borrow_mut().clear();
        self.save_draft();
        if self.state.borrow().account.is_empty() && !self.on_welcome() {
            self.demo.replace(self.state.borrow().clone());
        }
        self.session.borrow_mut().take();
        self.login_secret.borrow_mut().take();
        self.send_queue.borrow_mut().clear_notices();
        self.generation.set(self.generation.get() + 1);
        self.online.set(false);
        self.crypto.replace(Default::default());
        self.legacy_crypto.replace(Default::default());
        if let Some(audio) = self
            .active_audio
            .borrow_mut()
            .take()
            .and_then(|a| a.upgrade())
        {
            audio.media.pause();
        }
        self.profile_cache.borrow_mut().clear();
        self.profile_controls.borrow_mut().take();
        if let Some(popup) = self.active_profile.borrow_mut().take() {
            popup.popdown();
            if popup.parent().is_some() {
                popup.unparent();
            }
        }
        self.pq_crypto.replace(Default::default());
        self.pq_reviews.borrow_mut().clear();
        self.encryption_checks.borrow_mut().clear();
        self.security_widgets.borrow_mut().take();
        self.contact_access_widgets.borrow_mut().take();
        self.link_preview_jobs.borrow_mut().cancel();
        self.read_ui.replace(Default::default());
        self.review_request.borrow_mut().take();
        if let Some(library) = self.pack_library.borrow_mut().take() {
            library.cancel();
        }
        self.pack_pages.borrow_mut().clear();
        if let Some(library) = self.gif_library.borrow_mut().take() {
            library.cancel();
        }
        self.gif_page.borrow_mut().take();
        self.clear_composer_inline_emoji();
        self.status.replace("Disconnected".into());
        let dialogs = std::mem::take(&mut *self.dialogs.borrow_mut());
        for d in dialogs {
            d.close();
        }
        let media = self.active_media.borrow().clone();
        if let Some(v) = media {
            v.close_immediate()
        }
        let story = self.active_story.borrow().clone();
        if let Some(v) = story {
            v.close()
        }
        self.local_contacts.borrow_mut().clear();
        self.local_contact_avatars.borrow_mut().clear();
        self.state.replace(state);
        self.reload_contact_details();
        self.load_favorite_orders();
        self.load_blocking_cache();
        if self.media_initialized.get() {
            self.rebuild_pack_library();
            self.rebuild_gif_library();
            self.refresh_monero_sidebar();
        }
        self.timeline_scope_changed();
        self.history_pages.borrow_mut().clear();
        self.history_pending.borrow_mut().clear();
        self.archive_sync.take();
        self.typing.borrow_mut().clear();
        self.rebuild_folders();
        self.refresh_chats(None);
        self.refresh_stories();
        self.load_current();
        match visible_sidebar.as_deref() {
            Some("info") => self.show_info(),
            Some("shared-media") => self.shared_media(),
            _ => {}
        }
        self.update_mode();
        if !self.on_welcome() {
            let _ = self
                .store
                .set_pref("active_account", &self.state.borrow().account);
        }
    }
    pub fn connect_account(self: &Rc<Self>, config: Account, password: String) {
        self.start_account(config, password, true);
    }
    fn start_account(self: &Rc<Self>, config: Account, password: String, remember: bool) {
        self.save_draft();
        let onboarding = self.on_welcome();
        if !onboarding && self.store.save_account(&config).is_err() {
            self.notice("Account storage is unavailable");
            return;
        }
        let state = if onboarding {
            State::live(&config.jid, vec![])
        } else if self.state.borrow().account == config.jid {
            self.state.borrow().clone()
        } else {
            self.store.load_windowed(&config.jid)
        };
        self.activate_state(state);
        if remember && !self.smoke {
            self.login_secret
                .replace(Some(zeroize::Zeroizing::new(password.clone())));
        }
        self.status.replace("Connecting…".into());
        if onboarding {
            self.welcome_account.replace(Some(config.clone()));
            self.show_welcome_status("Connecting…", true, false);
        }
        let Ok(rooms) = self.store.room_choices(&config.jid) else {
            self.notice("Saved room settings could not be read");
            return;
        };
        let session = Session::start_with_rooms(
            config,
            password,
            self.generation.get(),
            self.event_tx.clone(),
            rooms,
        );
        self.session.replace(Some(session));
        self.update_mode();
    }
    pub fn reconnect_saved(self: &Rc<Self>) {
        let owner = self.state.borrow().account.clone();
        if owner.is_empty() || self.store.pref(&format!("auto-connect:{owner}"), "true") != "true" {
            return;
        }
        let Some(config) = self
            .store
            .accounts()
            .into_iter()
            .find(|account| account.jid == owner)
        else {
            return;
        };
        let generation = self.generation.get();
        let weak = Rc::downgrade(self);
        self.status.replace("Looking up saved sign-in…".into());
        glib::MainContext::default().spawn_local(async move {
            let password = crate::credentials::load(&owner).await;
            let Some(ui) = weak.upgrade().filter(|ui| {
                ui.generation.get() == generation
                    && ui.session.borrow().is_none()
                    && ui.state.borrow().account == owner
            }) else {
                return;
            };
            match password {
                Ok(password) => ui.start_account(config, password.to_string(), false),
                Err(crate::credentials::Error::Missing) => {
                    ui.status
                        .replace("Sign in to reconnect automatically".into());
                    if ui.dialogs.borrow().is_empty() {
                        ui.login(Some(config));
                    }
                }
                Err(error) => {
                    ui.status.replace("Disconnected".into());
                    ui.notice(&format!("Could not use saved sign-in. {error}"));
                }
            }
        });
    }
    fn remember_sign_in(self: &Rc<Self>, owner: &str) {
        let Some(password) = self.login_secret.borrow_mut().take() else {
            return;
        };
        let generation = self.generation.get();
        let owner = owner.to_string();
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let result = crate::credentials::store(&owner, password).await;
            let Some(ui) = weak.upgrade().filter(|ui| {
                ui.generation.get() == generation && ui.state.borrow().account == owner
            }) else {
                return;
            };
            match result {
                Ok(()) => {
                    let _ = ui.store.set_pref(&format!("auto-connect:{owner}"), "true");
                }
                Err(error) => {
                    ui.notice(&format!("Could not save sign-in for next launch. {error}"))
                }
            }
        });
    }
    pub fn backend_event(self: &Rc<Self>, generation: u64, owner: &str, event: BackendEvent) {
        if generation != self.generation.get() || owner != self.state.borrow().account {
            return;
        }
        if self.on_welcome() {
            let BackendEvent::Status {
                online,
                error,
                text,
            } = &event
            else {
                return;
            };
            if !online {
                if *error {
                    self.session.borrow_mut().take();
                    self.login_secret.borrow_mut().take();
                    self.generation.set(self.generation.get() + 1);
                }
                self.show_welcome_status(text, !error, *error);
                return;
            }
            let config = self.welcome_account.borrow().clone();
            if config.is_none_or(|config| self.store.save_account(&config).is_err()) {
                self.session.borrow_mut().take();
                self.login_secret.borrow_mut().take();
                self.generation.set(self.generation.get() + 1);
                self.show_welcome_status("Account storage is unavailable", false, true);
                return;
            }
            let _ = self.store.set_pref("active_account", owner);
            self.welcome_account.borrow_mut().take();
            self.show_main();
        }
        let local_delivery = match &event {
            BackendEvent::Sent { peer, id } => Some((peer, id, "sent")),
            BackendEvent::Receipt { peer, id } => Some((peer, id, "delivered")),
            BackendEvent::Failed { peer, id, .. } => Some((peer, id, "failed")),
            BackendEvent::Uncertain { peer, id } => Some((peer, id, "uncertain")),
            _ => None,
        };
        if let Some((peer, id, status)) = local_delivery {
            match self
                .store
                .local_retraction_delivery(owner, peer, id, status)
            {
                Ok(true) => {
                    if matches!(status, "failed" | "uncertain") {
                        self.notice("Messages were deleted locally. Some removal requests failed or delivery is uncertain.");
                    }
                    return;
                }
                Err(_) => {
                    self.notice("Removal request status could not be saved");
                    return;
                }
                Ok(false) => {}
            }
        }
        match event {
            BackendEvent::Status {
                online,
                error,
                text,
            } => {
                self.connection_feedback(owner, online, error, &text);
                if !online {
                    self.send_queue.borrow_mut().clear_notices();
                    self.encryption_checks.borrow_mut().clear();
                    self.update_encryption_check();
                    self.encryption_revision
                        .set(self.encryption_revision.get().wrapping_add(1));
                    self.legacy_crypto.borrow_mut().ready = false;
                    self.pq_crypto.borrow_mut().ready = false;
                    self.history_pages.borrow_mut().clear();
                    self.history_pending.borrow_mut().clear();
                    self.archive_sync.take();
                    self.update_history_spinner();
                }
                self.online.set(online);
                self.status.replace(text.clone());
                if !online {
                    self.crypto.borrow_mut().ready = false;
                    self.update_crypto_controls();
                    self.typing.borrow_mut().clear();
                    let mut s = self.state.borrow_mut();
                    for c in &mut s.chats {
                        if c.group {
                            c.subtitle = "Disconnected".into();
                        } else if c.jid != owner {
                            c.subtitle.clear();
                        }
                        c.room_joined = false;
                        c.room_can_send = false;
                        for m in &mut c.messages {
                            if m.delivery == "sending" {
                                m.delivery = "uncertain".into()
                            }
                        }
                    }
                }
                if !online {
                    self.update_chat_subtitle();
                    let _ = self.store.interrupt_messages(owner);
                    let _ = self.store.interrupt_actions(owner);
                    let peers: Vec<_> = self
                        .state
                        .borrow()
                        .chats
                        .iter()
                        .map(|c| c.jid.clone())
                        .collect();
                    for peer in peers {
                        if self.store.reconcile_actions(owner, &peer).unwrap_or(false) {
                            self.sync_actions(owner, &peer);
                        }
                    }
                }
                self.update_mode();
                self.refresh_contact_access();
                if online {
                    if !self.startup_history_started.replace(true) {
                        self.archive_sync.borrow_mut().startup_peer =
                            Some(self.state.borrow().current().jid.clone());
                    }
                    self.reconnect_local_retractions();
                    self.flush_send_queue();
                    self.prepare_loaded_link_previews();
                    self.room_sync_retry.borrow_mut().clear();
                    self.sync_room_bookmarks();
                    self.remember_sign_in(owner);
                    self.fetch_latest_history();
                    self.refresh_live_stories(None);
                } else if error {
                    self.login_secret.borrow_mut().take();
                }
            }
            BackendEvent::Roster(update) => {
                let mut resolved = Vec::new();
                let mut s = self.state.borrow_mut();
                if update.full {
                    for chat in &mut s.chats {
                        if !chat.group {
                            chat.contact = false;
                        }
                    }
                }
                for item in update.items {
                    if matches!(item.subscription.as_str(), "from" | "both") {
                        resolved.push(item.jid.clone());
                    }
                    let c = s.chat_for(&item.jid);
                    if !item.name.is_empty() {
                        c.name = item.name;
                    }
                    c.contact = item.subscription != "remove" && !c.group && c.jid != owner;
                }
                drop(s);
                self.apply_local_contact_names();
                self.clear_contact_requests(&resolved);
                self.refresh_contact_access();
                self.refresh_live_stories(None);
            }
            BackendEvent::StoriesChanged { owner } => self.refresh_live_stories(Some(owner)),
            BackendEvent::ContactAccessError(error) => self.notice(&error),
            BackendEvent::BlockingChanged(snapshot) => {
                self.blocking_snapshot.replace(snapshot);
                self.enforce_blocked_uploads();
                self.blocking_error.borrow_mut().take();
                self.refresh_blocking_ui();
            }
            BackendEvent::RoomBookmarks(bookmarks) => {
                if self
                    .store
                    .reconcile_room_choices(owner, &bookmarks)
                    .is_err()
                {
                    self.notice("Saved room settings could not be updated");
                }
                let mut state = self.state.borrow_mut();
                for bookmark in bookmarks {
                    let room = state.chat_for(&bookmark.jid);
                    room.room_autojoin = Some(bookmark.autojoin);
                    room.room_nick = bookmark.nick.clone();
                    room.group = true;
                    room.contact = false;
                    room.name = if bookmark.name.is_empty() {
                        bookmark.jid
                    } else {
                        bookmark.name
                    };
                }
                drop(state);
                // Restore the visible room even when its bookmark does not autojoin.
                // Wait for bookmark loading so imported room passwords/nicknames are available.
                self.resume_current_chat();
            }
            BackendEvent::RoomPresence(presence) => {
                if !presence.joined {
                    self.typing
                        .borrow_mut()
                        .retain(|(peer, _), _| peer != &presence.jid);
                }
                let mut state = self.state.borrow_mut();
                let room = state.chat_for(&presence.jid);
                room.group = true;
                room.contact = false;
                room.room_joined = presence.joined;
                room.room_can_send = presence.can_send;
                room.subtitle = presence.detail;
                let active = state.current().jid == presence.jid;
                drop(state);
                if active && self.pages.visible_child_name().as_deref() == Some("chat") {
                    self.show_chat();
                    self.sync_participants();
                }
                if presence.joined {
                    if active {
                        self.fetch_latest_history();
                    }
                    self.release_upload_captions();
                }
            }
            BackendEvent::RoomRoster { room, participants } => {
                self.room_roster_changed(&room, participants)
            }
            BackendEvent::RoomError(error) => self.notice(&error),
            BackendEvent::CryptoStatus(status) => {
                self.crypto.replace(status);
                self.update_crypto_controls();
                self.update_mode();
                self.flush_send_queue();
            }
            BackendEvent::PqCrypto(status) => {
                let became_ready = status.ready && !self.pq_crypto.borrow().ready;
                self.pq_crypto.replace(status);
                if became_ready {
                    self.encryption_revision
                        .set(self.encryption_revision.get().wrapping_add(1));
                    for chat in &mut self.state.borrow_mut().chats {
                        if chat.encryption_preference()
                            == crate::encryption_policy::Preference::Automatic
                        {
                            chat.automatic_encryption = None;
                        }
                    }
                }
                self.update_crypto_controls();
                self.update_mode();
                self.flush_send_queue();
            }
            BackendEvent::PqDevices { peer, devices } => {
                self.pq_reviews.borrow_mut().insert(peer.clone(), devices);
                self.handle_pq_review(&peer);
            }
            BackendEvent::AvatarChanged { peer, hint } => {
                self.profile_cache.borrow_mut().remove(&peer);
                self.avatars.borrow_mut().invalidate(&peer, hint);
                return;
            }
            BackendEvent::LegacyStatus(status) => {
                self.legacy_crypto.replace(status);
                self.update_crypto_controls();
                self.release_upload_captions();
                self.flush_send_queue();
            }
            BackendEvent::LegacyReview { peer, rows, errors } => {
                self.handle_device_review(
                    &peer,
                    crate::encryption_policy::Mode::Legacy,
                    rows,
                    errors,
                );
            }
            BackendEvent::CryptoReview { peer, rows, errors } => {
                self.handle_device_review(
                    &peer,
                    crate::encryption_policy::Mode::Omemo2,
                    rows,
                    errors,
                );
            }
            BackendEvent::CryptoError { peer, text } => {
                let title = format!("{peer}: {text}");
                self.notice_resolving_authorization(&text, title);
            }
            BackendEvent::InlineEmoji { peer, id, emoji } => {
                if self
                    .store
                    .restore_inline_emoji(owner, &peer, &id, &emoji)
                    .unwrap_or(false)
                {
                    let mut state = self.state.borrow_mut();
                    if let Some(message) = state
                        .chats
                        .iter_mut()
                        .find(|chat| chat.jid == peer)
                        .and_then(|chat| chat.messages.iter_mut().find(|message| message.id == id))
                        .filter(|message| {
                            message.inline_emoji.is_none() && message.text == emoji.body
                        })
                    {
                        message.inline_emoji = Some(emoji);
                    }
                    let active = state.current().jid == peer;
                    drop(state);
                    if active {
                        self.render_messages(false);
                    }
                }
                // The scoped update above is already durable; do not rewrite the loaded history.
                self.queue_chat_refresh();
                return;
            }
            BackendEvent::PreviewSpoilers { peer, id, context } => {
                if self
                    .store
                    .restore_preview_spoilers(owner, &peer, &id, &context)
                    .unwrap_or(false)
                {
                    let mut state = self.state.borrow_mut();
                    if let Some(message) = state
                        .chats
                        .iter_mut()
                        .find(|chat| chat.jid == peer)
                        .and_then(|chat| chat.messages.iter_mut().find(|message| message.id == id))
                        .filter(|message| {
                            message.preview_spoilers.is_none() && context.matches(&message.text)
                        })
                    {
                        message.preview_spoilers = Some(context);
                    }
                    let active = state.current().jid == peer;
                    drop(state);
                    if active {
                        self.render_messages(false);
                    }
                }
                // The scoped update above is already durable; do not rewrite the loaded history.
                self.queue_chat_refresh();
                return;
            }
            BackendEvent::CryptoAliases {
                legacy_sticker,
                legacy_reply,
                markable_id,
                peer,
                own,
                id,
                aliases,
            } => {
                let saved = self
                    .store
                    .merge_aliases(owner, &peer, own, &id, &aliases)
                    .and_then(|_| {
                        if !markable_id.is_empty() {
                            self.store
                                .restore_markable(owner, &peer, &id, &markable_id)?;
                        }
                        if legacy_sticker {
                            self.store.restore_legacy_sticker(owner, &peer, &id)?;
                        }
                        if let Some(reply) = legacy_reply {
                            self.store.restore_legacy_reply(owner, &peer, &id, reply)?;
                        }
                        Ok(())
                    })
                    .is_ok();
                if saved {
                    // Alias arrival is common during decryption. Reconcile only if these
                    // aliases can resolve a stored action; otherwise avoid rescanning the
                    // conversation and rebuilding its loaded message window.
                    let reconciled = self.store.actions_touch(owner, &peer, &id)
                        && self.store.reconcile_actions(owner, &peer).unwrap_or(false);
                    if reconciled {
                        self.sync_actions(owner, &peer);
                        if self.state.borrow().current().jid == peer {
                            self.render_messages(false);
                        }
                    } else if self.state.borrow().current().jid == peer
                        && let Some(message) = self.store.message(owner, &peer, &id)
                        && let Some(loaded) = self
                            .state
                            .borrow_mut()
                            .current_mut()
                            .messages
                            .iter_mut()
                            .find(|loaded| loaded.id == id)
                    {
                        *loaded = message;
                    }
                }
                // The scoped update above is already durable; do not rewrite the loaded history.
                self.archive_saved(&peer, &aliases, saved);
                self.queue_chat_refresh();
                return;
            }
            BackendEvent::EncryptedMessage {
                peer,
                message,
                historical,
                receipt_to,
                token,
            } => {
                if self.receive_message(owner, peer, message, historical, receipt_to) {
                    self.command(Command::Crypto(crate::crypto::service::Request::Accepted(
                        token,
                    )));
                }
                self.queue_chat_refresh();
                return;
            }
            BackendEvent::PqEncrypted {
                peer,
                message,
                historical,
                receipt_to,
                token,
            } => {
                if self.receive_message(owner, peer, message, historical, receipt_to) {
                    self.command(Command::PqCrypto(
                        crate::crypto::pq::service::Request::Accepted(token),
                    ));
                }
                self.queue_chat_refresh();
                return;
            }
            BackendEvent::LegacyEncryptedMessage {
                peer,
                message,
                historical,
                receipt_to,
                token,
            } => {
                if self.receive_message(owner, peer, message, historical, receipt_to) {
                    self.command(Command::Legacy(
                        crate::crypto::legacy::service::Request::Accepted(token),
                    ));
                }
                self.queue_chat_refresh();
                return;
            }
            BackendEvent::Message {
                peer,
                message,
                historical,
                receipt_to,
            } => {
                self.receive_message(owner, peer, message, historical, receipt_to);
                self.queue_chat_refresh();
                return;
            }
            BackendEvent::ContactStatus { peer, detail } => {
                match detail {
                    Some(detail) => self.contact_status.borrow_mut().insert(peer, detail),
                    None => self.contact_status.borrow_mut().remove(&peer),
                };
                return;
            }
            BackendEvent::Presence {
                peer,
                online,
                visible,
            } => {
                if visible && !online {
                    self.typing
                        .borrow_mut()
                        .retain(|(chat, _), _| chat != &peer);
                }
                let mut s = self.state.borrow_mut();
                if let Some(c) = s.chats.iter_mut().find(|c| c.jid == peer) {
                    c.subtitle = if !visible {
                        ""
                    } else if online {
                        "Online"
                    } else {
                        "Offline"
                    }
                    .into();
                }
                drop(s);
                self.update_chat_subtitle();
                self.refresh_profile_card();
                self.queue_chat_refresh();
                return;
            }
            BackendEvent::Typing {
                peer,
                sender,
                composing,
            } => {
                if composing {
                    self.typing
                        .borrow_mut()
                        .insert((peer, sender), Instant::now());
                } else {
                    self.typing.borrow_mut().remove(&(peer, sender));
                }
                self.update_chat_subtitle();
                self.update_typing_rows();
                return;
            }
            BackendEvent::SentPartially { peer, id, skipped } => {
                self.record_partial_send(owner, &peer, &id, &skipped);
            }
            BackendEvent::Uncertain { peer, id } => {
                self.delivery(&peer, &id, "uncertain");
                self.notice("Encrypted delivery is uncertain. Retrying may duplicate it.");
            }
            BackendEvent::Sent { peer, id } => {
                self.delivery(&peer, &id, "sent");
                self.release_upload_captions();
                self.prepare_loaded_link_previews();
            }
            BackendEvent::Read { peer, id } => self.receive_read_marker(owner, &peer, &id, false),
            BackendEvent::OwnRead { peer, id } => self.receive_read_marker(owner, &peer, &id, true),
            BackendEvent::Receipt { peer, id } => self.delivery(&peer, &id, "delivered"),
            BackendEvent::Failed { peer, id, reason } => {
                // Bounced typing, receipt and marker stanzas also arrive here; only one of our own
                // messages is worth a toast (edits, reactions and removals toast in `delivery`).
                let own_id = self.store.own_wire_id(owner, &peer, &id).ok().flatten();
                if own_id.is_some() {
                    let stage = if reason.starts_with("the server said") {
                        "XMPP server response"
                    } else {
                        "Message submission"
                    };
                    if self
                        .store
                        .record_message_failure(owner, &peer, &id, stage, &reason)
                        .is_err()
                    {
                        self.notice("The send error could not be saved in Message Details");
                    }
                }
                self.delivery(&peer, &id, "failed");
                let Some(own_id) = own_id else {
                    return;
                };
                self.record_failure_reason(owner, &peer, &id, &reason);
                let title = crate::text_safety::failed_send_toast(
                    &crate::message_failures::safe_detail(&reason),
                );
                self.notice_send_failure(&peer, vec![own_id], &reason, title);
            }
            BackendEvent::ArchiveEntry { peer, alias, stamp } => {
                self.archive_entry(&peer, alias, stamp);
                return;
            }
            BackendEvent::History {
                peer,
                before,
                complete,
                error,
            } => {
                self.finish_history(peer, before, complete, error);
                return;
            }
            BackendEvent::Request(peer) => {
                self.receive_contact_request(peer);
                self.refresh_contact_access();
            }
            BackendEvent::RequestCancelled(peer) => {
                self.clear_contact_request(&peer);
                self.refresh_contact_access();
            }
            BackendEvent::RoomInvitationsAccepted(rooms) => self.resolve_room_invitations(&rooms),
            BackendEvent::RoomInvitation(invitation) => {
                self.receive_room_invitation(invitation);
            }
        }
        self.persist();
        self.refresh_chats(None);
    }
    pub fn receive_message(
        self: &Rc<Self>,
        owner: &str,
        peer: String,
        mut message: Message,
        historical: bool,
        receipt_to: Option<String>,
    ) -> bool {
        if message.action.is_some() {
            let previous_reaction_target = match &message.action {
                Some(crate::message_actions::Action::React { target, .. }) => {
                    self.store.action_target(owner, &peer, target, "react").ok()
                }
                _ => None,
            };
            message.author = if message.own {
                "You".into()
            } else {
                let mut state = self.state.borrow_mut();
                let chat = state.chat_for(&peer);
                if chat.group {
                    message
                        .sender
                        .rsplit('/')
                        .next()
                        .unwrap_or(&message.sender)
                        .to_string()
                } else {
                    chat.name.clone()
                }
            };
            let visible = self.state.borrow().current().jid == peer && self.reading_current_chat();
            message.unread = matches!(
                message.action,
                Some(crate::message_actions::Action::Correct { .. })
            ) && !message.own
                && !historical
                && !visible;
            let recorded = self
                .store
                .record_action(owner, &peer, &message, &message.delivery);
            if historical
                && matches!(&recorded, Err(rusqlite::Error::InvalidQuery))
                && self.startup_archive_item(&peer, &message.aliases)
            {
                // Validation still rejects the action. Treat only this startup archive
                // item as handled so it cannot poison the remaining page.
                eprintln!("Monogram startup history: skipped a rejected message action");
                self.archive_saved(&peer, &message.aliases, true);
                return true;
            }
            let saved = recorded
                .and_then(|_| self.store.reconcile_actions(owner, &peer).map(|_| ()))
                .map_err(|error| {
                    // SQLite error codes are useful without logging SQL, addresses or content.
                    eprintln!(
                        "Monogram message action save failed: {:?}",
                        error.sqlite_error_code()
                    );
                    error
                })
                .is_ok();
            if saved {
                if !historical
                    && !message.own
                    && !visible
                    && self.preference("notifications", true)
                    && let (
                        Some(before),
                        Some(crate::message_actions::Action::React { target, emojis }),
                    ) = (&previous_reaction_target, &message.action)
                    && let Ok(after) = self.store.action_target(owner, &peer, target, "react")
                {
                    let added = Self::new_reaction_emojis(before, &after, emojis);
                    let state = self.state.borrow();
                    let chat = state.chats.iter().find(|chat| chat.jid == peer);
                    if before.own
                        && !added.is_empty()
                        && chat.is_some_and(|chat| chat.notifications == "all")
                        && let Some(app) = self.window.application()
                    {
                        let notification = gio::Notification::new(chat.unwrap().display_name());
                        let text = if self.preference("message_previews", false) {
                            format!(
                                "{} reacted {} to your message",
                                message.author,
                                added.join(" ")
                            )
                        } else {
                            "New reaction".into()
                        };
                        notification.set_body(Some(&text));
                        app.send_notification(None, &notification);
                    }
                }
                self.sync_actions(owner, &peer);
                if self.state.borrow().current().jid == peer {
                    self.render_messages(false);
                }
                if let Some(to) = receipt_to {
                    if self.preference("delivery_receipts", false) {
                        self.command(Command::Receipt {
                            peer: to,
                            id: message.wire_id,
                        });
                    }
                }
            } else {
                self.notice("Message change could not be saved");
            }
            self.archive_saved(&peer, &message.aliases, saved);
            return saved;
        }
        let visible = self.state.borrow().current().jid == peer && self.reading_current_chat();
        let incoming_id = message.id.clone();
        let incoming_aliases = message.aliases.clone();
        let known = self
            .store
            .known_message(owner, &peer, &message)
            .or_else(|| {
                self.state
                    .borrow()
                    .chats
                    .iter()
                    .find(|c| c.jid == peer)
                    .and_then(|c| {
                        c.messages.iter().find(|m| {
                            crate::storage::same_source(m, &message)
                                && m.aliases
                                    .iter()
                                    .any(|alias| message.aliases.contains(alias))
                        })
                    })
                    .map(|m| m.id.clone())
            });
        // Where a slow message spends its time. Durations only: no content or addresses.
        let started = Instant::now();
        let mut stages = Vec::new();
        let follow = self.at_message_end();
        let animate_incoming = known.is_none() && !historical && !message.own && visible && follow;
        let mut s = self.state.borrow_mut();
        let active = s.current().jid == peer;
        let c = s.chat_for(&peer);
        let new_key = message.order_key();
        let outside = !active
            || c.messages.first().is_some_and(|edge| {
                new_key < edge.order_key() && self.history_window.has_older_gap()
            })
            || c.messages
                .last()
                .is_some_and(|edge| new_key > edge.order_key() && !self.history_window.newest());
        let mut inserted = None;
        let mut message_own = message.own;
        let receipt_id = message.wire_id.clone();
        let stored_id = known.clone().unwrap_or_else(|| incoming_id.clone());
        let notify =
            known.is_none() && !visible && !message.own && !historical && c.notifications == "all";
        let notification_title = c.display_name().to_string();
        let notification_body = message.preview();
        if let Some(known) = known.clone() {
            let old = c
                .messages
                .iter()
                .find(|m| m.id == known)
                .cloned()
                .or_else(|| self.store.message(owner, &peer, &known));
            if let Some(old) = old {
                let restored_markable = !message.markable_id.is_empty()
                    && self
                        .store
                        .restore_markable(owner, &peer, &known, &message.markable_id)
                        .unwrap_or(false);
                let restored_context = message
                    .preview_spoilers
                    .as_ref()
                    .filter(|context| {
                        old.preview_spoilers.is_none()
                            && context.matches(&old.text)
                            && old.mode() == message.mode()
                            && (!old.encrypted || old.fingerprint == message.fingerprint)
                    })
                    .cloned();
                if let Some(context) = &restored_context {
                    let _ = self
                        .store
                        .restore_preview_spoilers(owner, &peer, &known, context);
                }
                let restored_emoji = message
                    .inline_emoji
                    .as_ref()
                    .filter(|emoji| {
                        old.inline_emoji.is_none()
                            && emoji.body == old.text
                            && old.mode() == message.mode()
                            && (!old.encrypted || old.fingerprint == message.fingerprint)
                    })
                    .cloned();
                if let Some(emoji) = &restored_emoji {
                    let _ = self.store.restore_inline_emoji(owner, &peer, &known, emoji);
                }
                message_own = old.own;
                if old.unavailable && !message.unavailable {
                    message.id = known.clone();
                    message.own = old.own;
                    message.author = old.author;
                    message.timestamp = old.timestamp;
                    message.time = old.time;
                    message.unread = old.unread;
                    for alias in old.aliases {
                        if !message.aliases.contains(&alias) {
                            message.aliases.push(alias);
                        }
                    }
                    if let Some(row) = c.messages.iter_mut().find(|m| m.id == known) {
                        *row = message;
                    } else {
                        inserted = Some(message.id.clone());
                        c.messages.push(message);
                        c.messages.sort_by(|a, b| a.order_key().cmp(&b.order_key()));
                    }
                } else if let Some(old) = c.messages.iter_mut().find(|m| m.id == known) {
                    if restored_markable {
                        old.markable_id = message.markable_id.clone();
                    }
                    if let Some(emoji) = restored_emoji {
                        old.inline_emoji = Some(emoji);
                    }
                    if let Some(context) = restored_context {
                        old.preview_spoilers = Some(context);
                    }
                    if old.own && message.own && message.legacy_room_sender.is_some() {
                        old.sender = message.sender.clone();
                        old.legacy_room_sender = message.legacy_room_sender.clone();
                    }
                    for alias in &incoming_aliases {
                        if !old.aliases.contains(alias) {
                            old.aliases.push(alias.clone());
                        }
                    }
                }
            }
        } else {
            message.author = if message.own {
                "You".into()
            } else if c.group && !message.author.is_empty() {
                message.author
            } else {
                c.name.clone()
            };
            if !message.reply_id.is_empty() {
                if let Some(target) =
                    self.store
                        .resolve_reply(owner, &peer, &message.reply_to, &message.reply_id)
                {
                    message.reply = format!("{} · {}", target.author, target.reply_preview())
                } else if message.reply.is_empty() {
                    message.reply = "Original message is not loaded".into()
                }
            }
            message.unread = false;
            if !visible && !message.own && (!historical || self.missed_message(&peer, &message)) {
                c.unread += 1;
                message.unread = true;
            }
            inserted = Some(message.id.clone());
            c.messages.push(message);
            c.messages.sort_by(|a, b| a.order_key().cmp(&b.order_key()));
        }
        let follow =
            active && follow && (!historical || !self.history_pages.borrow().contains_key(&peer));
        c.remember_latest();
        let changed = inserted
            .as_ref()
            .or(known.as_ref())
            .and_then(|id| c.messages.iter().find(|message| &message.id == id));
        stages.push(("lookup", started.elapsed()));
        let mut saved = self.store.save_chat_message(owner, c, changed).is_ok();
        stages.push(("save", started.elapsed()));
        drop(s);
        if !saved {
            self.notice("Local history could not be saved. Check free space and permissions.");
        }
        if saved && active {
            self.history_window.content_changed();
        }
        if saved && outside {
            if let Some(inserted) = &inserted {
                self.state
                    .borrow_mut()
                    .chat_for(&peer)
                    .messages
                    .retain(|m| &m.id != inserted);
                if active && historical {
                    self.history_window.invalidate_older();
                }
            }
        }
        if saved {
            if let Some(id) = known {
                saved = self
                    .store
                    .merge_aliases(owner, &peer, message_own, &id, &incoming_aliases)
                    .is_ok();
            }
        }
        if saved {
            if let Some(to) = receipt_to {
                if self.preference("delivery_receipts", false) {
                    self.command(Command::Receipt {
                        peer: to,
                        id: receipt_id,
                    });
                }
            }
        }
        stages.push(("aliases", started.elapsed()));
        if saved && self.store.actions_touch(owner, &peer, &stored_id) {
            let reconciled = self.store.reconcile_actions(owner, &peer);
            stages.push(("reconcile", started.elapsed()));
            match reconciled {
                Ok(true) => self.sync_actions(owner, &peer),
                Ok(false) => {}
                Err(_) => {
                    self.notice("Message changes could not be reconciled");
                    saved = false;
                }
            }
        }
        stages.push(("sync", started.elapsed()));
        if saved
            && notify
            && self
                .store
                .message(owner, &peer, &incoming_id)
                .is_some_and(|m| !m.retracted)
            && self.preference("notifications", true)
        {
            if let Some(app) = self.window.application() {
                let notification = gio::Notification::new(&notification_title);
                notification.set_body(Some(if self.preference("message_previews", false) {
                    &notification_body
                } else {
                    "New message"
                }));
                app.send_notification(None, &notification);
            }
        }
        if active && (!outside || inserted.is_none()) {
            if saved && animate_incoming {
                self.animate_received_message(&incoming_id);
            }
            self.render_messages(follow)
        } else if active {
            self.schedule_history_maintenance();
        }
        if saved && active {
            self.mark_visible_chat_read();
        }
        if started.elapsed() >= Duration::from_millis(250) {
            stages.push(("render", started.elapsed()));
            let mut last = Duration::ZERO;
            let parts: Vec<_> = stages
                .into_iter()
                .map(|(name, at)| {
                    format!(
                        "{name}={}ms",
                        (at - std::mem::replace(&mut last, at)).as_millis()
                    )
                })
                .collect();
            eprintln!("Monogram slow message stages: {}", parts.join(" "));
        }
        self.archive_saved(&peer, &incoming_aliases, saved);
        saved
    }
    pub fn delivery(self: &Rc<Self>, peer: &str, id: &str, status: &str) {
        self.send_queue.borrow_mut().finish_send(peer, id);
        let owner = self.state.borrow().account.clone();
        match self.store.action_delivery(&owner, peer, id, status) {
            Ok(true) => {
                self.sync_actions(&owner, peer);
                if matches!(status, "failed" | "uncertain") {
                    self.notice(match self.store.action_for_wire(&owner, peer, id) {
                        Some(crate::message_actions::Action::React { .. }) => "Reaction failed or delivery is uncertain. Try reacting again.",
                        Some(crate::message_actions::Action::Retract { .. }) => "Message removal failed or delivery is uncertain.",
                        Some(crate::message_actions::Action::Correct { .. }) => "Message change failed or delivery is uncertain. Reopen Edit to recover its text.",
                        None => "Message change failed or delivery is uncertain.",
                    });
                }
                self.render_messages(false);
                self.refresh_chats(None);
                return;
            }
            Err(_) => {
                self.notice("Message change status could not be saved");
                return;
            }
            Ok(false) => {}
        }
        match self.store.update_delivery(&owner, peer, id, status) {
            Ok(Some(message)) => {
                let mut state = self.state.borrow_mut();
                let active = state.current().jid == peer;
                let chat = state.chat_for(peer);
                if let Some(row) = chat.messages.iter_mut().find(|m| m.id == message.id) {
                    *row = message;
                }
                chat.remember_latest();
                drop(state);
                if active {
                    self.history_window.content_changed();
                    self.render_messages(false);
                }
            }
            Ok(None) => {}
            Err(_) => self.notice("Message delivery status could not be saved"),
        }
    }
    /// Keep why the own message `id` failed on it, so Message Details can say what went wrong and the
    /// toast can stay short.
    pub(crate) fn record_failure_reason(
        self: &Rc<Self>,
        owner: &str,
        peer: &str,
        id: &str,
        reason: &str,
    ) {
        let reason = crate::text_safety::failure_reason(reason);
        match self.store.record_failure(owner, peer, id, &reason) {
            Ok(Some(message)) => {
                let mut state = self.state.borrow_mut();
                let active = state.current().jid == peer;
                let chat = state.chat_for(peer);
                if let Some(row) = chat.messages.iter_mut().find(|m| m.id == message.id) {
                    *row = message;
                }
                drop(state);
                if active {
                    self.render_messages(false);
                }
            }
            Ok(None) => {}
            Err(_) => self.notice("Could not record why this message failed"),
        }
    }
    /// Remember on the message that it went out without `skipped` room members, so its bubble and
    /// its details can say so. The list is bounded; it is shown, never acted on.
    pub(crate) fn record_partial_send(
        self: &Rc<Self>,
        owner: &str,
        peer: &str,
        id: &str,
        skipped: &[(String, String)],
    ) {
        let skipped: Vec<(String, String)> = skipped.iter().take(200).cloned().collect();
        match self.store.record_skipped(owner, peer, id, &skipped) {
            Ok(Some(message)) => {
                let mut state = self.state.borrow_mut();
                let active = state.current().jid == peer;
                let chat = state.chat_for(peer);
                if let Some(row) = chat.messages.iter_mut().find(|m| m.id == message.id) {
                    *row = message;
                }
                drop(state);
                if active {
                    self.render_messages(false);
                }
            }
            Ok(None) => {}
            Err(_) => self.notice("Could not record who this message was not sent to"),
        }
    }
    pub(crate) fn update_history_spinner(&self) {
        let state = self.state.borrow();
        let busy = !state.account.is_empty()
            && (self.history_window.busy()
                || self.rendering_messages()
                || self.history_pending.borrow().contains(&state.current().jid));
        self.history.set_visible(busy);
        self.history.set_spinning(busy);
    }
    pub(crate) fn sync_history(&self) {
        let peer = self.state.borrow().current().jid.clone();
        self.history_pages.borrow_mut().remove(&peer);
        self.request_history_page(&peer, true);
    }
    fn fetch_latest_history(&self) {
        let state = self.state.borrow();
        if state.account.is_empty() {
            return;
        }
        let peer = state.current().jid.clone();
        drop(state);
        // Fetch the latest page once per connection, not the rest of the archive.
        if !self.history_pages.borrow().contains_key(&peer) {
            self.request_server_history(&peer);
        }
    }
    pub(crate) fn request_server_history(&self, peer: &str) {
        self.request_history_page(peer, false);
    }
    fn request_history_page(&self, peer: &str, catch_up: bool) {
        if peer.is_empty() || !self.online.get() || self.history_pending.borrow().contains(peer) {
            return;
        }
        if self
            .state
            .borrow()
            .chats
            .iter()
            .any(|chat| chat.jid == peer && chat.group && !chat.room_joined)
        {
            return;
        }
        let before = match self.history_pages.borrow().get(peer) {
            Some((_, true)) => return,
            Some((before, false)) => before.clone(),
            None => String::new(),
        };
        if !self.start_history(peer, before.is_empty(), catch_up) {
            self.notice("Could not read local history progress");
            return;
        }
        if self.command(Command::History {
            peer: peer.into(),
            before,
        }) {
            self.history_pending.borrow_mut().insert(peer.into());
            self.update_history_spinner();
        }
    }
    fn new_reaction_emojis(
        before: &Message,
        after: &Message,
        selected: &std::collections::BTreeSet<String>,
    ) -> Vec<String> {
        let count = |message: &Message, emoji: &str| {
            message
                .reactions
                .iter()
                .filter_map(|value| value.rsplit_once(' '))
                .find(|(value, _)| *value == emoji)
                .and_then(|(_, count)| count.parse::<u32>().ok())
                .unwrap_or(0)
        };
        selected
            .iter()
            .filter(|emoji| count(after, emoji) > count(before, emoji))
            .cloned()
            .collect()
    }
    pub fn preference(&self, key: &str, default: bool) -> bool {
        self.store.pref(
            &format!("{key}:{}", self.state.borrow().account),
            if default { "true" } else { "false" },
        ) == "true"
    }
    pub fn quit(&self) {
        self.quitting.set(true);
        if let Some(tray) = self._tray.borrow().as_ref() {
            tray.clear_badge();
        }
        if let Some(app) = self.window.application() {
            app.quit();
        }
    }
}

#[cfg(test)]
mod blade_todo_tests {
    use super::*;
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn unread_badges_follow_unmuted_dms_rooms_read_state_and_account_mute() {
        adw::init().unwrap();
        let connection =
            gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
        let updates = Rc::new(RefCell::new(Vec::<(
            String,
            std::collections::HashMap<String, glib::Variant>,
        )>::new()));
        let received = updates.clone();
        let icon_changes = Rc::new(Cell::new(0));
        let changed = icon_changes.clone();
        let _icons = connection.subscribe_to_signal(
            None,
            Some("org.kde.StatusNotifierItem"),
            Some("NewIcon"),
            Some("/StatusNotifierItem"),
            None,
            gio::DBusSignalFlags::NONE,
            move |_| changed.set(changed.get() + 1),
        );
        let _subscription = connection.subscribe_to_signal(
            None,
            Some("com.canonical.Unity.LauncherEntry"),
            Some("Update"),
            None,
            None,
            gio::DBusSignalFlags::NONE,
            move |signal| {
                if let Some(update) = signal.parameters.get() {
                    received.borrow_mut().push(update);
                }
            },
        );
        let app = adw::Application::builder()
            .application_id("com.negzero.UnreadBadges")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        {
            let mut state = ui.state.borrow_mut();
            state.account = "alice@example.org".into();
            state.active = "dm".into();
            state.chats = vec![
                Chat {
                    id: "dm".into(),
                    unread: 2,
                    notifications: "all".into(),
                    ..Default::default()
                },
                Chat {
                    id: "room".into(),
                    group: true,
                    unread: 3,
                    notifications: "all".into(),
                    ..Default::default()
                },
                Chat {
                    id: "muted".into(),
                    group: true,
                    unread: 99,
                    notifications: "forever".into(),
                    ..Default::default()
                },
            ];
        }
        let wait_for = |count: i64| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                while glib::MainContext::default().pending() {
                    glib::MainContext::default().iteration(false);
                }
                if updates
                    .borrow()
                    .last()
                    .is_some_and(|(desktop, properties)| {
                        desktop == "application://com.negzero.MonogramDesktop.desktop"
                            && properties.get("count").and_then(|v| v.get::<i64>()) == Some(count)
                            && properties
                                .get("count-visible")
                                .and_then(|v| v.get::<bool>())
                                == Some(count > 0)
                    })
                {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "launcher never received unread count {count}; current computed {}, updates {:?}",
                    ui.tray_menu_state().unread_count,
                    updates.borrow().last().map(|(desktop, properties)| (
                        desktop.clone(),
                        properties
                            .iter()
                            .map(|(k, v)| (k.clone(), v.print(true).to_string()))
                            .collect::<Vec<_>>()
                    ))
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let icon = || {
            let reply = glib::MainContext::default()
                .block_on(connection.call_future(
                    Some(&format!(
                        "org.kde.StatusNotifierItem-{}-1",
                        std::process::id()
                    )),
                    "/StatusNotifierItem",
                    "org.freedesktop.DBus.Properties",
                    "Get",
                    Some(&("org.kde.StatusNotifierItem", "IconName").to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    2000,
                ))
                .unwrap();
            reply
                .child_value(0)
                .as_variant()
                .unwrap()
                .get::<String>()
                .unwrap()
        };
        wait_for(104);
        assert_eq!(icon(), "monogram-chat-unread-symbolic");
        ui.window.lookup_action("tray-mute").unwrap().activate(None);
        wait_for(104);
        assert!(ui.tray_menu_state().notifications_muted);
        assert_eq!(icon(), "monogram-chat-unread-symbolic");
        ui.window.lookup_action("tray-mute").unwrap().activate(None);
        wait_for(104);
        ui.state.borrow_mut().chats[0].unread = 0;
        wait_for(102);
        ui.state.borrow_mut().chats[1].unread = 0;
        ui.state.borrow_mut().chats[2].unread = 0;
        wait_for(0);
        assert_eq!(icon(), "monogram-chat-symbolic");
        ui.state.borrow_mut().chats[0].unread = 4;
        wait_for(4);
        ui.state.borrow_mut().account.clear();
        wait_for(0);
        assert!(
            icon_changes.get() >= 3,
            "tray hosts must be told to reload the icon"
        );
        ui.state.borrow_mut().account = "alice@example.org".into();
        wait_for(4);
        ui._tray.borrow_mut().take();
        wait_for(0);
        connection.flush_sync(None::<&gio::Cancellable>).unwrap();
        while glib::MainContext::default().pending() {
            glib::MainContext::default().iteration(false);
        }
        assert!(
            !updates.borrow().last().unwrap().1["count-visible"]
                .get::<bool>()
                .unwrap()
        );
        ui.quit();
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn tray_mute_is_saved_for_only_the_current_account() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.TrayActions")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        let mute = ui
            .window
            .lookup_action("tray-mute")
            .expect("tray mute action");
        assert!(!mute.is_enabled(), "no account cannot be muted");
        ui.state.borrow_mut().account = "alice@example.org".into();
        ui.show_tray_context_menu();
        assert!(mute.is_enabled());
        mute.activate(None);
        assert_eq!(
            ui.store.pref("notifications:alice@example.org", "true"),
            "false"
        );
        assert_eq!(
            ui.store.pref("notifications:bob@example.org", "true"),
            "true"
        );
        assert_eq!(mute.state().and_then(|v| v.get::<bool>()), Some(true));
        ui.state.borrow_mut().account = "bob@example.org".into();
        mute.activate(None);
        assert_eq!(
            ui.store.pref("notifications:bob@example.org", "true"),
            "false"
        );
        mute.activate(None);
        assert_eq!(
            ui.store.pref("notifications:bob@example.org", "false"),
            "true"
        );
        assert_eq!(
            ui.store.pref("notifications:alice@example.org", "true"),
            "false"
        );
        ui.store
            .set_pref("notifications:bob@example.org", "false")
            .unwrap();
        assert!(
            ui.tray_menu_state().notifications_muted,
            "reflect changes from Preferences"
        );
        assert_eq!(mute.state().and_then(|v| v.get::<bool>()), Some(true));
        for (action, title) in [
            ("tray-new-chat", "New Conversation"),
            ("tray-preferences", "Preferences"),
        ] {
            ui.window.set_visible(false);
            ui.window.lookup_action(action).unwrap().activate(None);
            assert!(
                ui.window.is_visible(),
                "tray shortcuts must restore a hidden window"
            );
            let dialog = ui
                .window
                .visible_dialog()
                .expect("shortcut opens its dialog");
            assert_eq!(dialog.title().as_str(), title);
            dialog.force_close();
        }
        ui.state.borrow_mut().account.clear();
        ui.tray_menu_state();
        assert!(!mute.is_enabled());
        ui.quit();
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn connecting_fetches_selected_chat_latest_page_without_sweeping_or_backfilling() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.LatestPage")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        let (owner, peer) = ("me@example.org", "bob@example.org");
        ui.store
            .save_account(&Account {
                jid: owner.into(),
                host: String::new(),
                port: 5222,
                direct_tls: false,
            })
            .unwrap();
        let chat = Chat {
            jid: peer.into(),
            id: "bob".into(),
            ..Default::default()
        };
        *ui.state.borrow_mut() = State::live(owner, vec![chat.clone()]);
        ui.state.borrow_mut().chat_for("other@example.org");
        ui.store
            .save_chat_message(
                owner,
                &chat,
                Some(&Message {
                    id: "cached".into(),
                    timestamp: "2026-01-01T00:00:00Z".into(),
                    ..Default::default()
                }),
            )
            .unwrap();
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        *ui.session.borrow_mut() = Some(Session::fixture_channel(tx));
        ui.backend_event(
            ui.generation.get(),
            owner,
            BackendEvent::Status {
                online: true,
                error: false,
                text: "Connected".into(),
            },
        );
        let requests: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|c| match c {
                Command::History { peer, before } => Some((peer, before)),
                _ => None,
            })
            .collect();
        assert_eq!(
            requests,
            vec![(peer.into(), String::new())],
            "connection must fetch the selected chat, not every conversation"
        );
        ui.resume_current_chat();
        assert!(
            !std::iter::from_fn(|| commands.try_recv().ok())
                .any(|c| matches!(c, Command::History { .. })),
            "do not duplicate the pending page"
        );
        let rejected = Message {
            id: "invalid-action".into(),
            sender: "unrelated@example.org".into(),
            aliases: vec!["archive:invalid".into()],
            action: Some(crate::message_actions::Action::Correct {
                target: "cached".into(),
            }),
            ..Default::default()
        };
        ui.backend_event(
            ui.generation.get(),
            owner,
            BackendEvent::ArchiveEntry {
                peer: peer.into(),
                alias: "archive:invalid".into(),
                stamp: rejected.timestamp.clone(),
            },
        );
        assert!(
            ui.receive_message(owner, peer.into(), rejected.clone(), true, None),
            "startup should discard a rejected archived action without failing the page"
        );
        let count: i64 = ui
            .store
            .db
            .query_row("SELECT count(*) FROM action_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0, "discarded actions must never be applied");
        assert!(
            !ui.receive_message(owner, peer.into(), rejected.clone(), false, None),
            "live actions must keep normal error handling"
        );
        let received = Message {
            id: "newest".into(),
            text: "new message".into(),
            timestamp: "2026-01-02T00:00:00Z".into(),
            aliases: vec!["archive:newest".into()],
            ..Default::default()
        };
        ui.backend_event(
            ui.generation.get(),
            owner,
            BackendEvent::ArchiveEntry {
                peer: peer.into(),
                alias: "archive:newest".into(),
                stamp: received.timestamp.clone(),
            },
        );
        assert!(ui.receive_message(owner, peer.into(), received, true, None));
        assert_eq!(
            ui.store.message(owner, peer, "newest").unwrap().text,
            "new message"
        );
        ui.backend_event(
            ui.generation.get(),
            owner,
            BackendEvent::History {
                peer: peer.into(),
                before: "older".into(),
                complete: false,
                error: false,
            },
        );
        assert!(!ui.history_pending.borrow().contains(peer));
        assert_eq!(ui.history_pages.borrow().get(peer).unwrap().0, "older");
        assert!(
            !std::iter::from_fn(|| commands.try_recv().ok())
                .any(|c| matches!(c, Command::History { .. })),
            "older pages require scrolling"
        );
        ui.request_server_history(peer);
        assert!(matches!(commands.try_recv(),
            Ok(Command::History {peer: p, before}) if p == peer && before == "older"));
        ui.backend_event(
            ui.generation.get(),
            owner,
            BackendEvent::ArchiveEntry {
                peer: peer.into(),
                alias: "archive:invalid".into(),
                stamp: rejected.timestamp.clone(),
            },
        );
        assert!(
            !ui.receive_message(owner, peer.into(), rejected, true, None),
            "scroll-requested archive pages must keep normal error handling"
        );
        ui.backend_event(
            ui.generation.get(),
            owner,
            BackendEvent::Status {
                online: false,
                error: false,
                text: "Disconnected".into(),
            },
        );
        ui.backend_event(
            ui.generation.get(),
            owner,
            BackendEvent::Status {
                online: true,
                error: false,
                text: "Connected".into(),
            },
        );
        let rejected = Message {
            sender: "unrelated@example.org".into(),
            aliases: vec!["archive:reconnect".into()],
            action: Some(crate::message_actions::Action::Correct {
                target: "cached".into(),
            }),
            ..Default::default()
        };
        ui.archive_entry(peer, "archive:reconnect".into(), rejected.timestamp.clone());
        assert!(
            !ui.receive_message(owner, peer.into(), rejected, true, None),
            "reconnecting later is not startup"
        );
    }
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn startup_archive_database_failures_are_not_ignored() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.StartupSaveFailure")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        let (owner, peer) = ("me@example.org", "bob@example.org");
        ui.store
            .save_account(&Account {
                jid: owner.into(),
                host: String::new(),
                port: 5222,
                direct_tls: false,
            })
            .unwrap();
        *ui.state.borrow_mut() = State::live(
            owner,
            vec![Chat {
                jid: peer.into(),
                id: "bob".into(),
                ..Default::default()
            }],
        );
        let (tx, _commands) = tokio::sync::mpsc::unbounded_channel();
        *ui.session.borrow_mut() = Some(Session::fixture_channel(tx));
        ui.backend_event(
            ui.generation.get(),
            owner,
            BackendEvent::Status {
                online: true,
                error: false,
                text: "Connected".into(),
            },
        );
        ui.store
            .db
            .execute_batch(
                "CREATE TRIGGER reject_action BEFORE INSERT ON action_events
            BEGIN SELECT RAISE(FAIL,'disk full'); END;",
            )
            .unwrap();
        let action = Message {
            sender: peer.into(),
            aliases: vec!["archive:failed".into()],
            action: Some(crate::message_actions::Action::Correct {
                target: "original".into(),
            }),
            ..Default::default()
        };
        ui.archive_entry(peer, "archive:failed".into(), action.timestamp.clone());
        assert!(!ui.receive_message(owner, peer.into(), action, true, None));
        ui.finish_history(peer.into(), "failed".into(), true, false);
        assert!(!ui.history_pending.borrow().contains(peer));
        let count: i64 = ui
            .store
            .db
            .query_row("SELECT count(*) FROM archive_coverage", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            count, 0,
            "a real save failure must not advance the checkpoint"
        );
    }
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn archive_bridge_continues_across_cached_history() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.ArchiveBridge")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        let owner = "me@example.org";
        let peer = "bob@example.org";
        ui.store
            .save_account(&Account {
                jid: owner.into(),
                host: String::new(),
                port: 5222,
                direct_tls: false,
            })
            .unwrap();
        let chat = Chat {
            jid: peer.into(),
            id: "bob".into(),
            ..Default::default()
        };
        *ui.state.borrow_mut() = State::live(owner, vec![chat.clone()]);
        let message = |n: usize| Message {
            id: format!("m{n}"),
            text: format!("message {n}"),
            timestamp: format!("2026-01-01T00:{:02}:{:02}.000000+00:00", n / 60, n % 60),
            aliases: vec![format!("archive:{n}")],
            ..Default::default()
        };
        ui.store
            .save_chat_message(owner, &chat, Some(&message(1)))
            .unwrap();
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        *ui.session.borrow_mut() = Some(Session::fixture_channel(tx));
        ui.online.set(true);
        ui.sync_history();
        assert!(
            matches!(commands.try_recv(), Ok(Command::History {before, ..}) if before.is_empty())
        );
        let start = Instant::now();
        for n in 51..=100 {
            ui.backend_event(
                ui.generation.get(),
                owner,
                BackendEvent::ArchiveEntry {
                    peer: peer.into(),
                    alias: format!("archive:{n}"),
                    stamp: message(n).timestamp,
                },
            );
            ui.backend_event(
                ui.generation.get(),
                owner,
                BackendEvent::Message {
                    peer: peer.into(),
                    message: message(n),
                    historical: true,
                    receipt_to: None,
                },
            );
        }
        eprintln!("50 archived messages: {:?}", start.elapsed());
        ui.backend_event(
            ui.generation.get(),
            owner,
            BackendEvent::History {
                peer: peer.into(),
                before: "51".into(),
                complete: false,
                error: false,
            },
        );
        assert!(
            matches!(commands.try_recv(), Ok(Command::History {before, ..}) if before == "51"),
            "explicit sync should continue across a gap"
        );
        let entry = |n| {
            ui.backend_event(
                ui.generation.get(),
                owner,
                BackendEvent::ArchiveEntry {
                    peer: peer.into(),
                    alias: format!("archive:{n}"),
                    stamp: message(n).timestamp,
                },
            )
        };
        let save = |n| {
            ui.backend_event(
                ui.generation.get(),
                owner,
                BackendEvent::Message {
                    peer: peer.into(),
                    message: message(n),
                    historical: true,
                    receipt_to: None,
                },
            )
        };
        let finish = |before: &str, complete| {
            ui.backend_event(
                ui.generation.get(),
                owner,
                BackendEvent::History {
                    peer: peer.into(),
                    before: before.into(),
                    complete,
                    error: false,
                },
            )
        };
        for n in 1..=50 {
            entry(n);
            if n != 25 {
                save(n);
            }
        }
        finish("1", true);
        assert!(ui.history_pending.borrow().contains(peer));
        let head = || {
            ui.store
                .db
                .query_row(
                    "SELECT head FROM archive_coverage WHERE account=? AND peer=?",
                    [owner, peer],
                    |r| r.get::<_, String>(0),
                )
                .ok()
        };
        assert_eq!(head(), None);
        save(25);
        assert_eq!(head().as_deref(), Some("archive:100"));
        assert_eq!(ui.store.history(owner, peer, None, 200).len(), 100);
        let unread = || ui.state.borrow().current().unread;
        assert_eq!(unread(), 99);
        ui.history_pages.borrow_mut().clear();
        ui.request_server_history(peer);
        assert!(
            matches!(commands.try_recv(), Ok(Command::History {before, ..}) if before.is_empty())
        );
        for n in 99..=101 {
            entry(n);
            save(n);
        }
        finish("99", false);
        assert_eq!(head().as_deref(), Some("archive:101"));
        assert!(
            commands.try_recv().is_err(),
            "overlap should stop automatic paging"
        );
        assert_eq!(unread(), 100);
        assert_eq!(ui.store.history(owner, peer, None, 200).len(), 101);
        ui.history_pages.borrow_mut().clear();
        ui.archive_sync.take();
        ui.state.borrow_mut().chat_for("other@example.org");
        ui.request_server_history(peer);
        assert!(matches!(commands.try_recv(), Ok(Command::History {peer: p, ..}) if p == peer));
        assert!(commands.try_recv().is_err());
        entry(101);
        save(101);
        ui.store
            .db
            .execute_batch(
                "CREATE TRIGGER reject_message BEFORE INSERT ON messages
            WHEN NEW.id='m102' BEGIN SELECT RAISE(FAIL,'disk full'); END;",
            )
            .unwrap();
        entry(102);
        save(102);
        finish("101", false);
        assert_eq!(
            head().as_deref(),
            Some("archive:101"),
            "failed save advanced the checkpoint"
        );
        assert!(commands.try_recv().is_err(), "must not sweep other chats");
        ui.store
            .db
            .execute_batch("DROP TRIGGER reject_message")
            .unwrap();
        ui.request_server_history(peer);
        assert!(
            matches!(commands.try_recv(), Ok(Command::History {before, ..}) if before.is_empty())
        );
        entry(102);
        save(102);
        finish("102", true);
        assert_eq!(head().as_deref(), Some("archive:102"));
        assert_eq!(ui.store.history(owner, peer, None, 200).len(), 102);
        // A newly discovered chat has no previous read boundary. Fetch one
        // page, then let the user browse further without moving the head.
        let other = "other@example.org";
        let page = |n, complete| {
            for event in [
                BackendEvent::ArchiveEntry {
                    peer: other.into(),
                    alias: format!("archive:{n}"),
                    stamp: message(n).timestamp,
                },
                BackendEvent::Message {
                    peer: other.into(),
                    message: message(n),
                    historical: true,
                    receipt_to: None,
                },
                BackendEvent::History {
                    peer: other.into(),
                    before: n.to_string(),
                    complete,
                    error: false,
                },
            ] {
                ui.backend_event(ui.generation.get(), owner, event);
            }
        };
        ui.request_server_history(other);
        assert!(matches!(commands.try_recv(), Ok(Command::History {peer: p, ..}) if p == other));
        page(20, false);
        assert!(commands.try_recv().is_err());
        ui.request_server_history(other);
        assert!(matches!(commands.try_recv(), Ok(Command::History {before, ..}) if before == "20"));
        page(10, true);
        let coverage: (String, String, bool) = ui
            .store
            .db
            .query_row(
                "SELECT head,oldest,complete FROM archive_coverage WHERE account=? AND peer=?",
                [owner, other],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(coverage, ("archive:20".into(), "10".into(), true));
        assert_eq!(ui.state.borrow_mut().chat_for(other).unread, 0);
        // An alias replay must not replace unrelated in-memory messages.
        let mut pending = message(103);
        pending.text = "pending send".into();
        ui.state.borrow_mut().chat_for(peer).messages = vec![message(1), pending];
        ui.backend_event(
            ui.generation.get(),
            owner,
            BackendEvent::CryptoAliases {
                peer: peer.into(),
                id: "m1".into(),
                own: false,
                aliases: vec!["origin:restored".into()],
                markable_id: String::new(),
                legacy_sticker: false,
                legacy_reply: None,
            },
        );
        let state = ui.state.borrow();
        let rows = &state.current().messages;
        assert!(rows[0].aliases.iter().any(|a| a == "origin:restored"));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].text, "pending send");
    }
    #[test]
    fn reaction_notifications_ignore_duplicates_and_removals() {
        let before = Message {
            reactions: vec!["🔥 1".into()],
            ..Default::default()
        };
        let after = Message {
            reactions: vec!["🔥 2".into(), "🦊 1".into()],
            ..Default::default()
        };
        let selected = ["🔥".into(), "🦊".into()].into();
        assert_eq!(
            Ui::new_reaction_emojis(&before, &after, &selected),
            vec!["🔥", "🦊"]
        );
        assert!(Ui::new_reaction_emojis(&after, &after, &selected).is_empty());
        assert!(Ui::new_reaction_emojis(&after, &before, &selected).is_empty());
    }
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn archive_search_keeps_results_and_stops_after_query_cancellation() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.MonogramDesktop.ArchiveSearchFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.window.present();
        let context = glib::MainContext::default();
        let settle = |ms| {
            let until = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < until {
                context.iteration(false);
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let owner = "alice@example.org";
        let peer = "bob@example.org";
        ui.store
            .save_account(&Account {
                jid: owner.into(),
                host: String::new(),
                port: 5222,
                direct_tls: false,
            })
            .unwrap();
        let chat = Chat {
            id: "bob".into(),
            jid: peer.into(),
            name: "Bob".into(),
            ..Default::default()
        };
        {
            let mut state = ui.state.borrow_mut();
            state.account = owner.into();
            state.chats = vec![chat.clone()];
            state.active = "bob".into();
        }
        for i in 0..50 {
            ui.store
                .save_chat_message(
                    owner,
                    &chat,
                    Some(&Message {
                        id: format!("recent-{i}"),
                        text: "recent message".into(),
                        timestamp: crate::model::now(),
                        ..Default::default()
                    }),
                )
                .unwrap();
        }
        ui.pages.set_visible_child_name("search");
        ui.search.set_text("needle");
        settle(220);
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        *ui.session.borrow_mut() = Some(Session::fixture_channel(tx));
        ui.online.set(true);
        ui.history_pages.borrow_mut().clear();
        ui.history_pending.borrow_mut().clear();
        let started = Instant::now();
        ui.search_results();
        assert!(started.elapsed() < Duration::from_millis(400));
        settle(200);
        assert!(
            matches!(commands.try_recv(),Ok(Command::History{peer:target,before}) if target==peer && before.is_empty())
        );
        assert!(ui.search_result_keys.borrow().is_empty());
        ui.store
            .save_chat_message(
                owner,
                &chat,
                Some(&Message {
                    id: "older".into(),
                    text: "older needle".into(),
                    timestamp: "2026-01-01T00:00:00Z".into(),
                    ..Default::default()
                }),
            )
            .unwrap();
        ui.backend_event(
            ui.generation.get(),
            owner,
            BackendEvent::History {
                peer: peer.into(),
                before: "oldest".into(),
                complete: true,
                error: false,
            },
        );
        settle(220);
        assert!(
            ui.search_result_keys
                .borrow()
                .contains(&format!("{peer}\nolder"))
        );
        ui.history_pages
            .borrow_mut()
            .insert(peer.into(), ("oldest".into(), false));
        ui.search.set_text("not-yet-found");
        ui.search_results();
        settle(200);
        let mut requested = false;
        while let Ok(command) = commands.try_recv() {
            if matches!(command, Command::History { .. }) {
                requested = true;
            }
        }
        assert!(requested);
        ui.search.set_text("");
        ui.search_results();
        ui.backend_event(
            ui.generation.get(),
            owner,
            BackendEvent::History {
                peer: peer.into(),
                before: "other".into(),
                complete: true,
                error: false,
            },
        );
        settle(200);
        while let Ok(command) = commands.try_recv() {
            assert!(
                !matches!(command, Command::History { .. }),
                "cancelled search requested another archive page"
            );
        }
        ui.window.close();
    }
}

#[cfg(test)]
mod composer_tests {
    use super::*;

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn composer_newlines_grow_by_complete_lines_without_premature_scroll() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.ComposerNewlineFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        let css = gtk::CssProvider::new();
        css.load_from_path(crate::widgets::asset("style.css"));
        gtk::style_context_add_provider_for_display(
            &gdk::Display::default().unwrap(),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let fonts = gtk::CssProvider::new();
        gtk::style_context_add_provider_for_display(
            &gdk::Display::default().unwrap(),
            &fonts,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
        ui.window.set_default_size(900, 700);
        ui.window.present();
        ui.composer.grab_focus();
        let settle = || {
            let until = Instant::now() + Duration::from_millis(150);
            while Instant::now() < until {
                glib::MainContext::default().iteration(false);
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        settle();
        let ids = crate::native_input::command()
            .args(["search", "--name", "^Monogram$"])
            .output()
            .unwrap();
        let id = String::from_utf8(ids.stdout)
            .unwrap()
            .lines()
            .last()
            .unwrap()
            .to_owned();
        assert!(
            crate::native_input::command()
                .args(["windowfocus", "--sync", &id])
                .status()
                .unwrap()
                .success()
        );
        settle();
        let mut previous_line = 0;
        for font in [13, 20] {
            fonts.load_from_string(&format!(".composer textview {{font-size:{font}px;}}"));
            ui.composer.buffer().set_text("asd");
            ui.composer
                .buffer()
                .place_cursor(&ui.composer.buffer().end_iter());
            settle();
            settle();
            let line = ui
                .composer
                .iter_location(&ui.composer.buffer().start_iter())
                .height();
            assert!(line > previous_line);
            previous_line = line;
            let padding = ui.composer.top_margin() + ui.composer.bottom_margin();
            let mut previous_scroll = 0.;
            for lines in 1..=8 {
                let started = Instant::now();
                if lines > 1 {
                    assert!(
                        crate::native_input::command()
                            .args(["key", "--clearmodifiers", "shift+Return"])
                            .status()
                            .unwrap()
                            .success()
                    );
                    settle();
                    settle();
                }
                let expected = padding + line * lines.min(5);
                assert_eq!(
                    ui.input_scroll.height(),
                    expected,
                    "{font}px font, {lines} lines"
                );
                let adj = ui.input_scroll.vadjustment();
                assert!(
                    (adj.page_size() - f64::from(expected)).abs() < 1.,
                    "viewport must reflect the new height immediately"
                );
                let caret = ui.composer.iter_location(&ui.composer.buffer().end_iter());
                let visible = ui.composer.visible_rect();
                assert!(
                    caret.y() >= visible.y()
                        && caret.y() + caret.height() <= visible.y() + visible.height(),
                    "caret clipped at{lines} lines: {caret:?} {visible:?}"
                );
                if lines <= 5 {
                    assert_eq!(adj.value(), 0., "fitting text must not scroll or center");
                } else {
                    assert!(
                        adj.value() - previous_scroll <= f64::from(line) + 1.,
                        "one newline must not scroll farther than one line"
                    );
                    assert!(
                        visible.y() + visible.height() - caret.y() - caret.height() <= padding,
                        "caret must stay near bottom, not centered"
                    );
                }
                assert!(
                    started.elapsed() < Duration::from_millis(400),
                    "feedback exceeded400ms"
                );
                previous_scroll = adj.value();
            }
            eprintln!(
                "Composer {font}px: full {line}px lines + {padding}px padding; five-line cap and minimal caret scrolling pass"
            );
        }
        let started = Instant::now();
        ui.composer.buffer().set_text(&"x\n".repeat(10_000));
        settle();
        let line = ui
            .composer
            .iter_location(&ui.composer.buffer().start_iter())
            .height();
        assert_eq!(
            ui.input_scroll.height(),
            ui.composer.top_margin() + ui.composer.bottom_margin() + 5 * line
        );
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "large paste blocked visible feedback"
        );
        ui.window.close();
    }

    /// Inserting an emoji (a glyph from another, taller font) must not make the message box taller.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn inserting_an_emoji_does_not_resize_the_message_box() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.ComposerEmojiHeightFixture")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        let css = gtk::CssProvider::new();
        css.load_from_path(crate::widgets::asset("style.css"));
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        ui.window.set_default_size(900, 700);
        ui.window.present();
        let context = glib::MainContext::default();
        let settle = |ms: u64| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < deadline {
                context.iteration(false);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        settle(400);
        let height = |ui: &Rc<Ui>| {
            ui.input_scroll
                .measure(gtk::Orientation::Vertical, ui.composer.width())
                .1
        };
        let row = |ui: &Rc<Ui>| ui.composer.parent().map(|p| p.height()).unwrap_or(0);
        {
            let b = ui.composer.buffer();
            let pad = ui.composer.top_margin() + ui.composer.bottom_margin();
            let mut bad = 0;
            for n in 1..90usize {
                for (label, make) in [("end", 0), ("mid", 1), ("two", 2)] {
                    let base: String = "abc def ".chars().cycle().take(n).collect();
                    let t = match make {
                        0 => format!("{base}😀"),
                        1 => {
                            let h = base.len() / 2;
                            format!("{}😀{}", &base[..h], &base[h..])
                        }
                        _ => format!("{base}😀😀"),
                    };
                    b.set_text(&t);
                    settle(40);
                    let end = ui.composer.iter_location(&b.end_iter());
                    let content = end.y() + end.height().max(17);
                    let claimed = height(&ui) - pad;
                    if claimed > content + 3 || claimed + 3 < content.min(5 * 18) {
                        bad += 1;
                        if bad < 12 {
                            eprintln!(
                                "{label} n={n}: box content {claimed}px but text needs {content}px  {t:?}"
                            );
                        }
                    }
                }
            }
            // An emoji sits a pixel off the text around it; that must never read as a new line.
            assert_eq!(
                bad, 0,
                "the box is not as tall as the text it holds when emoji are present"
            );
            b.set_text("");
        }
        for text in ["", "hello", "hello wörld ÅgyQ"] {
            ui.composer.buffer().set_text(text);
            ui.composer
                .buffer()
                .place_cursor(&ui.composer.buffer().end_iter());
            settle(150);
            let (before, row_before) = (height(&ui), row(&ui));
            for emoji in ["😀", "👍🏽", "❤️", "🇷🇴", "👨‍👩‍👧‍👦", "😀😀😀"]
            {
                ui.composer.buffer().insert_at_cursor(emoji);
                settle(150);
                assert_eq!(
                    height(&ui),
                    before,
                    "{text:?} + {emoji}: the text area changed height"
                );
                assert_eq!(
                    row(&ui),
                    row_before,
                    "{text:?} + {emoji}: the message box changed height"
                );
            }
            ui.composer.buffer().set_text("");
            settle(100);
        }
    }

    /// The composer is sized by its scroll window from its content in the same layout pass
    /// (propagate_natural_height). Hand-syncing the height from an idle callback let GTK paint a
    /// frame where the text had grown but the viewport had not, and fought GTK's scroll-to-caret.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn composer_height_follows_its_content_and_caps_without_manual_syncing() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.ComposerHeightFixture")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        let css = gtk::CssProvider::new();
        css.load_from_path(crate::widgets::asset("style.css"));
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        ui.window.set_default_size(900, 700);
        ui.window.present();
        let context = glib::MainContext::default();
        let settle = |ms: u64| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < deadline {
                context.iteration(false);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        settle(400);
        let sentence = "The quick brown fox jumps over the lazy dog while the rest of the sentence keeps going on and on so that it wraps over several visual lines. ";
        let height = |ui: &Rc<Ui>| {
            ui.input_scroll
                .measure(gtk::Orientation::Vertical, ui.composer.width())
                .1
        };
        let content = |ui: &Rc<Ui>| {
            ui.composer
                .measure(gtk::Orientation::Vertical, ui.composer.width())
                .1
        };
        // A one-line (or empty) composer must stay compact: the vertical scrollbar's own minimum
        // height used to inflate it to ~58px.
        assert!(
            height(&ui) <= 34,
            "empty composer is {}px tall",
            height(&ui)
        );
        let mut lines_seen = std::collections::BTreeSet::new();
        let long = sentence.repeat(8);
        for length in [10, 70, 140, 210, 280, 360, 500, 700] {
            let text = &long[..length];
            ui.composer.buffer().set_text(text);
            settle(120);
            let expected = content(&ui);
            assert_eq!(
                height(&ui),
                expected,
                "{} chars: composer height must follow its content, capped at five lines",
                text.len()
            );
            lines_seen.insert(expected);
        }
        let cap = ui.composer.top_margin()
            + ui.composer.bottom_margin()
            + 5 * ui
                .composer
                .iter_location(&ui.composer.buffer().start_iter())
                .height();
        assert!(
            lines_seen.len() >= 4 && lines_seen.contains(&cap),
            "heights seen: {lines_seen:?}; cap={cap}"
        );
        ui.composer.buffer().set_text("");
        settle(120);
        assert!(
            height(&ui) <= 34,
            "cleared composer is {}px tall",
            height(&ui)
        );
    }
}

#[cfg(test)]
mod folder_empty_tests {
    use super::*;
    #[test]
    #[ignore = "requires private native display/keyring"]
    fn empty_folder_and_search_pages_keep_sliding() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.MonogramDesktop.EmptyFolderFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.window.set_default_size(1380, 900);
        ui.window.present();
        let context = glib::MainContext::default();
        let settle = |ms| {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < until {
                context.iteration(false);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        settle(300);
        assert!(ui.chat_stack.is_mapped());
        for chat in &mut ui.state.borrow_mut().chats {
            chat.unread = 0;
            chat.unread_mark = false;
        }
        ui.set_folder("Unread");
        let empty = ui
            .chat_stack
            .visible_child()
            .unwrap()
            .downcast::<adw::StatusPage>()
            .unwrap();
        assert_eq!(empty.title(), "No Conversations");
        assert!(
            ui.chat_stack.is_transition_running(),
            "empty destinations still slide"
        );
        settle(300);
        assert!(empty.height() > 100);
        ui.set_folder("All");
        assert!(
            ui.chat_stack.is_transition_running(),
            "leaving an empty folder still slides"
        );
        settle(300);
        ui.search.set_text("no-such-conversation-fixture");
        ui.refresh_chats(Some(true));
        let empty = ui
            .chat_stack
            .visible_child()
            .unwrap()
            .downcast::<adw::StatusPage>()
            .unwrap();
        assert_eq!(empty.title(), "No Results");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while ui.chat_stack.is_transition_running() && std::time::Instant::now() < deadline {
            context.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        settle(30);
        assert_eq!(
            ui.chat_stack.pages().n_items(),
            1,
            "old transition pages are released"
        );
        ui.preferences();
        settle(100);
        fn descendants(widget: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
            out.push(widget.clone());
            let mut child = widget.first_child();
            while let Some(w) = child {
                child = w.next_sibling();
                descendants(&w, out);
            }
        }
        let dialog = ui.window.visible_dialog().unwrap();
        let mut widgets = Vec::new();
        descendants(dialog.upcast_ref(), &mut widgets);
        let size = widgets
            .iter()
            .find_map(|w| {
                w.downcast_ref::<adw::SpinRow>()
                    .filter(|r| r.title() == "Maximum file size")
            })
            .unwrap();
        assert_eq!(size.value(), 15.);
        size.set_value(23.);
        assert_eq!(ui.auto_download_limit.get(), 23 * 1024 * 1024);
        assert_eq!(ui.store.pref("auto_download_limit_mb", ""), "23");
        let toggle = widgets
            .iter()
            .find_map(|w| {
                w.downcast_ref::<adw::SwitchRow>()
                    .filter(|r| r.title() == "Automatically download media")
            })
            .unwrap();
        assert!(toggle.is_active());
        toggle.set_active(false);
        assert!(!ui.auto_download_enabled.get());
        assert!(!size.is_sensitive());
        assert_eq!(ui.store.pref("auto_download_files", ""), "false");
        dialog.close();
        ui.window.close();
    }
}

#[cfg(test)]
mod search_result_activation_tests {
    use super::*;
    use crate::model::State;

    fn rows(widget: &gtk::Widget, out: &mut Vec<adw::ActionRow>) {
        if let Some(row) = widget.downcast_ref::<adw::ActionRow>() {
            out.push(row.clone());
            return;
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            rows(&widget, out);
        }
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn activating_a_search_result_opens_its_message() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.MonogramDesktop.SearchActivationFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        // A throwaway directory: this test must never open the person's real history.
        let state_home =
            std::env::temp_dir().join(format!("monogram-search-{}", std::process::id()));
        // SAFETY: GTK tests run alone, one per process, and no other thread has started.
        unsafe { std::env::set_var("XDG_STATE_HOME", &state_home) };
        crate::history_window_ui::tests::DISK_STORE.set(true);
        let ui = Ui::new(&app, true);
        crate::history_window_ui::tests::DISK_STORE.set(false);
        assert!(ui.store.on_disk_under(&state_home));
        let (owner, peer) = ("alice@fixture.invalid", "bob@fixture.invalid");
        ui.store
            .save_account(&Account {
                jid: owner.into(),
                host: String::new(),
                port: 5222,
                direct_tls: false,
            })
            .unwrap();
        let mut fixture = State::live(owner, vec![]);
        fixture.active = fixture.chat_for("other@fixture.invalid").id.clone();
        let chat = fixture.chat_for(peer);
        for n in 0..200 {
            chat.messages.push(Message {
                id: format!("m-{n:03}"),
                sender: peer.into(),
                text: if n == 60 {
                    "the needle".into()
                } else {
                    format!("Message {n}\nsecond line")
                },
                timestamp: format!("2026-11-12T{:02}:{:02}:00Z", 10 + n / 60, n % 60),
                ..Default::default()
            });
        }
        ui.store.save(&fixture).unwrap();
        ui.activate_state(ui.store.load_windowed(owner));
        ui.window.set_default_size(900, 520);
        ui.window.present();
        let pump = |ms| {
            let until = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < until {
                glib::MainContext::default().iteration(false);
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        pump(400);
        ui.search_toggle.set_active(true);
        ui.search.set_text("needle");
        pump(700);
        let mut found = Vec::new();
        rows(ui.search_page.upcast_ref(), &mut found);
        assert_eq!(found.len(), 1, "one message matches");
        assert!(
            found[0]
                .parent()
                .is_some_and(|parent| parent.is::<gtk::ListBox>()),
            "a row outside a list box cannot be clicked, parent={:?}",
            found[0].parent().map(|parent| parent.type_())
        );
        // What a click or Enter does to a list row.
        gtk::prelude::WidgetExt::activate(&found[0]);
        pump(1500);
        assert_eq!(
            ui.pages.visible_child_name().as_deref(),
            Some("chat"),
            "search stays open"
        );
        let (top, height, _) = ui.history_bounds();
        let y = ui
            .bubbles
            .borrow()
            .get("m-060")
            .and_then(|bubble| bubble.compute_bounds(&ui.timeline))
            .map(|bounds| f64::from(bounds.y()));
        assert!(
            y.is_some_and(|y| y >= top - 1. && y < top + height),
            "y={y:?} viewport={top}+{height}"
        );
        ui.window.close();
        let _ = std::fs::remove_dir_all(state_home);
    }
}
#[cfg(test)]
mod tray_close_tests {
    #[test]
    fn background_close_hides_only_when_a_tray_host_can_reopen_the_window() {
        assert!(crate::tray::should_hide_on_close(true, true, false));
        assert!(!crate::tray::should_hide_on_close(true, false, false));
        assert!(!crate::tray::should_hide_on_close(false, true, false));
        assert!(!crate::tray::should_hide_on_close(true, true, true));
    }
}
