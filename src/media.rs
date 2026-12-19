use crate::{model::*, ui::Ui, widgets::*};
use adw::prelude::*;
use gtk::{gdk, gio, glib, graphene, subclass::prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
#[path = "media/zoom.rs"]
mod zoom;
const FOCUS_MEDIA_INSET: i32 = 64;
/// Preferences → Behavior: open downloaded photos and videos in the default app, not the viewer.
pub(crate) const OPEN_EXTERNALLY: &str = "open_media_externally";
/// Preferences → Behavior: show the desktop's application chooser each time.
pub(crate) const ASK_APP: &str = "open_media_ask_app";

/// Whether downloaded media goes to the default app. Builds without the `preview` feature
/// always do; otherwise it follows the preference.
pub(crate) fn opens_externally(setting: &str) -> bool {
    external_for(cfg!(feature = "preview"), setting)
}

/// Whether to start the default app directly rather than through the portal: not when asking,
/// not inside a Flatpak sandbox (only the portal can reach the host there), and not when the
/// person forced the portal with `GTK_USE_PORTAL`.
fn use_direct(sandboxed: bool, forced_portal: bool, ask: bool) -> bool {
    !sandboxed && !forced_portal && !ask
}

/// Closing the application chooser is the person's choice, not a failure worth a notice.
fn launch_dismissed(error: &glib::Error) -> bool {
    error.matches(gtk::DialogError::Dismissed) || error.matches(gtk::DialogError::Cancelled)
}

fn external_for(preview_built: bool, setting: &str) -> bool {
    !preview_built || setting == "true"
}

#[cfg(test)]
mod external_tests {
    use super::*;
    #[gtk::test]
    #[ignore = "requires private GTK display (tools/headless-gtk-test.sh)"]
    fn downloaded_media_skips_the_viewer_only_when_set_to_open_externally() {
        let app = adw::Application::builder().application_id("com.negzero.MonogramExternalOpenFixture").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        let (owner, peer) = ("alice@example.invalid", "bob@example.invalid");
        ui.store.save_account(&Account { jid: owner.into(), host: String::new(), port: 5222, direct_tls: false }).unwrap();
        let file = crate::file_share::Attachment { wire_url: "https://example.invalid/p.png".into(), name: "p.png".into(), mime: "image/png".into(), size: Some(1), width: None, height: None, hashes: Default::default(), manual: false, sticker: false, voice: false };
        let mut state = State::live(owner, vec![Chat { id: "friend".into(), jid: peer.into(), name: "Friend".into(), ..Default::default() }]);
        state.current_mut().messages.push(Message { id: "m1".into(), sender: peer.into(), timestamp: "2026-11-15T10:00:00Z".into(), attachment: Some(file.clone()), ..Default::default() });
        ui.store.save(&state).unwrap();
        ui.activate_state(state);
        let path = std::env::temp_dir().join(format!("monogram-external-{}.png", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        ui.downloads.borrow_mut().insert_ready(owner, &file, path.clone());
        let missing = crate::file_share::Attachment { wire_url: "https://example.invalid/none.png".into(), ..file.clone() };
        assert!(!ui.launch_downloaded(owner, Some(&missing)), "an undownloaded file launches nothing");
        assert!(!ui.launch_downloaded(owner, None));
        assert!(ui.launch_downloaded(owner, Some(&file)), "a downloaded file is handed to the desktop");
        let tile = gtk::Button::new();
        tile.set_widget_name("m1");
        ui.store.set_pref(OPEN_EXTERNALLY, "true").unwrap();
        ui.media_viewer(Some(tile.clone().upcast()));
        assert!(ui.active_media.borrow().is_none(), "external setting must not open the viewer");
        ui.store.set_pref(OPEN_EXTERNALLY, "false").unwrap();
        ui.media_viewer(Some(tile.upcast()));
        assert!(ui.active_media.borrow().is_some(), "default still opens the viewer");
        // A viewer someone opened is a preview they asked for: previews being off does not hold it.
        crate::focus_pause::set_previews_off(true);
        assert!(!crate::focus_pause::frozen(), "an open viewer lifts the previews-off hold");
        ui.active_media.borrow_mut().take();
        assert!(crate::focus_pause::frozen(), "the hold is back once the viewer is gone");
        crate::focus_pause::set_previews_off(false);
        let _ = std::fs::remove_file(path);
    }
    #[gtk::test]
    #[ignore = "requires private GTK display and D-Bus (tools/headless-gtk-test.sh)"]
    fn open_externally_asks_the_openuri_portal_and_honours_the_chooser_setting() {
        use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
        // GTK reads these once, when the display opens, which the test harness has already
        // done, so they must come from the environment of the run.
        assert!(
            std::env::var("GDK_DEBUG").is_ok_and(|v| v.contains("portals")) && std::env::var_os("GTK_USE_PORTAL").is_some(),
            "run with GDK_DEBUG=portals GTK_USE_PORTAL=1 tools/headless-gtk-test.sh --bin monogram-desktop -- --ignored external_tests"
        );
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").expect("run through tools/headless-gtk-test.sh");
        assert!(!address.contains("/run/user/") && !address.is_empty(), "refusing the real session bus");
        let ctx = glib::MainContext::default();
        let pump = |ready: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(8);
            while Instant::now() < end && !ready() {
                ctx.iteration(false);
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        // A fake org.freedesktop.portal.Desktop with only OpenURI, on the private bus. It runs on
        // its own thread: GTK asks for the portal's version synchronously on the main thread.
        let calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
        let owned = Arc::new(AtomicBool::new(false));
        {
            let (log, flag, address) = (calls.clone(), owned.clone(), address.clone());
            std::thread::spawn(move || {
                let fake = glib::MainContext::new();
                let _ = fake.with_thread_default(|| {
                    let connection = fake
                        .block_on(gio::DBusConnection::for_address_future(&address, gio::DBusConnectionFlags::AUTHENTICATION_CLIENT | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION, None))
                        .unwrap();
                    let info = gio::DBusNodeInfo::for_xml(r#"<node><interface name='org.freedesktop.portal.OpenURI'>
                      <method name='OpenFile'><arg type='s' direction='in'/><arg type='h' direction='in'/><arg type='a{sv}' direction='in'/><arg type='o' direction='out'/></method>
                      <method name='OpenURI'><arg type='s' direction='in'/><arg type='s' direction='in'/><arg type='a{sv}' direction='in'/><arg type='o' direction='out'/></method>
                      <property name='version' type='u' access='read'/></interface></node>"#).unwrap();
                    let _registration = connection
                        .register_object("/org/freedesktop/portal/desktop", &info.lookup_interface("org.freedesktop.portal.OpenURI").unwrap())
                        .method_call(move |connection, sender, _, _, method, params, invocation| {
                            let options = glib::VariantDict::new(Some(&params.child_value(2)));
                            let ask = options.lookup::<bool>("ask").ok().flatten().unwrap_or(false);
                            log.lock().unwrap().push((method.to_owned(), ask));
                            let token = options.lookup::<String>("handle_token").ok().flatten().unwrap_or_default();
                            let handle = format!("/org/freedesktop/portal/desktop/request/{}/{token}", sender.unwrap_or("").trim_start_matches(':').replace('.', "_"));
                            invocation.return_value(Some(&(glib::variant::ObjectPath::try_from(handle.clone()).unwrap(),).to_variant()));
                            let (connection, sender) = (connection.clone(), sender.map(str::to_owned));
                            std::thread::spawn(move || {
                                std::thread::sleep(Duration::from_millis(20));
                                let _ = connection.emit_signal(sender.as_deref(), &handle, "org.freedesktop.portal.Request", "Response",
                                    Some(&glib::Variant::tuple_from_iter([0u32.to_variant(), glib::VariantDict::new(None).end()])));
                            });
                        })
                        .property(|_, _, _, _, _| 3u32.to_variant())
                        .build()
                        .unwrap();
                    let _name = gio::bus_own_name_on_connection(&connection, "org.freedesktop.portal.Desktop", gio::BusNameOwnerFlags::NONE, move |_, _| flag.store(true, Ordering::SeqCst), |_, _| panic!("name taken"));
                    glib::MainLoop::new(Some(&fake), false).run();
                });
            });
        }
        pump(&|| owned.load(Ordering::SeqCst));
        assert!(owned.load(Ordering::SeqCst), "the fake portal owns its name");

        let app = adw::Application::builder().application_id("com.negzero.MonogramPortalOpenFixture").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        let (owner, peer) = ("alice@example.invalid", "bob@example.invalid");
        ui.store.save_account(&Account { jid: owner.into(), host: String::new(), port: 5222, direct_tls: false }).unwrap();
        let file = crate::file_share::Attachment { wire_url: "https://example.invalid/q.png".into(), name: "q.png".into(), mime: "image/png".into(), size: Some(1), width: None, height: None, hashes: Default::default(), manual: false, sticker: false, voice: false };
        let mut state = State::live(owner, vec![Chat { id: "friend".into(), jid: peer.into(), name: "Friend".into(), ..Default::default() }]);
        state.current_mut().messages.push(Message { id: "m1".into(), sender: peer.into(), timestamp: "2026-11-15T10:00:00Z".into(), attachment: Some(file.clone()), ..Default::default() });
        ui.store.save(&state).unwrap();
        ui.activate_state(state);
        let path = std::env::temp_dir().join(format!("monogram-portal-{}.png", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        ui.downloads.borrow_mut().insert_ready(owner, &file, path.clone());
        let tile = gtk::Button::new();
        tile.set_widget_name("m1");
        ui.store.set_pref(OPEN_EXTERNALLY, "true").unwrap();
        for (ask, count) in [("false", 1), ("true", 2)] {
            ui.store.set_pref(ASK_APP, ask).unwrap();
            ui.media_viewer(Some(tile.clone().upcast()));
            pump(&|| calls.lock().unwrap().len() >= count);
            let seen = calls.lock().unwrap().clone();
            assert_eq!(seen.len(), count, "one portal call per click: {seen:?}");
            let (method, asked) = seen.last().unwrap();
            assert_eq!(method, "OpenFile");
            assert_eq!(*asked, ask == "true", "ask option follows the setting");
            assert!(ui.active_media.borrow().is_none());
        }
        let _ = std::fs::remove_file(path);
    }
    #[gtk::test]
    #[ignore = "requires private GTK display (tools/headless-gtk-test.sh)"]
    fn preferences_media_rows_show_follow_each_other_and_save() {
        fn rows(root: &gtk::Widget, found: &mut Vec<adw::SwitchRow>) {
            if let Some(row) = root.downcast_ref::<adw::SwitchRow>() {
                found.push(row.clone());
            }
            let mut child = root.first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                rows(&widget, found);
            }
        }
        let app = adw::Application::builder().application_id("com.negzero.MonogramMediaRowsFixture").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.window.present();
        ui.preferences();
        let ctx = glib::MainContext::default();
        for _ in 0..200 {
            ctx.iteration(false);
        }
        let dialog = ui.dialogs.borrow().iter().rev().find_map(|d| d.clone().downcast::<adw::PreferencesDialog>().ok()).expect("preferences dialog");
        let mut all = vec![];
        rows(dialog.upcast_ref(), &mut all);
        let find = |title: &str| all.iter().find(|r| r.title() == title).cloned();
        if !cfg!(feature = "preview") {
            assert!(find("Open media in another app").is_none() && find("Ask which app to use").is_none(), "no external rows without the preview feature");
            assert!(find("Pause videos and animations when the window loses focus").is_some());
            return;
        }
        let external = find("Open media in another app").expect("external row");
        let ask = find("Ask which app to use").expect("chooser row");
        assert!(!external.is_active() && !ask.is_sensitive(), "off by default, chooser disabled");
        assert!(!crate::focus_pause::previews_off());
        external.set_active(true);
        assert!(crate::focus_pause::previews_off(), "previews go off live with the switch");
        assert!(ask.is_sensitive());
        assert_eq!(ui.store.pref(OPEN_EXTERNALLY, "false"), "true");
        ask.set_active(true);
        assert_eq!(ui.store.pref(ASK_APP, "false"), "true");
        external.set_active(false);
        assert!(!crate::focus_pause::previews_off(), "and come back live");
        assert!(!ask.is_sensitive());
        assert_eq!(ui.store.pref(OPEN_EXTERNALLY, "false"), "false");
    }
    #[test]
    fn preview_build_follows_the_setting() {
        assert!(!external_for(true, "false"));
        assert!(!external_for(true, ""));
        assert!(external_for(true, "true"));
    }
    #[test]
    fn the_default_app_is_started_directly_only_when_nothing_asks_for_the_portal() {
        assert!(use_direct(false, false, false));
        assert!(!use_direct(false, false, true), "ask shows the chooser");
        assert!(!use_direct(true, false, false), "a sandbox needs the portal");
        assert!(!use_direct(false, true, false), "GTK_USE_PORTAL forces the portal");
    }
    #[test]
    fn closing_or_cancelling_the_chooser_is_not_reported_but_real_failures_are() {
        assert!(launch_dismissed(&glib::Error::new(gtk::DialogError::Dismissed, "Dismissed by user")));
        assert!(launch_dismissed(&glib::Error::new(gtk::DialogError::Cancelled, "Cancelled by user")));
        assert!(!launch_dismissed(&glib::Error::new(gtk::DialogError::Failed, "No application")));
        assert!(!launch_dismissed(&glib::Error::new(gio::IOErrorEnum::NotFound, "gone")));
    }
    #[test]
    fn build_without_preview_always_opens_externally() {
        for setting in ["true", "false", ""] {
            assert!(external_for(false, setting));
        }
    }
    #[test]
    fn this_build_matches_its_feature() {
        assert_eq!(opens_externally("false"), !cfg!(feature = "preview"));
        assert!(opens_externally("true"));
    }
}

impl Ui {
    /// Hands a downloaded attachment to the desktop (freedesktop OpenURI portal, with the
    /// application chooser when set). False when it is not downloaded yet; nothing is launched.
    pub(crate) fn launch_downloaded(self: &Rc<Self>, owner: &str, file: Option<&crate::file_share::Attachment>) -> bool {
        let Some(path) = file.and_then(|file| match self.downloads.borrow().status(owner, file) {
            Some(crate::downloads::Status::Ready(path)) if path.is_file() => Some(path),
            _ => None,
        }) else {
            return false;
        };
        let ask = self.store.pref(ASK_APP, "false") == "true";
        let file = gio::File::for_path(&path);
        // Without "ask", the person's default app opens it at once. The portal would show its own
        // chooser whenever it has no handler it likes, which is what "ask" is for.
        if use_direct(std::path::Path::new("/.flatpak-info").exists(), std::env::var_os("GTK_USE_PORTAL").is_some(), ask) {
            let (guess, _) = gio::content_type_guess(Some(&path), None::<&[u8]>);
            if let Some(app) = gio::AppInfo::default_for_type(&guess, false) {
                match app.launch(&[file.clone()], gio::AppLaunchContext::NONE) {
                    Ok(()) => return true,
                    Err(error) => {
                        self.notice(&format!("Could not open the file: {}", error.message()));
                        return true;
                    }
                }
            }
        }
        let launcher = gtk::FileLauncher::new(Some(&file));
        // Portal app chooser (freedesktop OpenURI `ask`).
        launcher.set_always_ask(ask);
        let weak = Rc::downgrade(self);
        launcher.launch(Some(&self.window), None::<&gio::Cancellable>, move |result| {
            if let (Err(error), Some(ui)) = (result, weak.upgrade()) {
                if !launch_dismissed(&error) {
                    ui.notice(&format!("Could not open the file: {}", error.message()));
                }
            }
        });
        true
    }
    /// The "Open in App" menu entry: always opens externally, and says so when not downloaded.
    pub(crate) fn open_in_app(self: &Rc<Self>, id: &str) {
        let (owner, peer) = (self.state.borrow().account.clone(), self.state.borrow().current().jid.clone());
        let file = self.store.message(&owner, &peer, id).filter(|m| !m.retracted).and_then(|m| m.attachment);
        if !self.launch_downloaded(&owner, file.as_ref()) {
            self.notice("Download this media before opening it in an app");
        }
    }
    pub fn track_sidebar(&self, widget: &impl IsA<gtk::Widget>) {
        widget.set_visible(self.utility.shows_sidebar());
        let utility = self.utility.downgrade();
        widget.connect_unmap(move |pane| {
            if let Some(u) = utility.upgrade() {
                if !u.shows_sidebar() {
                    pane.set_visible(false)
                }
            }
        });
    }
    pub fn make_media(self: &Rc<Self>) {
        if self.media_initialized.replace(true) {
            return;
        }
        let chrome = crate::components::UtilityPane::adopt(&self.media_pane);
        let header = chrome.header.clone();
        let utility = self.utility.downgrade();
        chrome.close("Close media pane", false, move || {
            if let Some(u) = utility.upgrade() {
                u.set_show_sidebar(false)
            }
        });
        let toggle = self.media_tabs.clone();
        toggle.add_css_class("media-mode-tabs");
        toggle.add_css_class("round");
        for (name, title) in [
            ("emoji", "Emoji"),
            ("stickers", "Stickers"),
            ("gifs", "GIFs"),
        ] {
            let t = adw::Toggle::builder().name(name).label(title).build();
            toggle.add(t.clone());
            self.media_toggles.borrow_mut().insert(name.into(), t);
        }
        let stack = self.media_stack.downgrade();
        toggle.connect_active_name_notify(move |t| {
            if let (Some(stack), Some(name)) = (stack.upgrade(), t.active_name()) {
                if stack.child_by_name(&name).is_none() { return; }
                let previous = stack.visible_child_name();
                if previous.as_deref() == Some(name.as_str()) {
                    return;
                }
                let tabs = ["emoji", "stickers", "gifs", "monero"];
                let index = |name: &str| tabs.iter().position(|tab| *tab == name).unwrap_or(0);
                stack.set_visible_child_full(
                    &name,
                    if index(&name) > index(previous.as_deref().unwrap_or("emoji")) {
                        gtk::StackTransitionType::SlideLeft
                    } else {
                        gtk::StackTransitionType::SlideRight
                    },
                );
            }
        });
        header.set_title_widget(Some(&toggle));
        let body = bx(true, 0);
        body.set_margin_top(12);
        let search = self.media_search.clone();
        search.set_margin_start(12);
        search.set_margin_end(12);
        search.set_margin_bottom(12);
        body.append(&search);
        self.media_stack
            .add_named(&self.emoji_sidebar(&search), Some("emoji"));
        self.media_stack.set_vexpand(true);
        self.media_stack.add_named(
            &adw::StatusPage::builder().title("Loading packs…").build(),
            Some("stickers"),
        );
        self.media_stack.add_named(
            &adw::StatusPage::builder()
                .title("GIF search unavailable")
                .description("Saved GIFs and GIPHY search will appear here when configured.")
                .build(),
            Some("gifs"),
        );
        self.rebuild_pack_library();
        self.rebuild_gif_library();
        self.refresh_monero_sidebar();
        let t = toggle.downgrade();
        let tabs_ui=Rc::downgrade(self);
        let search_weak = search.downgrade();
        self.media_stack
            .connect_visible_child_name_notify(move |s| {
                if let Some(name) = s.visible_child_name() {
                    if let Some(t) = t.upgrade().filter(|_|tabs_ui.upgrade().is_some_and(|ui|ui.media_toggles.borrow().contains_key(name.as_str()))) {
                        t.set_active_name(Some(&name))
                    }
                    if let Some(search) = search_weak.upgrade() {
                        search.set_visible(matches!(name.as_str(), "emoji" | "stickers" | "gifs"))
                    }
                }
            });
        body.append(&self.media_stack);
        self.media_pane.set_content(Some(&body));
        self.track_sidebar(&self.media_pane);
        if self.media_mode.borrow().as_str() == "media" {
            self.utility.set_sidebar(Some(&self.media_pane));
        }
        self.utility.connect_show_sidebar_notify(|u| {
            if let Some(sidebar) = u.sidebar() {
                if u.shows_sidebar() || !sidebar.is_mapped() {
                    sidebar.set_visible(u.shows_sidebar())
                }
            }
        });
    }
    pub(crate) fn refresh_monero_sidebar(self: &Rc<Self>) {
        if !self.media_initialized.get() {
            self.make_media();
            return;
        }
        let owner=self.state.borrow().account.clone();
        let settings:crate::monero_settings::Settings=serde_json::from_str(&self.store.pref(&format!("monero-settings:{owner}"),"{}")).unwrap_or_default();
        let visible=!owner.is_empty()&&settings.enabled;
        let selected=self.media_stack.visible_child_name().as_deref()==Some("monero");
        let old=self.media_toggles.borrow_mut().remove("monero");
        if let Some(old)=old{self.media_tabs.remove(&old);}
        if let Some(old)=self.media_stack.child_by_name("monero"){self.media_stack.remove(&old);}
        self.sidebar_cards.borrow_mut().clear();
        if visible {
            let tab=adw::Toggle::builder().name("monero").label("Monero").build();
            self.media_stack.add_named(&crate::monero_settings_ui::wallet_sidebar(self),Some("monero"));
            self.media_tabs.add(tab.clone());self.media_toggles.borrow_mut().insert("monero".into(),tab);
            if selected { self.media_stack.set_visible_child_name("monero"); }
        }
        self.update_mode();
    }
    pub fn toggle_media_tab(self: &Rc<Self>, name: &str) {
        self.make_media();
        let selected = self.media_mode.borrow().as_str() == "media"
            && self.utility.shows_sidebar()
            && self.media_stack.visible_child_name().as_deref() == Some(name);
        self.media_tabs.set_active_name(Some(name));
        if selected {
            self.utility.set_show_sidebar(false);
        } else {
            if self.media_mode.borrow().as_str() != "media" || !self.utility.shows_sidebar() {
                self.toggle_media();
            }
        }
    }
    pub fn toggle_media(self: &Rc<Self>) {
        self.make_media();
        if self.media_mode.borrow().as_str() != "media" {
            self.utility.set_sidebar(gtk::Widget::NONE);
            self.utility.set_sidebar(Some(&self.media_pane));
            self.media_pane.set_visible(true);
            self.media_mode.replace("media".into());
            self.utility.set_show_sidebar(true);
        } else {
            self.utility.set_show_sidebar(!self.utility.shows_sidebar())
        }
    }
    pub fn show_info(self: &Rc<Self>) {
        let chat = self.state.borrow().current().clone();
        let demo = self.state.borrow().account.is_empty();
        let chrome = crate::components::UtilityPane::new(Some("Conversation Info"));
        let u = self.utility.downgrade();
        chrome.close("Close conversation info", false, move || {
            if let Some(u) = u.upgrade() {
                u.set_show_sidebar(false)
            }
        });
        let pane = chrome.view;
        let body = bx(true, 16);
        margins(&body, 12);
        body.set_width_request(0);
        body.set_hexpand(true);
        let avatar=self.chat_avatar(&chat,76);
        if chat.group{body.append(&avatar);}else{body.append(&self.profile_button(&avatar,&chat.jid,chat.display_name()));}
        let title = wrap(chat.display_name(), "title-2");
        title.set_width_chars(1);
        title.set_max_width_chars(34);
        title.set_lines(3);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.set_xalign(0.5);
        title.set_tooltip_text(Some(chat.display_name()));
        title.update_property(&[gtk::accessible::Property::Label(chat.display_name())]);
        body.append(&title);
        let subtitle = wrap(&chat.subtitle, "dim-label");
        subtitle.set_width_chars(1);
        subtitle.set_max_width_chars(42);
        subtitle.set_lines(2);
        subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
        subtitle.set_xalign(0.5);
        subtitle.set_tooltip_text(Some(&chat.subtitle));
        subtitle.update_property(&[gtk::accessible::Property::Label(&chat.subtitle)]);
        body.append(&subtitle);
        let g = adw::PreferencesGroup::new();
        let live_access = !demo
            && !chat.group
            && chat.jid != self.state.borrow().account
            && crate::protocol::bare(&chat.jid).ok().as_deref() == Some(chat.jid.as_str());
        for (title, icon, key) in [
            ("Shared Media", "image-x-generic-symbolic", "media"),
            (
                "Conversation Security",
                "channel-secure-symbolic",
                "security",
            ),
            ("Control Access", "changes-prevent-symbolic", "access"),
            ("Local Details", "document-edit-symbolic", "local-contact"),
            ("Suggest Picture…", "image-x-generic-symbolic", "suggest-avatar"),
        ] {
            if (key == "access" && !demo || matches!(key,"local-contact"|"suggest-avatar")) && !live_access {
                continue;
            }
            let row = crate::components::NavRow::new(icon, title, None);
            let weak = Rc::downgrade(self);
            let peer = chat.jid.clone();
            row.connect_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    match key {
                        "media" => ui.shared_media(),
                        "local-contact" => ui.edit_contact_details(&peer),
                        "suggest-avatar" => ui.suggest_contact_picture(&peer),
                        "security" => ui.security(),
                        _ if ui.state.borrow().account.is_empty() => {
                            ui.preview_form("Control Access", &["Contact address"])
                        }
                        _ => ui.contact_access(&peer),
                    }
                }
            });
            g.add(&row)
        }
        self.append_blocking_profile(&g, &chat);
        body.append(&g);
        if !demo && chat.group {
            let saved = adw::ActionRow::builder()
                .title("Saved Room")
                .activatable(true)
                .build();
            saved.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            let weak = Rc::downgrade(self);
            saved.connect_activated(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.room_preferences();
                }
            });
            body.append(&saved);
            let leave = gtk::Button::with_label("Leave Group");
            leave.add_css_class("destructive-action");
            leave.set_sensitive(chat.room_joined);
            self.weak_button(&leave, |ui| ui.leave_current_room());
            body.append(&leave);
        }
        if demo && chat.group {
            let members = adw::PreferencesGroup::builder().title("Members").build();
            for name in ["Alex · Owner", "Sam", "Mira", "Robin"] {
                members.add(&adw::ActionRow::builder().title(name).build())
            }
            body.append(&members)
        }
        pane.set_content(Some(&scroll(&body)));
        self.track_sidebar(&pane);
        self.utility.set_sidebar(gtk::Widget::NONE);
        self.utility.set_sidebar(Some(&pane));
        pane.set_visible(true);
        self.media_mode.replace("info".into());
        self.utility.set_show_sidebar(true);
    }
    pub fn shared_media(self: &Rc<Self>) {
        if !self.state.borrow().account.is_empty() {
            self.live_shared_media();
            return;
        }
        let pane = crate::components::UtilityPane::new(Some("Shared Media"))
            .with_class("shared-media-sidebar");
        let weak = Rc::downgrade(self);
        pane.back("Conversation info", move || {
            if let Some(ui) = weak.upgrade() {
                ui.show_info();
            }
        });
        let utility = self.utility.downgrade();
        pane.close("Close shared media", true, move || {
            if let Some(u) = utility.upgrade() {
                u.set_show_sidebar(false);
            }
        });
        let pane = pane.view;
        let items = self.shared_media_items();
        if items.is_empty() {
            let empty = adw::StatusPage::builder()
                .icon_name("image-x-generic-symbolic")
                .title("No Shared Media")
                .description("Photos and GIFs from this conversation appear here.")
                .build();
            pane.set_content(Some(&empty));
        } else {
            let grid = gtk::Grid::builder()
                .column_homogeneous(true)
                .row_homogeneous(true)
                .column_spacing(4)
                .row_spacing(4)
                .valign(gtk::Align::Start)
                .build();
            grid.add_css_class("shared-media-grid");
            grid.set_widget_name("shared-media-grid");
            for (i, item) in items.iter().enumerate() {
                let image = gtk::Picture::for_filename(&item.path);
                image.set_can_shrink(true);
                image.set_content_fit(gtk::ContentFit::Cover);
                let square = gtk::AspectFrame::builder()
                    .ratio(1.)
                    .obey_child(false)
                    .child(&image)
                    .build();
                let tile = gtk::Button::builder()
                    .child(&square)
                    .tooltip_text(&item.title)
                    .hexpand(true)
                    .build();
                tile.set_widget_name(&item.id);
                tile.update_property(&[gtk::accessible::Property::Label(&item.title)]);
                tile.add_css_class("shared-media-tile");
                let weak = Rc::downgrade(self);
                tile.connect_clicked(move |tile| {
                    if let Some(ui) = weak.upgrade() {
                        ui.media_viewer(Some(tile.clone().upcast()));
                    }
                });
                grid.attach(&tile, i as i32 % 3, i as i32 / 3, 1, 1);
            }
            pane.set_content(Some(&scroll(&grid)));
        }
        self.track_sidebar(&pane);
        self.utility.set_sidebar(gtk::Widget::NONE);
        self.utility.set_sidebar(Some(&pane));
        pane.set_visible(true);
        self.media_mode.replace("shared-media".into());
        self.utility.set_show_sidebar(true);
    }
    fn shared_media_items(&self) -> Vec<MediaItem> {
        self.state
            .borrow()
            .current()
            .messages
            .iter()
            .filter_map(|m| {
                let path = match m.kind.as_str() {
                    "photo" => asset("landscape.svg"),
                    "gif" => asset(&format!("preview-{}.gif", m.gif_index % 6)),
                    _ => return None,
                };
                Some(MediaItem {
                    id: m.id.clone(),
                    title: m.text.clone(),
                    path,
                    message: None,
                })
            })
            .collect()
    }
    /// Opens the picture viewer on one local picture, for instance a link preview's, where the
    /// picture can be looked at in full and zoomed. `source` is the widget it opens from.
    pub(crate) fn view_picture(self: &Rc<Self>, title: &str, path: std::path::PathBuf, source: Option<gtk::Widget>) {
        let old = self.active_media.borrow().clone();
        if let Some(old) = old {
            old.close()
        }
        let viewer = MediaViewer::new(self, source, vec![MediaItem::file(title, path)], 0);
        self.active_media.replace(Some(viewer.clone()));
        self.overlay.add_overlay(&viewer.root);
        viewer.open();
    }
    pub fn media_viewer(self: &Rc<Self>, source: Option<gtk::Widget>) {
        let (items, initial) = if self.state.borrow().account.is_empty() {
            let items = self.shared_media_items();
            let index = source
                .as_ref()
                .and_then(|w| items.iter().position(|item| item.id == w.widget_name()))
                .unwrap_or(0);
            (items, index)
        } else {
            let s = self.state.borrow();
            let owner = s.account.clone();
            let peer = s.current().jid.clone();
            drop(s);
            let selected = source
                .as_ref()
                .and_then(|widget| self.store.message(&owner, &peer, &widget.widget_name()))
                .filter(crate::media_store::carousel_candidate);
            if opens_externally(&self.store.pref(OPEN_EXTERNALLY, "false"))
                && selected.as_ref().is_some_and(|m| self.launch_downloaded(&owner, m.attachment.as_ref()))
            {
                return;
            }
            (selected.into_iter().map(MediaItem::live).collect(), 0)
        };
        let old = self.active_media.borrow().clone();
        if let Some(old) = old {
            old.close()
        }
        if items.is_empty() {
            self.notice("No shared media in this conversation");
            return;
        }
        let viewer = MediaViewer::new(self, source, items, initial);
        self.active_media.replace(Some(viewer.clone()));
        self.overlay.add_overlay(&viewer.root);
        viewer.open();
    }
    pub fn refresh_stories(self: &Rc<Self>) {
        clear(&self.stories);
        clear(&self.story_peek);
        let mut peek: Vec<(Chat, bool)> = Vec::new();
        let account=self.state.borrow().account.clone();
        let key=|story:&Story|if story.jid.is_empty(){story.owner.clone()}else{story.jid.clone()};
        let mut owners = vec![if account.is_empty(){"You".to_string()}else{account.clone()}];
        for story in &self.state.borrow().stories {
            if !story.url.is_empty() && chrono::Utc::now().timestamp_millis().saturating_sub(story.published)>=crate::stories::LIFETIME{continue;}
            if !owners.contains(&key(story)) {
                owners.push(key(story))
            }
        }
        for owner_key in owners {
            let stories: Vec<_> = self
                .state
                .borrow()
                .stories
                .iter()
                .filter(|s| key(s) == owner_key && (s.url.is_empty()||chrono::Utc::now().timestamp_millis().saturating_sub(s.published)<crate::stories::LIFETIME))
                .cloned()
                .collect();
            let owner=stories.first().map(|s|s.owner.clone()).unwrap_or_else(||"You".into());
            let b = gtk::Button::new();
            b.add_css_class("story-button");
            let who = Chat {
                name: owner.clone(),
                jid: if account.is_empty(){String::new()}else{owner_key.clone()},
                color: match owner.as_str() {
                    "Mira" => "pink",
                    "Sam" => "orange",
                    "Alex" => "purple",
                    _ => "blue",
                }
                .into(),
                ..Default::default()
            };
            let icon = crate::components::StoryAvatar::new(&self.chat_avatar(&who, 44));
            icon.set_unseen(stories.iter().any(|s| !s.seen));
            if !stories.is_empty() {
                peek.push((who.clone(), stories.iter().any(|s| !s.seen)));
            }
            if owner == "You" {
                icon.set_add_badge(true);
                self.context_actions(&b, vec![("Add Story…".into(), "story-new".into()),("Story History".into(),"story-history".into())]);
            }
            b.set_child(Some(&icon));
            b.set_tooltip_text(Some(&if owner == "You" && stories.is_empty() {
                "Add Story".into()
            } else {
                format!("{owner}’s stories")
            }));
            let content = bx(true, 4);
            content.append(&b);
            content.append(&label(
                if owner == "You" && !stories.is_empty() {
                    "My Story"
                } else {
                    &owner
                },
                "caption",
            ));
            let weak = Rc::downgrade(self);
            b.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.open_story(&owner_key)
                }
            });
            self.stories.append(&content)
        }
        // Unseen stories first; the sort is stable, so the strip's own order is kept otherwise.
        peek.sort_by_key(|(_, unseen)| !unseen);
        for (who, _) in peek.into_iter().take(3) {
            self.story_peek.append(&self.chat_avatar(&who, 22));
        }
        if self.story_peek.first_child().is_none() {
            self.sidebar_titles.set_visible_child_name("title");
        }
    }
    pub fn show_stories(&self) {
        self.search_toggle.set_active(false);
        self.split.set_show_sidebar(true);
        let adjustment = self.sidebar_scroll.vadjustment();
        let target = adjustment.clone();
        let animation = adw::TimedAnimation::new(
            &self.sidebar_scroll,
            adjustment.value(),
            0.,
            180,
            adw::CallbackAnimationTarget::new(move |value| target.set_value(value)),
        );
        self.story_reveal.replace(Some(animation.clone()));
        animation.play();
    }
    pub fn open_story(self: &Rc<Self>, owner: &str) {
        let index = {
            let s = self.state.borrow();
            s.stories
                .iter()
                .position(|s| (s.jid==owner || s.jid.is_empty()&&s.owner==owner) && !s.seen)
                .or_else(|| s.stories.iter().position(|s| s.jid==owner || s.jid.is_empty()&&s.owner==owner))
        };
        let Some(index) = index else {
            self.new_story();
            return;
        };
        let viewer = StoryViewer::new(self, index);
        self.active_story.replace(Some(viewer.clone()));
        self.overlay.add_overlay(&viewer.root);
        viewer.open();
    }
    pub(crate) fn open_story_item(self:&Rc<Self>,story:Story){
        let index={let mut state=self.state.borrow_mut();if let Some(index)=state.stories.iter().position(|s|s.jid==story.jid&&s.id==story.id){index}else{state.stories.push(story);state.stories.len()-1}};
        let viewer=StoryViewer::new(self,index);self.active_story.replace(Some(viewer.clone()));self.overlay.add_overlay(&viewer.root);viewer.open();
    }
    pub fn new_story(self: &Rc<Self>) {
        if !self.state.borrow().account.is_empty() && self.pending_story() { return; }
        let chooser = gtk::FileDialog::builder()
            .title("Add Story")
            .modal(true)
            .build();
        let filter = gtk::FileFilter::new();
        filter.add_mime_type("image/*");
        filter.add_mime_type("video/mp4");
        filter.add_mime_type("video/webm");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        chooser.set_filters(Some(&filters));
        let weak = Rc::downgrade(self);
        let window = self.window.clone();
        glib::MainContext::default().spawn_local(async move {
            let Ok(file) = chooser.open_future(Some(&window)).await else {
                return;
            };
            let Some(ui) = weak.upgrade() else { return };
            if !ui.state.borrow().account.is_empty() {
                ui.new_live_story(file);
                return;
            }
            let Some(path) = file.path() else {
                ui.notice("This preview needs a local image");
                return;
            };
            let page = adw::PreferencesPage::new();
            let g = adw::PreferencesGroup::builder()
                .title("Story")
                .description("Local preview. Nothing will be published.")
                .build();
            let photo = gtk::Picture::for_file(&file);
            photo.set_can_shrink(true);
            photo.set_content_fit(gtk::ContentFit::Contain);
            photo.set_size_request(280, 200);
            g.add(&photo);
            let caption = adw::EntryRow::builder().title("Caption").build();
            g.add(&caption);
            g.add(
                &adw::ComboRow::builder()
                    .title("Expires after")
                    .model(&gtk::StringList::new(&["24 hours"]))
                    .build(),
            );
            g.add(
                &adw::ComboRow::builder()
                    .title("Visible to")
                    .model(&gtk::StringList::new(&["Contacts", "Everyone"]))
                    .build(),
            );
            page.add(&g);
            let (d, h) = ui.dialog("New Story", &page, 480, 600);
            let post = gtk::Button::with_label("Post Preview");
            post.add_css_class("suggested-action");
            h.pack_end(&post);
            let weak = Rc::downgrade(&ui);
            post.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if !ui.state.borrow().account.is_empty() {
                        return;
                    }
                    ui.state.borrow_mut().stories.insert(
                        0,
                        Story {
                            owner: "You".into(),
                            asset: path.to_string_lossy().into(),
                            caption: caption.text().into(),
                            own: true,
                            ..Default::default()
                        },
                    );
                    ui.refresh_stories();
                    d.close();
                    ui.show_stories();
                }
            });
        });
    }
}
mod fly_imp {
    use super::*;
    #[derive(Default)]
    pub struct FlyFrame {
        pub progress: Cell<f64>,
        pub story_transition: Cell<bool>,
        pub zoom: Cell<f64>,
        pub pan: Cell<(f64, f64)>,
        pub clip_radii: Cell<[f32; 4]>,
        pub clip_enabled: Cell<bool>,
        pub origin: RefCell<Option<graphene::Rect>>,
        pub overlay: glib::WeakRef<gtk::Overlay>,
    }
    #[glib::object_subclass]
    impl ObjectSubclass for FlyFrame {
        const NAME: &'static str = "MonogramFlyFrame";
        type Type = super::FlyFrame;
        type ParentType = gtk::Box;
    }
    impl ObjectImpl for FlyFrame {}
    impl WidgetImpl for FlyFrame {
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            self.obj().clamp_pan();
        }
        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let Some(picture) = obj.first_child() else {
                return;
            };
            let p = self.progress.get();
            let mut clipped = false;
            s.save();
            if self.story_transition.get() && p < 1. {
                let scale=(0.94+0.06*p) as f32;
                let cx=obj.width() as f32/2.;let cy=obj.height() as f32/2.;
                s.translate(&graphene::Point::new(cx,cy+16.*(1.-p) as f32));
                s.scale(scale,scale);
                s.translate(&graphene::Point::new(-cx,-cy));
            }
            if p < 1. {
                if let (Some(origin), Some(overlay)) =
                    (*self.origin.borrow(), self.overlay.upgrade())
                {
                    if let (Some(frame), Some(pb)) =
                        (obj.compute_bounds(&overlay), picture.compute_bounds(&*obj))
                    {
                        let widget_w = pb.width().max(1.) as f64;
                        let widget_h = pb.height().max(1.) as f64;
                        let ratio = picture
                            .downcast_ref::<gtk::Picture>()
                            .and_then(|picture| picture.paintable())
                            .map(|paintable| paintable.intrinsic_aspect_ratio())
                            .filter(|ratio| *ratio > 0.)
                            .unwrap_or(widget_w / widget_h);
                        let target_w = widget_w.min(widget_h * ratio).max(1.);
                        let target_h = widget_h.min(widget_w / ratio).max(1.);
                        let target_x = pb.x() as f64 + (widget_w - target_w) / 2.;
                        let target_y = pb.y() as f64 + (widget_h - target_h) / 2.;
                        let start_x = origin.x() as f64 + origin.width() as f64 / 2.;
                        let start_y = origin.y() as f64 + origin.height() as f64 / 2.;
                        let end_x = frame.x() as f64 + target_x + target_w / 2.;
                        let end_y = frame.y() as f64 + target_y + target_h / 2.;
                        let dx = end_x - start_x;
                        let dy = end_y - start_y;
                        let control_x = (start_x + end_x) / 2. + dy * 0.22;
                        let control_y = (start_y + end_y) / 2. - (dx.abs() * 0.28).max(48.);
                        let one_minus = 1. - p;
                        let current_x = one_minus * one_minus * start_x
                            + 2. * one_minus * p * control_x
                            + p * p * end_x;
                        let current_y = one_minus * one_minus * start_y
                            + 2. * one_minus * p * control_y
                            + p * p * end_y;
                        let current_w =
                            origin.width() as f64 + (target_w - origin.width() as f64) * p;
                        let current_h =
                            origin.height() as f64 + (target_h - origin.height() as f64) * p;
                        if self.clip_enabled.get() {
                            let radii = self.clip_radii.get().map(|radius| {
                                let radius = radius * (1. - p as f32);
                                graphene::Size::new(radius, radius)
                            });
                            s.push_rounded_clip(&gtk::gsk::RoundedRect::new(
                                graphene::Rect::new(
                                    (current_x - frame.x() as f64 - current_w / 2.) as f32,
                                    (current_y - frame.y() as f64 - current_h / 2.) as f32,
                                    current_w as f32,
                                    current_h as f32,
                                ),
                                radii[0],
                                radii[1],
                                radii[2],
                                radii[3],
                            ));
                            clipped = true;
                        }
                        s.translate(&graphene::Point::new(
                            (current_x - frame.x() as f64) as f32,
                            (current_y - frame.y() as f64) as f32,
                        ));
                        s.scale((current_w / target_w) as f32, (current_h / target_h) as f32);
                        s.translate(&graphene::Point::new(
                            -(target_x + target_w / 2.) as f32,
                            -(target_y + target_h / 2.) as f32,
                        ));
                    }
                }
            } else if self.zoom.get() > 1. {
                if let Some(bounds) = obj.media_bounds() {
                    let (x, y) = self.pan.get();
                    let cx = bounds.x() + bounds.width() / 2.;
                    let cy = bounds.y() + bounds.height() / 2.;
                    s.translate(&graphene::Point::new(cx + x as f32, cy + y as f32));
                    s.scale(self.zoom.get() as f32, self.zoom.get() as f32);
                    s.translate(&graphene::Point::new(-cx, -cy));
                }
            }
            obj.snapshot_child(&picture, s);
            if clipped {
                s.pop();
            }
            s.restore();
        }
    }
    impl BoxImpl for FlyFrame {}
}
glib::wrapper! {pub struct FlyFrame(ObjectSubclass<fly_imp::FlyFrame>) @extends gtk::Box,gtk::Widget,@implements gtk::Accessible,gtk::Buildable,gtk::ConstraintTarget,gtk::Orientable;}
#[derive(Clone)]
pub struct MediaItem {
    id: String,
    title: String,
    path: std::path::PathBuf,
    message: Option<Message>,
}
impl MediaItem {
    /// A picture that is just a local file, such as a link preview's.
    fn file(title: &str, path: std::path::PathBuf) -> Self {
        Self {
            id: String::new(),
            title: title.into(),
            path,
            message: None,
        }
    }
    fn live(message: Message) -> Self {
        Self {
            id: message.id.clone(),
            title: message
                .attachment
                .as_ref()
                .map(|file| file.image_label())
                .unwrap_or("Image")
                .into(),
            path: Default::default(),
            message: Some(message),
        }
    }
}
pub struct MediaViewer {
    pub root: gtk::Overlay,
    backdrop: gtk::Box,
    ui: Weak<Ui>,
    stack: gtk::Stack,
    frames: RefCell<Vec<FlyFrame>>,
    pictures: RefCell<Vec<gtk::Picture>>,
    source: RefCell<Option<glib::WeakRef<gtk::Widget>>>,
    index: Cell<usize>,
    pub(crate) neighbours_pending: Cell<bool>,
    items: RefCell<Vec<MediaItem>>,
    owner: String,
    peer: String,
    generation: u64,
    preview_status: gtk::Label,
    fullscreen: gtk::Button,
    /// Opens the picture in Edit Picture; the edited copy goes into the message being written.
    edit: gtk::Button,
    /// Saves the GIF being viewed to Favorites; shown only for downloaded GIFs.
    star: crate::gif_star::Star,
    star_path: RefCell<Option<std::path::PathBuf>>,
    previous: gtk::Button,
    next: gtk::Button,
    video_controls: gtk::Revealer,
    controls_mount: gtk::Box,
    replay_mount: gtk::Box,
    motion_button: gtk::Button,
    _open: crate::focus_pause::ViewerGuard,
    motions: RefCell<HashMap<String,Rc<crate::motion_photo_ui::MotionPhoto>>>,
    active_video: RefCell<Option<Rc<crate::video_ui::Playback>>>,
    playbacks: RefCell<HashMap<String, Rc<crate::video_ui::Playback>>>,
    /// Playing the current video while it downloads, until the verified player takes over.
    progressive: crate::progressive_video_ui::Viewer,
    progress: Cell<f64>,
    closing: Cell<bool>,
    was_fullscreen: bool,
    animation: RefCell<Option<adw::TimedAnimation>>,
    fullscreen_signal: RefCell<Option<glib::SignalHandlerId>>,
    controls: Vec<gtk::Revealer>,
    controls_timer: RefCell<Option<glib::SourceId>>,
    zoom_reset: gtk::Button,
}

fn inline_media_radii(source: &gtk::Widget) -> Option<[f32; 4]> {
    let mut current = Some(source.clone());
    while let Some(widget) = current {
        if widget.has_css_class("sticker-bubble") {
            return None;
        }
        if widget.has_css_class("media-bubble") {
            let own = widget.has_css_class("own");
            let mut radii = [10.; 4];
            radii[if own { 2 } else { 3 }] = 3.;
            if widget.has_css_class("cluster-previous") {
                radii[if own { 1 } else { 0 }] = 3.;
            }
            return Some(radii);
        }
        current = widget.parent();
    }
    Some([10.; 4])
}

fn message_media_source(widget: &gtk::Widget, id: &str) -> Option<gtk::Widget> {
    if widget.widget_name() == id
        && (widget.has_css_class("message-media-tile") || widget.is::<AspectImage>())
    {
        return Some(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Some(source) = message_media_source(&widget, id) {
            return Some(source);
        }
    }
    None
}

/// Whether the gallery shows its Edit button: when signed in, unless the media is known to be
/// something the editor never takes (a video or a sticker). When nothing is known yet, for example
/// while the neighbouring pictures are still loading, it stays shown rather than vanishing.
fn edit_button_shown(signed_in: bool, attachment: Option<&crate::file_share::Attachment>) -> bool {
    signed_in && attachment.is_none_or(|file| !file.video_candidate() && !file.sticker)
}

impl MediaViewer {
    pub fn new(
        ui: &Rc<Ui>,
        source: Option<gtk::Widget>,
        items: Vec<MediaItem>,
        initial: usize,
    ) -> Rc<Self> {
        let root = gtk::Overlay::builder()
            .hexpand(true)
            .vexpand(true)
            .focusable(true)
            .build();
        root.add_css_class("media-viewer");
        let backdrop = gtk::Box::new(gtk::Orientation::Vertical, 0);
        backdrop.set_hexpand(true);
        backdrop.set_vexpand(true);
        backdrop.add_css_class("media-viewer-backdrop");
        root.set_child(Some(&backdrop));
        let stack = gtk::Stack::builder()
            .transition_duration(230)
            .hexpand(true)
            .vexpand(true)
            .build();
        root.add_overlay(&stack);
        let mut pictures = vec![];
        let mut frames = vec![];
        let origin = source.as_ref().and_then(|w| w.compute_bounds(&ui.overlay));
        let source_clip = source.as_ref().and_then(inline_media_radii);
        for (position, item) in items.iter().enumerate() {
            let pic = if item.message.is_some() {
                gtk::Picture::new()
            } else {
                gtk::Picture::for_filename(&item.path)
            };
            pic.set_content_fit(gtk::ContentFit::Contain);
            pic.set_can_shrink(true);
            pic.set_hexpand(true);
            pic.set_vexpand(true);
            pic.set_margin_top(FOCUS_MEDIA_INSET);
            pic.set_margin_bottom(FOCUS_MEDIA_INSET);
            pic.set_margin_start(FOCUS_MEDIA_INSET);
            pic.set_margin_end(FOCUS_MEDIA_INSET);
            let frame: FlyFrame = glib::Object::new();
            frame.set_hexpand(true);
            frame.set_vexpand(true);
            frame
                .imp()
                .origin
                .replace((position == initial).then_some(origin).flatten());
            frame.imp().overlay.set(Some(&root));
            frame.imp().zoom.set(1.);
            frame
                .imp()
                .clip_enabled
                .set(position == initial && source_clip.is_some());
            if position == initial
                && let Some(radii) = source_clip
            {
                frame.imp().clip_radii.set(radii);
            }
            frame.append(&pic);
            stack.add_named(&frame, Some(&item.id));
            pictures.push(pic);
            frames.push(frame);
        }
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .valign(gtk::Align::Start)
            .build();
        let back = icon_button("go-previous-symbolic", "Back");
        header.pack_start(&back);
        header.set_title_widget(Some(&gtk::Box::new(gtk::Orientation::Horizontal, 0)));
        // A local file, such as a link preview's picture, is no chat attachment to download, but
        // it can still be edited.
        let signed_in = !ui.state.borrow().account.is_empty();
        let download = icon_button("folder-download-symbolic", "Download a copy");
        download.set_visible(signed_in && items.iter().all(|item| item.message.is_some()));
        let edit = icon_button("document-edit-symbolic", "Edit a copy and add it to your message");
        edit.set_visible(signed_in);
        let fullscreen = icon_button("view-fullscreen-symbolic", "Fullscreen");
        let end_controls = bx(false, 0);
        let motion_button=crate::motion_photo_ui::button();
        end_controls.append(&motion_button);
        let star = crate::gif_star::Star::toolbar();
        end_controls.append(&star.button().clone());
        end_controls.append(&edit);
        end_controls.append(&download);
        end_controls.append(&fullscreen);
        header.pack_end(&end_controls);
        let top = bx(true, 0);
        top.add_css_class("media-controls-top");
        top.append(&header);
        let reveal = |child: &gtk::Widget, horizontal, vertical| {
            gtk::Revealer::builder()
                .child(child)
                .reveal_child(true)
                .transition_type(gtk::RevealerTransitionType::Crossfade)
                .transition_duration(180)
                .halign(horizontal)
                .valign(vertical)
                .build()
        };
        let top_revealer = reveal(top.upcast_ref(), gtk::Align::Fill, gtk::Align::Start);
        root.add_overlay(&top_revealer);
        let previous = icon_button("go-previous-symbolic", "Previous media");
        previous.add_css_class("circular");
        previous.add_css_class("media-viewer-arrow");
        previous.set_halign(gtk::Align::Start);
        let previous_revealer =
            reveal(previous.upcast_ref(), gtk::Align::Start, gtk::Align::Center);
        root.add_overlay(&previous_revealer);
        let next = icon_button("go-next-symbolic", "Next media");
        next.add_css_class("circular");
        next.add_css_class("media-viewer-arrow");
        next.set_halign(gtk::Align::End);
        let next_revealer = reveal(next.upcast_ref(), gtk::Align::End, gtk::Align::Center);
        root.add_overlay(&next_revealer);
        // Keep the controls owner separate from the viewer's single video paintable.
        let controls_mount = bx(true, 0);
        controls_mount.add_css_class("galeria-video-controls");
        controls_mount.add_css_class("galeria-video");
        let video_controls = reveal(
            controls_mount.upcast_ref(),
            gtk::Align::Fill,
            gtk::Align::End,
        );
        video_controls.set_reveal_child(false);
        root.add_overlay(&video_controls);
        let replay_mount = bx(true, 0);
        replay_mount.set_halign(gtk::Align::Center);
        replay_mount.set_valign(gtk::Align::Center);
        root.add_overlay(&replay_mount);
        let preview_status = label("Loading preview…", "");
        preview_status.set_halign(gtk::Align::Center);
        preview_status.set_valign(gtk::Align::Center);
        preview_status.set_visible(false);
        root.add_overlay(&preview_status);
        let zoom_reset = gtk::Button::builder()
            .label("100%")
            .tooltip_text("Reset zoom (0)")
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Start)
            .margin_top(56)
            .visible(false)
            .build();
        zoom_reset.add_css_class("osd");
        zoom_reset.add_css_class("pill");
        let zoom_revealer = reveal(
            zoom_reset.upcast_ref(),
            gtk::Align::Center,
            gtk::Align::Start,
        );
        root.add_overlay(&zoom_revealer);
        // Clapper's owning video widget spans the stage; keep visible chrome above its hit surface.
        for chrome in [
            &top_revealer,
            &previous_revealer,
            &next_revealer,
            &zoom_revealer,
        ] {
            root.remove_overlay(chrome);
            root.add_overlay(chrome);
        }
        let viewer = Rc::new(Self {
            root,
            backdrop,
            ui: Rc::downgrade(ui),
            stack,
            frames: RefCell::new(frames),
            pictures: RefCell::new(pictures),
            source: RefCell::new(source.map(|w| w.downgrade())),
            index: Cell::new(initial),
            neighbours_pending: Cell::new(false),
            owner: ui.state.borrow().account.clone(),
            peer: ui.state.borrow().current().jid.clone(),
            generation: ui.generation.get(),
            preview_status,
            items: RefCell::new(items),
            fullscreen,
            edit: edit.clone(),
            star: star.clone(),
            star_path: RefCell::new(None),
            previous,
            next,
            video_controls,
            controls_mount,
            replay_mount,
            motion_button,
            motions: RefCell::new(HashMap::new()),
            _open: crate::focus_pause::ViewerGuard::new(),
            active_video: RefCell::new(None),
            playbacks: RefCell::new(HashMap::new()),
            progressive: ui.progressive.viewer(),
            progress: Cell::new(0.),
            closing: Cell::new(false),
            was_fullscreen: ui.window.is_fullscreen(),
            animation: RefCell::new(None),
            fullscreen_signal: RefCell::new(None),
            controls: vec![
                top_revealer,
                previous_revealer,
                next_revealer,
                zoom_revealer,
            ],
            controls_timer: RefCell::new(None),
            zoom_reset,
        });
        let weak = Rc::downgrade(&viewer);
        back.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.close()
            }
        });
        let weak = Rc::downgrade(&viewer);
        edit.connect_clicked(move |_| {
            let Some(viewer) = weak.upgrade() else { return };
            let Some(ui) = viewer.ui.upgrade().filter(|ui| {
                ui.generation.get() == viewer.generation
                    && ui.state.borrow().account == viewer.owner
                    && ui.state.borrow().current().jid == viewer.peer
            }) else {
                return;
            };
            let item = viewer.items.borrow()[viewer.index.get()].clone();
            // A link preview's picture is already a local file; a chat picture must be downloaded.
            let path = if item.message.is_none() {
                item.path
            } else {
                let Some(file) = ui
                    .store
                    .message(&viewer.owner, &viewer.peer, &item.id)
                    .filter(|message| !message.retracted)
                    .and_then(|message| message.attachment)
                else {
                    ui.notice("This media is no longer available");
                    return;
                };
                match ui.downloads.borrow().status(&viewer.owner, &file) {
                    Some(crate::downloads::Status::Ready(path)) if path.is_file() => path,
                    _ => {
                        ui.notice("Wait for this picture to finish downloading, then edit it");
                        return;
                    }
                }
            };
            // Judged by what the file is, not what it is called.
            if let Err(reason) = crate::picture_editor_ui::check_editable_file(&path) {
                ui.notice(reason);
                return;
            }
            // The edit is a new picture: it never replaces the one in the chat. When Done is pressed
            // it is added to the message being written, where a caption can go with it and Send
            // sends it.
            let (owner, peer, viewer_weak, ui_weak) = (viewer.owner.clone(), viewer.peer.clone(), weak.clone(), Rc::downgrade(&ui));
            ui.open_picture_editor(path, move |edited| {
                let Some(ui) = ui_weak.upgrade() else {
                    crate::picture_editor_ui::discard_edited(Some(edited));
                    return;
                };
                match ui.accept_edited_copy(&owner, &peer, edited) {
                    Ok(()) => {
                        if let Some(viewer) = viewer_weak.upgrade() {
                            viewer.close();
                        }
                        ui.show_chat();
                        ui.notice("Edited copy added to your message. Press Send to send it");
                    }
                    Err(reason) => ui.notice(reason),
                }
            });
        });
        let weak = Rc::downgrade(&viewer);
        star.connect_requested(move |star, want| {
            let Some(viewer) = weak.upgrade() else { return };
            let Some(path) = viewer.star_path.borrow().clone() else {
                star.set_saved(!want);
                return;
            };
            let title = viewer.star_title();
            star.set_busy(true);
            let (star, owner) = (star.clone(), viewer.owner.clone());
            glib::spawn_future_local(async move {
                let result = crate::image_ui::set_gif_favorite(&owner, path, title, want).await;
                star.set_busy(false);
                if let Err(error) = result {
                    star.set_saved(!want);
                    star.button().set_tooltip_text(Some(&error.to_string()));
                }
            });
        });
        let weak = Rc::downgrade(&viewer);
        download.connect_clicked(move |_| {
            let Some(viewer) = weak.upgrade() else { return };
            let Some(ui) = viewer.ui.upgrade().filter(|ui| {
                ui.generation.get() == viewer.generation
                    && ui.state.borrow().account == viewer.owner
                    && ui.state.borrow().current().jid == viewer.peer
            }) else {
                return;
            };
            let id = viewer.items.borrow()[viewer.index.get()].id.clone();
            let Some(file) = ui
                .store
                .message(&viewer.owner, &viewer.peer, &id)
                .filter(|message| !message.retracted)
                .and_then(|message| message.attachment)
            else {
                ui.notice("This media is no longer available");
                return;
            };
            match ui.downloads.borrow().status(&viewer.owner, &file) {
                Some(crate::downloads::Status::Ready(path)) if path.is_file() => {
                    ui.save_attachment(&id, &path)
                }
                _ => ui.notice("Wait for this media to finish downloading"),
            }
        });
        let weak = Rc::downgrade(&viewer);
        viewer.previous.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.move_by(-1)
            }
        });
        let weak = Rc::downgrade(&viewer);
        viewer.next.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.move_by(1)
            }
        });
        let window = ui.window.downgrade();
        viewer.fullscreen.connect_clicked(move |_| {
            if let Some(w) = window.upgrade() {
                if w.is_fullscreen() {
                    w.unfullscreen()
                } else {
                    w.fullscreen()
                }
            }
        });
        let weak = Rc::downgrade(&viewer);
        let signal = ui.window.connect_fullscreened_notify(move |_| {
            if let Some(v) = weak.upgrade() {
                v.fullscreen_changed()
            }
        });
        viewer.fullscreen_signal.replace(Some(signal));
        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(&viewer);
        motion.connect_motion(move |_, _, _| {
            if let Some(viewer) = weak.upgrade() {
                viewer.reveal_controls();
            }
        });
        viewer.root.add_controller(motion);
        let key = gtk::EventControllerKey::new();
        key.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&viewer);
        key.connect_key_pressed(move |_, key, _, _| {
            if let Some(v) = weak.upgrade() {
                v.reveal_controls();
                match key {
                    gdk::Key::Escape => v.close(),
                    gdk::Key::Left => v.move_by(-1),
                    gdk::Key::Right => v.move_by(1),
                    gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add => v.zoom_by(1.25),
                    gdk::Key::minus | gdk::Key::KP_Subtract => v.zoom_by(0.8),
                    gdk::Key::_0 | gdk::Key::KP_0 => v.reset_zoom(),
                    gdk::Key::space if v.active_video.borrow().is_some() => {
                        let video = v.active_video.borrow();
                        let media = &video.as_ref().unwrap().media;
                        media.set_playing(!media.is_playing());
                    }
                    _ => return glib::Propagation::Proceed,
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        viewer.root.add_controller(key);
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&viewer);
        click.connect_released(move |_, presses, x, y| {
            let Some(viewer) = weak
                .upgrade()
                .filter(|v| presses == 1 && v.progress.get() >= 0.99)
            else {
                return;
            };
            let mut target = viewer.root.pick(x, y, gtk::PickFlags::DEFAULT);
            while let Some(widget) = target {
                if widget.is::<gtk::Button>()
                    || widget.is::<gtk::Range>()
                    || widget.is::<gtk::MediaControls>()
                    || widget.is::<adw::HeaderBar>()
                {
                    return;
                }
                target = widget.parent();
            }
            let inside = viewer.media_contains(x, y);
            if !inside {
                viewer.close();
            } else {
                let id=viewer.items.borrow()[viewer.index.get()].id.clone();
                if let Some(motion)=viewer.motions.borrow().get(&id){motion.play();}
                viewer.reveal_controls();
            }
        });
        viewer.root.add_controller(click);
        let weak=Rc::downgrade(&viewer);
        viewer.motion_button.connect_clicked(move |_|{
            if let Some(viewer)=weak.upgrade(){
                let id=viewer.items.borrow()[viewer.index.get()].id.clone();
                if let Some(motion)=viewer.motions.borrow().get(&id){motion.play();}
            }
        });
        let context = gtk::GestureClick::new();
        context.set_button(gdk::BUTTON_SECONDARY);
        context.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&viewer);
        context.connect_pressed(move |gesture, _, x, y| {
            if let Some(viewer) = weak.upgrade().filter(|viewer| !viewer.closing.get()) {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                viewer.context_menu(x, y);
            }
        });
        viewer.root.add_controller(context);
        let swipe = gtk::GestureSwipe::new();
        let weak = Rc::downgrade(&viewer);
        swipe.connect_swipe(move |_, x, y| {
            if x.abs() > y.abs() {
                if let Some(v) = weak.upgrade().filter(|v| !v.is_zoomed()) {
                    v.move_by(if x > 0. { -1 } else { 1 })
                }
            }
        });
        viewer.root.add_controller(swipe);
        viewer.install_zoom();
        if viewer.live() {
            let pictures = viewer.pictures.borrow().clone();
            let items = viewer.items.borrow().clone();
            for (item, picture) in items.iter().zip(&pictures) {
                viewer.watch_image(item.id.clone(), picture);
            }
            if let Some(source) = viewer
                .source
                .borrow()
                .as_ref()
                .and_then(|source| source.upgrade())
            {
                fn find(w: &gtk::Widget) -> Option<gdk::Paintable> {
                    if let Some(p) = w.downcast_ref::<gtk::Picture>() {
                        return p.paintable();
                    }
                    if let Some(p) = w.downcast_ref::<AspectImage>() {
                        return p.paintable();
                    }
                    let mut c = w.first_child();
                    while let Some(w) = c {
                        c = w.next_sibling();
                        if let Some(p) = find(&w) {
                            return Some(p);
                        }
                    }
                    None
                }
                if let Some(p) = find(&source) {
                    pictures[initial].set_paintable(Some(&p));
                }
            }
        }
        viewer.move_by(0);
        viewer.fullscreen_changed();
        viewer
    }
    fn replace_source(&self, source: Option<gtk::Widget>) {
        let mut current = self.source.borrow_mut();
        let old = current.as_ref().and_then(|source| source.upgrade());
        if old == source {
            return;
        }
        if let Some(old) = old {
            old.set_opacity(1.);
        }
        if let Some(source) = source.as_ref() {
            source.set_opacity(0.);
        }
        *current = source.map(|source| source.downgrade());
    }
    /// Whether the items are the chat's messages. A local file, such as a link preview's
    /// picture, has no message: looking it up would find nothing and close the viewer.
    fn live(&self) -> bool {
        !self.owner.is_empty() && self.items.borrow().iter().all(|item| item.message.is_some())
    }
    fn refresh_source(&self) -> Option<gtk::Widget> {
        if !self.live() {
            return self
                .source
                .borrow()
                .as_ref()
                .and_then(|source| source.upgrade());
        }
        let ui = self.ui.upgrade()?;
        let id = self.items.borrow().get(self.index.get())?.id.clone();
        let source = ui
            .bubbles
            .borrow()
            .get(&id)
            .and_then(|bubble| message_media_source(bubble, &id))
            .filter(|source| ui.in_chat_viewport(source));
        self.replace_source(source.clone());
        source
    }
    fn clear_close_targets(&self) {
        for frame in self.frames.borrow().iter() {
            frame.imp().origin.replace(None);
            frame.imp().clip_enabled.set(false);
            frame.set_opacity(1.);
        }
    }
    fn animate(&self, p: f64) {
        let p = p * p * (3. - 2. * p);
        self.progress.set(p);
        self.backdrop.set_opacity(p);
        for control in &self.controls {
            control.set_opacity(p);
        }
        self.preview_status.set_opacity(p);
        self.replay_mount.set_opacity(p);
        self.video_controls.set_opacity(p);
        for f in self.frames.borrow().iter() {
            f.set_opacity(if f.imp().origin.borrow().is_some() {
                1.
            } else {
                p
            });
            f.imp().progress.set(p);
            f.queue_draw()
        }
    }
    pub fn open(self: &Rc<Self>) {
        // A viewer that closed while it was being built must not come back: it would stay on
        // screen with every way out ignoring it, since closing it again does nothing.
        if self.closing.get() {
            return;
        }
        self.refresh_edit();
        if let Some(source) = self
            .source
            .borrow()
            .as_ref()
            .and_then(|source| source.upgrade())
        {
            source.set_opacity(0.);
        }
        self.backdrop.set_opacity(0.);
        for control in &self.controls {
            control.set_opacity(0.);
        }
        self.preview_status.set_opacity(0.);
        self.replay_mount.set_opacity(0.);
        self.video_controls.set_opacity(0.);
        self.root.grab_focus();
        let weak = Rc::downgrade(self);
        let a = adw::TimedAnimation::new(
            &self.root,
            0.,
            1.,
            360,
            adw::CallbackAnimationTarget::new(move |p| {
                if let Some(v) = weak.upgrade() {
                    v.animate(p)
                }
            }),
        );
        a.play();
        self.animation.replace(Some(a));
    }
    /// The Edit button is there on pictures and always clickable: what the editor can open is
    /// decided from the downloaded file's header when it is pressed, which can then say why not,
    /// instead of a button greyed out or missing for a reason nobody can see.
    fn refresh_edit(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let id = self.items.borrow().get(self.index.get()).map(|item| item.id.clone());
        let attachment = id.and_then(|id| ui.store.message(&self.owner, &self.peer, &id)).and_then(|message| message.attachment);
        self.edit.set_visible(edit_button_shown(!self.owner.is_empty(), attachment.as_ref()));
        self.edit.set_sensitive(true);
        self.edit.set_tooltip_text(Some("Edit a copy and add it to your message"));
        self.refresh_star(&ui, attachment);
    }
    fn star_title(&self) -> String {
        let ui = self.ui.upgrade();
        let id = self.items.borrow().get(self.index.get()).map(|item| item.id.clone());
        ui.zip(id)
            .and_then(|(ui, id)| ui.store.message(&self.owner, &self.peer, &id))
            .and_then(|message| message.attachment)
            .map(|file| file.name.trim_end_matches(".gif").to_owned())
            .unwrap_or_default()
    }
    /// The star is for GIFs that are fully downloaded; it reflects whether they are saved.
    fn refresh_star(self: &Rc<Self>, ui: &Rc<Ui>, attachment: Option<crate::file_share::Attachment>) {
        self.star_path.replace(None);
        self.star.set_eligible(false);
        let Some(file) = attachment.filter(|file| file.mime == "image/gif" && !file.sticker) else { return };
        let Some(crate::downloads::Status::Ready(path)) = ui.downloads.borrow().status(&self.owner, &file) else { return };
        if !path.is_file() {
            return;
        }
        let (weak, owner, index) = (Rc::downgrade(self), self.owner.clone(), self.index.get());
        glib::spawn_future_local(async move {
            let saved = crate::image_ui::gif_is_favorite(&owner, path.clone()).await;
            let Some(viewer) = weak.upgrade().filter(|v| v.index.get() == index && !v.closing.get()) else { return };
            viewer.star_path.replace(Some(path));
            viewer.star.set_saved(saved);
            viewer.star.set_eligible(true);
        });
    }
    fn move_by(self: &Rc<Self>, delta: i32) {
        if self.closing.get() {
            return;
        }
        let previous = self.index.get();
        let index =
            (previous as i32 + delta).clamp(0, self.items.borrow().len() as i32 - 1) as usize;
        if index == previous && delta != 0 {
            return;
        }
        self.reset_zoom();
        self.set_active_video(None);
        if index != previous {
            self.replace_source(None);
            self.clear_close_targets();
        }
        self.index.set(index);
        self.refresh_edit();
        self.update_position(delta);
        self.root.grab_focus();
        if self.live() {
            let Some(ui) = self.ui.upgrade().filter(|ui| {
                ui.generation.get() == self.generation
                    && ui.state.borrow().account == self.owner
                    && ui.state.borrow().current().jid == self.peer
            }) else {
                self.close();
                return;
            };
            let id = self.items.borrow()[index].id.clone();
            let Some(message) = ui
                .store
                .message(&self.owner, &self.peer, &id)
                .filter(crate::media_store::carousel_candidate)
            else {
                self.close();
                return;
            };
            let loaded = ui
                .state
                .borrow()
                .current()
                .messages
                .iter()
                .any(|message| message.id == id);
            if loaded {
                ui.render_messages_at(crate::messages::ScrollTarget::Message(id.clone()));
            } else {
                ui.load_timeline(Some(id.clone()));
            }
            let file = message.attachment.as_ref().unwrap();
            let state = ui.downloads.borrow().status(&self.owner, file);
            if !matches!(
                state,
                Some(crate::downloads::Status::Ready(_) | crate::downloads::Status::Running { .. })
            ) {
                if let Err(reason) = ui.downloads.borrow_mut().start(&self.owner, file.clone()) {
                    ui.notice(reason);
                }
            }
            self.refresh_neighbours();
            let weak = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(viewer) = weak.upgrade().filter(|viewer| !viewer.closing.get()) {
                    viewer.refresh_source();
                    viewer.root.grab_focus();
                }
            });
        }
    }
    fn refresh_neighbours(self: &Rc<Self>) {
        if self.neighbours_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        let id = self.items.borrow()[self.index.get()].id.clone();
        glib::MainContext::default().spawn_local(async move {
            let Some(viewer) = weak.upgrade() else { return };
            let Some(ui) = viewer.ui.upgrade() else {
                return;
            };
            let owner = viewer.owner.clone();
            let peer = viewer.peer.clone();
            let target = id.clone();
            let result = ui
                .store
                .read_snapshot(move |store| store.media_window(&owner, &peer, &target))
                .await;
            viewer.neighbours_pending.set(false);
            if viewer.closing.get()
                || ui.generation.get() != viewer.generation
                || ui.state.borrow().account != viewer.owner
                || ui.state.borrow().current().jid != viewer.peer
            {
                return;
            }
            if viewer.items.borrow()[viewer.index.get()].id != id {
                viewer.refresh_neighbours();
                return;
            }
            match result {
                Ok(window) if !window.messages.is_empty() => viewer.apply_media_window(window),
                Ok(_) => viewer.close(),
                Err(_) => ui.notice("Adjacent photos could not be loaded"),
            }
        });
    }
    fn apply_media_window(self: &Rc<Self>, window: crate::media_store::MediaWindow) {
        self.index.set(window.index);
        let items: Vec<_> = window.messages.into_iter().map(MediaItem::live).collect();
        let mut frames = vec![];
        let mut pictures = vec![];
        for item in &items {
            if let Some(frame) = self
                .stack
                .child_by_name(&item.id)
                .and_downcast::<FlyFrame>()
            {
                let pic = frame.first_child().and_downcast::<gtk::Picture>().unwrap();
                frames.push(frame);
                pictures.push(pic);
            } else {
                let pic = gtk::Picture::builder()
                    .can_shrink(true)
                    .content_fit(gtk::ContentFit::Contain)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                pic.set_margin_top(FOCUS_MEDIA_INSET);
                pic.set_margin_bottom(FOCUS_MEDIA_INSET);
                pic.set_margin_start(FOCUS_MEDIA_INSET);
                pic.set_margin_end(FOCUS_MEDIA_INSET);
                let frame: FlyFrame = glib::Object::new();
                frame.set_hexpand(true);
                frame.set_vexpand(true);
                frame.imp().overlay.set(Some(&self.root));
                frame.imp().progress.set(self.progress.get());
                frame.imp().zoom.set(1.);
                frame.append(&pic);
                self.stack.add_named(&frame, Some(&item.id));
                self.watch_image(item.id.clone(), &pic);
                frames.push(frame);
                pictures.push(pic);
            }
        }
        let old = self.frames.replace(frames);
        self.pictures.replace(pictures);
        self.items.replace(items);
        // Only now do the index and the items agree, so only now can the button be judged.
        self.refresh_edit();
        self.motions.borrow_mut().retain(|id,_|self.items.borrow().iter().any(|item|&item.id==id));
        for frame in old {
            if !self.frames.borrow().iter().any(|f| f == &frame) {
                self.stack.remove(&frame);
            }
        }
        self.fullscreen_changed();
        self.update_position(0);
        self.refresh_source();
        self.root.grab_focus();
    }
    fn update_position(&self, delta: i32) {
        let i = self.index.get();
        let items = self.items.borrow();
        self.stack.set_transition_type(if delta > 0 {
            gtk::StackTransitionType::SlideLeft
        } else {
            gtk::StackTransitionType::SlideRight
        });
        self.stack.set_visible_child_name(&items[i].id);
        self.previous.set_visible(items.len() > 1);
        self.next.set_visible(items.len() > 1);
        self.previous.set_sensitive(i > 0);
        self.next.set_sensitive(i + 1 < items.len());
        self.progressive.keep_only(&items[i].id);
    }
    fn watch_image(self: &Rc<Self>, id: String, picture: &gtk::Picture) {
        let weak = Rc::downgrade(self);
        let p = picture.downgrade();
        let loaded_edge = Cell::new(0u32);
        let mut playing = false;
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let (Some(viewer), Some(picture)) = (weak.upgrade(), p.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            if viewer.closing.get() {
                return glib::ControlFlow::Break;
            }
            let Some(ui) = viewer.ui.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if ui.generation.get() != viewer.generation
                || ui.state.borrow().account != viewer.owner
                || ui.state.borrow().current().jid != viewer.peer
            {
                viewer.close();
                return glib::ControlFlow::Break;
            }
            let Some(index) = viewer.items.borrow().iter().position(|item| item.id == id) else {
                return glib::ControlFlow::Break;
            };
            let active = viewer.index.get();
            if active.abs_diff(index) > 10 {
                return glib::ControlFlow::Continue;
            }
            let current = index == active;
            if current {viewer.motion_button.set_visible(viewer.motions.borrow().contains_key(&id));}
            else {viewer.motions.borrow_mut().remove(&id);}
            let edge = if current { 4096 } else { 384 };
            let Some(message) = ui
                .store
                .message(&viewer.owner, &viewer.peer, &id)
                .filter(crate::media_store::carousel_candidate)
            else {
                if current {
                    viewer.close();
                } else {
                    viewer.refresh_neighbours();
                }
                return glib::ControlFlow::Break;
            };
            let Some(file) = message.attachment else {
                viewer.close();
                return glib::ControlFlow::Break;
            };
            if !current && loaded_edge.get() == edge {
                return glib::ControlFlow::Continue;
            }
            if !current
                && viewer.pictures.borrow()[viewer.index.get()]
                    .paintable()
                    .is_none()
            {
                return glib::ControlFlow::Continue;
            }
            if file.video_candidate() {
                if !current {
                    if let Some(player) = ui.images.borrow_mut().video(&file.key()) {
                        if player.media.is_prepared() {
                            picture.set_paintable(Some(&player.media.current_image()));
                        }
                    }
                    return glib::ControlFlow::Continue;
                }
                let Some(path) = ui.cached_image_source(&file) else {
                    if current {
                        let status = ui.downloads.borrow().status(&viewer.owner, &file);
                        viewer.preview_status.set_text(&crate::attachment_ui::download_status(status.as_ref()));
                        viewer.preview_status.set_visible(true);
                        viewer.progressive.offer(&ui, &viewer.owner, &id, &file, &viewer.root, &picture, &viewer.preview_status);
                    }
                    return glib::ControlFlow::Continue;
                };
                if viewer.progressive.hand_over(&ui, &id, &file, &path) {
                    return glib::ControlFlow::Continue;
                }
                let player = viewer
                    .playbacks
                    .borrow()
                    .get(&id)
                    .cloned()
                    .or_else(|| ui.video(&file, &path));
                let Some(player) = player else {
                    if current {
                        viewer.preview_status.set_text("Preparing video…");
                        viewer.preview_status.set_visible(true);
                    }
                    return glib::ControlFlow::Continue;
                };
                if player.media.error().is_some() {
                    if current {
                        viewer.set_active_video(None);
                        viewer.preview_status.set_text("Video playback unavailable");
                        viewer.preview_status.set_visible(true);
                    }
                    return glib::ControlFlow::Continue;
                }
                {
                    let mut playbacks = viewer.playbacks.borrow_mut();
                    playbacks.clear();
                    playbacks.insert(id.clone(), player.clone());
                }
                if current {
                    // Clapper must be mapped before it can preroll its real controls and sink.
                    viewer.set_active_video(Some(player.clone()));
                    viewer.progressive.settle(&id, &player.media);
                }
                if !player.media.is_prepared() || !player.media.has_video() {
                    if current {
                        viewer.preview_status.set_text("Preparing video…");
                        viewer.preview_status.set_visible(true);
                    }
                    return glib::ControlFlow::Continue;
                }
                picture.set_paintable(Some(&player.media));
                if current {
                    viewer.preview_status.set_visible(false);
                }
                return glib::ControlFlow::Continue;
            }
            if loaded_edge.get() == edge {
                if index == viewer.index.get() {
                    viewer.preview_status.set_visible(false);
                }
                return glib::ControlFlow::Continue;
            }
            if index == viewer.index.get() {
                let status = ui.downloads.borrow().status(&viewer.owner, &file);
                let feedback = crate::attachment_ui::download_status(status.as_ref());
                viewer.preview_status.set_text(&feedback);
                viewer
                    .preview_status
                    .set_visible(picture.paintable().is_none());
            }
            if let Some(path) = ui.cached_image_source(&file) {
                match ui.image(&file, &path, edge) {
                    Some(Ok(image)) => {
                        {
                            ui.remember_media_metadata(&viewer.owner,&viewer.peer,&id,&file,&image.mime,image.width,image.height,image.animated);
                            picture.set_paintable(Some(&image.texture));
                            if current && image.motion.is_some() && !viewer.motions.borrow().contains_key(&id) {
                                let draw=picture.downgrade();let active=Rc::downgrade(&viewer);let target_id=id.clone();
                                let controller=crate::motion_photo_ui::MotionPhoto::new(&ui,&file,&path,&picture,&viewer.motion_button,image.texture.clone().upcast(),move |paintable|{if let Some(picture)=draw.upgrade(){picture.set_paintable(Some(paintable));}},move ||active.upgrade().is_some_and(|viewer|!viewer.closing.get()&&viewer.items.borrow()[viewer.index.get()].id==target_id));
                                viewer.motions.borrow_mut().insert(id.clone(),controller);
                                if current {viewer.motion_button.set_visible(true);}
                            }
                            if current && image.animated && !playing {
                                playing = true;
                                let weak = Rc::downgrade(&viewer);
                                let id = id.clone();
                                crate::image_loader::play(
                                    &picture,
                                    path,
                                    file,
                                    2048,
                                    move |_| {
                                        weak.upgrade().is_some_and(|viewer| {
                                            !viewer.closing.get()
                                                && viewer.items.borrow()[viewer.index.get()].id
                                                    == id
                                        })
                                    },
                                    |picture, frame| picture.set_paintable(Some(&frame)),
                                );
                            }
                            loaded_edge.set(edge);
                            if index == viewer.index.get() {
                                viewer.preview_status.set_visible(false);
                            }
                        }
                    }
                    Some(Err(_)) if index == viewer.index.get() => {
                        viewer.preview_status.set_text("Image preview unavailable");
                        viewer
                            .preview_status
                            .set_visible(picture.paintable().is_none());
                    }
                    _ => {}
                }
            }
            glib::ControlFlow::Continue
        });
    }
    fn context_menu(self: &Rc<Self>, x: f64, y: f64) {
        let Some(ui) = self.ui.upgrade().filter(|ui| {
            ui.generation.get() == self.generation
                && ui.state.borrow().account == self.owner
                && ui.state.borrow().current().jid == self.peer
        }) else {
            return;
        };
        self.reveal_controls();
        let item = self.items.borrow()[self.index.get()].clone();
        let popover = gtk::Popover::builder().has_arrow(false).build();
        popover.add_css_class("message-menu");
        popover.set_parent(&self.root);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        let menu = bx(true, 2);
        menu.add_css_class("message-menu-panel");
        for (title, copy) in [("Copy Media", true), ("Save As…", false), ("Open in App", false)] {
            let button = gtk::Button::with_label(title);
            crate::widgets::style_context_button(&button);
            let weak = Rc::downgrade(&ui);
            let viewer = Rc::downgrade(self);
            let popup = popover.downgrade();
            let id = item.id.clone();
            button.connect_clicked(move |_| {
                if let Some(popup) = popup.upgrade() {
                    popup.popdown();
                }
                let (Some(ui), Some(viewer)) = (weak.upgrade(), viewer.upgrade()) else {
                    return;
                };
                if ui.generation.get() != viewer.generation
                    || ui.state.borrow().account != viewer.owner
                    || ui.state.borrow().current().jid != viewer.peer
                {
                    return;
                }
                if title == "Open in App" {
                    ui.open_in_app(&id);
                } else if copy {
                    ui.copy_attachment(&id);
                } else if let Some(file) = ui
                    .store
                    .message(&viewer.owner, &viewer.peer, &id)
                    .and_then(|message| message.attachment)
                {
                    match ui.downloads.borrow().status(&viewer.owner, &file) {
                        Some(crate::downloads::Status::Ready(path)) => {
                            ui.save_attachment(&id, &path)
                        }
                        _ => ui.notice("Download this media before saving it"),
                    }
                }
            });
            menu.append(&button);
        }
        popover.set_child(Some(&menu));
        popover.connect_closed(|popover| {
            if popover.parent().is_some() {
                popover.unparent();
            }
        });
        popover.popup();
    }
    fn reveal_controls(self: &Rc<Self>) {
        for control in &self.controls {
            control.set_reveal_child(true);
        }
        self.video_controls
            .set_reveal_child(self.active_video.borrow().is_some());
        if let Some(timer) = self.controls_timer.borrow_mut().take() {
            timer.remove();
        }
        if self
            .ui
            .upgrade()
            .is_some_and(|ui| ui.window.is_fullscreen())
        {
            let weak = Rc::downgrade(self);
            let timer = glib::timeout_add_local_once(Duration::from_secs(3), move || {
                if let Some(viewer) = weak.upgrade() {
                    viewer.controls_timer.borrow_mut().take();
                    for control in &viewer.controls {
                        control.set_reveal_child(false);
                    }
                    viewer.video_controls.set_reveal_child(false);
                }
            });
            self.controls_timer.replace(Some(timer));
        }
    }
    fn fullscreen_changed(self: &Rc<Self>) {
        self.reset_zoom();
        self.reveal_controls();
        let Some(ui) = self.ui.upgrade() else { return };
        let full = ui.window.is_fullscreen();
        for pic in self.pictures.borrow().iter() {
            let margin = FOCUS_MEDIA_INSET;
            pic.set_margin_top(margin);
            pic.set_margin_bottom(margin);
            pic.set_margin_start(margin);
            pic.set_margin_end(margin)
        }
        self.fullscreen.set_icon_name(if full {
            "view-restore-symbolic"
        } else {
            "view-fullscreen-symbolic"
        });
    }
    fn set_active_video(&self, player: Option<Rc<crate::video_ui::Playback>>) {
        let unchanged = self
            .active_video
            .borrow()
            .as_ref()
            .zip(player.as_ref())
            .is_some_and(|(current, next)| Rc::ptr_eq(current, next));
        if unchanged {
            return;
        }
        if let Some(current) = self.active_video.borrow_mut().take() {
            if current.controls.parent().as_ref() == Some(self.controls_mount.upcast_ref()) {
                self.controls_mount.remove(&current.controls);
            }
            if current.replay.parent().as_ref() == Some(self.replay_mount.upcast_ref()) {
                self.replay_mount.remove(&current.replay);
            }
            let poster = current.media.current_image();
            for picture in self.pictures.borrow().iter() {
                if picture.paintable().is_some_and(|image| {
                    image.downcast_ref::<gtk::MediaStream>() == Some(&current.media)
                }) {
                    picture.set_paintable(Some(&poster));
                }
            }
            current.media.pause();
            current.media.set_muted(true);
            current.media.set_loop(true);
            current.expanded.set(false);
        }
        if let Some(player) = player {
            player.expanded.set(true);
            // Shown in the viewer on purpose: previews being off does not hold it.
            crate::focus_pause::mark_explicit(&player.media);
            player.media.set_loop(false);
            player.media.set_muted(false);
            self.controls_mount.append(&player.controls);
            self.replay_mount.append(&player.replay);
            self.video_controls.set_reveal_child(true);
            player.media.play();
            self.active_video.replace(Some(player));
            self.root.grab_focus();
        } else {
            self.video_controls.set_reveal_child(false);
        }
    }
    pub fn close_immediate(self: &Rc<Self>) {
        self.closing.set(true);
        self.set_active_video(None);
        self.progressive.clear();
        if let Some(source) = self
            .source
            .borrow()
            .as_ref()
            .and_then(|source| source.upgrade())
        {
            source.set_opacity(1.);
        }
        if let Some(timer) = self.controls_timer.borrow_mut().take() {
            timer.remove();
        }
        if let Some(animation) = self.animation.borrow_mut().take() {
            animation.pause();
        }
        if let Some(ui) = self.ui.upgrade() {
            if let Some(signal) = self.fullscreen_signal.borrow_mut().take() {
                ui.window.disconnect(signal);
            }
            if !self.was_fullscreen && ui.window.is_fullscreen() {
                ui.window.unfullscreen();
            }
            if self.root.parent().is_some() {
                ui.overlay.remove_overlay(&self.root);
            }
            if ui
                .active_media
                .borrow()
                .as_ref()
                .is_some_and(|active| Rc::ptr_eq(active, self))
            {
                ui.active_media.borrow_mut().take();
            }
        }
    }
    pub fn close(self: &Rc<Self>) {
        if self.closing.replace(true) {
            return;
        }
        self.reset_zoom();
        self.set_active_video(None);
        self.progressive.clear();
        let Some(ui) = self.ui.upgrade() else { return };
        if let Some(a) = self.animation.borrow().as_ref() {
            a.pause()
        }
        let source = self.refresh_source();
        let origin = source
            .as_ref()
            .and_then(|source| source.compute_bounds(&ui.overlay));
        let radii = source.as_ref().and_then(inline_media_radii);
        self.clear_close_targets();
        if let Some(frame) = self.frames.borrow().get(self.index.get()) {
            frame.imp().origin.replace(origin);
            frame.imp().clip_enabled.set(radii.is_some());
            if let Some(radii) = radii {
                frame.imp().clip_radii.set(radii);
            }
        }
        if let Some(signal) = self.fullscreen_signal.borrow_mut().take() {
            ui.window.disconnect(signal)
        }
        if !self.was_fullscreen && ui.window.is_fullscreen() {
            ui.window.unfullscreen()
        }
        let weak = Rc::downgrade(self);
        let a = adw::TimedAnimation::new(
            &self.root,
            self.progress.get(),
            0.,
            360,
            adw::CallbackAnimationTarget::new(move |p| {
                if let Some(v) = weak.upgrade() {
                    v.animate(p)
                }
            }),
        );
        let v = self.clone();
        a.connect_done(move |_| {
            if let Some(source) = v
                .source
                .borrow()
                .as_ref()
                .and_then(|source| source.upgrade())
            {
                source.set_opacity(1.);
            }
            if let Some(ui) = v.ui.upgrade() {
                ui.overlay.remove_overlay(&v.root);
                if ui
                    .active_media
                    .borrow()
                    .as_ref()
                    .is_some_and(|active| Rc::ptr_eq(active, &v))
                {
                    ui.active_media.borrow_mut().take();
                }
            }
            v.animation.borrow_mut().take();
        });
        self.animation.replace(Some(a.clone()));
        a.play();
    }
}
pub struct StoryViewer {
    pub root: gtk::Overlay,
    ui: Weak<Ui>,
    index: Cell<usize>,
    picture: gtk::Picture,
    card: FlyFrame,
    caption: gtk::Label,
    owner: gtk::Label,
    avatar: adw::Avatar,
    segments: gtk::Box,
    bars: RefCell<Vec<(usize, gtk::ProgressBar)>>,
    pub pause: gtk::ToggleButton,
    reply: gtk::Entry,
    like: gtk::ToggleButton,
    elapsed: Cell<f64>,
    last: Cell<Instant>,
    held: Cell<bool>,
    pressed: Cell<Instant>,
    closing: Cell<bool>,
    timer: RefCell<Option<glib::SourceId>>,
    animation: RefCell<Option<adw::TimedAnimation>>,
    current: RefCell<Option<Story>>,
    loading: Cell<bool>,
    load_revision: Cell<u64>,
    load_cancel: RefCell<Option<gio::Cancellable>>,
    player: RefCell<Option<Rc<crate::video_ui::Playback>>>,
    _open: crate::focus_pause::ViewerGuard,
    status: gtk::Label,
    spinner: gtk::Spinner,
    retry: gtk::Button,
    edit:gtk::Button,
    delete:gtk::Button,
}
impl StoryViewer {
    fn load_story_media(self:&Rc<Self>,ui:&Rc<Ui>,story:&Story){
        let Some(mut attachment)=crate::file_share::Attachment::bare(&story.url)else{self.media_failed("This story has an invalid media address");return;};attachment.mime=story.mime.clone();
        let account=ui.state.borrow().account.clone();let revision=self.load_revision.get();let weak=Rc::downgrade(self);let story=story.clone();
        // Own uploads already retain an immutable private snapshot.
        if !story.asset.is_empty() {self.decode_story_media(std::path::PathBuf::from(&story.asset),attachment,story.mime.starts_with("video/"),revision,account);return;}
        if let Err(error)=ui.downloads.borrow_mut().start(&account,attachment.clone()){self.media_failed(error);return;}
        glib::timeout_add_local(Duration::from_millis(80),move||{
            let Some(viewer)=weak.upgrade().filter(|v|!v.closing.get()&&v.load_revision.get()==revision)else{return glib::ControlFlow::Break;};let Some(ui)=viewer.ui.upgrade().filter(|ui|ui.state.borrow().account==account)else{return glib::ControlFlow::Break;};
            let status=ui.downloads.borrow().status(&account,&attachment);
            match status {
                Some(crate::downloads::Status::Ready(path))=>{viewer.decode_story_media(path,attachment.clone(),story.mime.starts_with("video/"),revision,account.clone());return glib::ControlFlow::Break;},
                Some(crate::downloads::Status::Running{bytes,total,reconnecting})=>viewer.status.set_text(&if reconnecting{"Reconnecting to download server…".into()}else if let Some(total)=total{format!("Downloading story: {} of {}",glib::format_size(bytes),glib::format_size(total))}else{format!("Downloading story: {}",glib::format_size(bytes))}),
                Some(crate::downloads::Status::Failed(error))=>{viewer.media_failed(error);return glib::ControlFlow::Break;},
                Some(crate::downloads::Status::Cancelled)=>{viewer.media_failed("Download cancelled. Retry to view this story.");return glib::ControlFlow::Break;},
                _=>{},
            }glib::ControlFlow::Continue
        });
    }
    fn media_failed(&self,reason:&str){self.spinner.set_spinning(false);self.spinner.set_visible(false);self.status.set_text(reason);self.retry.set_visible(true);self.loading.set(true);}
    fn decode_story_media(self:&Rc<Self>,path:std::path::PathBuf,attachment:crate::file_share::Attachment,video:bool,revision:u64,account:String){
        let cancel=gio::Cancellable::new();self.load_cancel.replace(Some(cancel.clone()));self.status.set_text("Opening story…");let weak=Rc::downgrade(self);
        let animated=matches!(attachment.mime.as_str(),"image/gif"|"image/webp");let animation_path=path.clone();let animation_file=attachment.clone();
        glib::spawn_future_local(async move{
            let result=gio::spawn_blocking(move||{
                use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
                let stop=Arc::new(AtomicBool::new(false));let signal=stop.clone();cancel.connect_cancelled(move |_|signal.store(true,Ordering::Release));
                let input=crate::downloads::verified_input(&path,&attachment,&stop)?;
                if video {if !crate::video_ui::initialize(){return Err("Video playback is unavailable");}return Ok((None,Some(input)));}
                let mut decoder=crate::image_loader::Decoder::open(input,&cancel)?;
                if !matches!(decoder.mime.as_str(),"image/jpeg"|"image/png"|"image/webp"|"image/gif"){return Err("Unsupported story image");}
                Ok::<_,&str>((Some(decoder.frame(1080)?.texture),None))
            }).await;
            let Some(viewer)=weak.upgrade().filter(|v|!v.closing.get()&&v.load_revision.get()==revision)else{return;};let Some(ui)=viewer.ui.upgrade().filter(|ui|ui.state.borrow().account==account)else{return;};
            match result {
                Ok(Ok((image,input)))=>{
                    if let Some(image)=image{viewer.picture.set_paintable(Some(&image));if animated{let visible=Rc::downgrade(&viewer);crate::image_loader::play(&viewer.picture,animation_path,animation_file,1080,move |_|visible.upgrade().is_some_and(|v|!v.closing.get()&&v.load_revision.get()==revision&&!v.pause.is_active()&&!v.held.get()),|picture,frame|picture.set_paintable(Some(&frame)));}}
                    else if let Some(input)=input{let Some(player)=crate::video_ui::Playback::new(input)else{viewer.media_failed("Video playback could not start. Retry this story.");return;};crate::focus_pause::mark_explicit(&player.media);player.media.set_loop(false);player.media.set_muted(false);viewer.picture.set_paintable(Some(&player.media));if !viewer.pause.is_active(){player.media.play();}viewer.player.replace(Some(player));}
                    viewer.spinner.set_spinning(false);viewer.spinner.set_visible(false);viewer.status.set_text("");viewer.retry.set_visible(false);viewer.loading.set(false);viewer.last.set(Instant::now());
                    if let Some(story)=viewer.current.borrow_mut().as_mut(){story.seen=true;let (peer,id)=(story.jid.clone(),story.id.clone());for current in &mut ui.state.borrow_mut().stories{if current.jid==peer&&current.id==id{current.seen=true;}}
                        let weak=Rc::downgrade(&ui);glib::spawn_future_local(async move{if let Some(ui)=weak.upgrade(){let _=ui.store.write_snapshot(move|store|store.stories_mark_seen(&account,&peer,&id)).await;}});
                    }ui.refresh_stories();
                },
                Ok(Err(error))=>viewer.media_failed(error),Err(_)=>viewer.media_failed("Opening this story was interrupted. Retry the download."),
            }
        });
    }
    fn duration(&self)->f64{self.player.borrow().as_ref().map(|p|p.media.duration() as f64/1_000_000.).filter(|d|*d>0.).unwrap_or(5.).clamp(1.,600.)}
    pub fn new(ui: &Rc<Ui>, index: usize) -> Rc<Self> {
        let root = gtk::Overlay::builder()
            .hexpand(true)
            .vexpand(true)
            .focusable(true)
            .build();
        root.add_css_class("story-viewer");
        let stage = gtk::Overlay::new();
        stage.add_css_class("story-stage");
        let frame = gtk::AspectFrame::builder()
            .ratio(9. / 16.)
            .obey_child(false)
            .child(&stage)
            .hexpand(true)
            .vexpand(true)
            .build();
        let card:FlyFrame=glib::Object::new();
        card.set_hexpand(true);card.set_vexpand(true);
        card.imp().story_transition.set(true);card.imp().zoom.set(1.);
        card.append(&frame);
        root.set_child(Some(&card));
        let picture = gtk::Picture::builder()
            .can_shrink(true)
            .content_fit(gtk::ContentFit::Cover)
            .hexpand(true)
            .vexpand(true)
            .build();
        stage.set_child(Some(&picture));
        let loading = bx(true, 8);loading.set_halign(gtk::Align::Center);loading.set_valign(gtk::Align::Center);
        let spinner=gtk::Spinner::new();let status=wrap("", "caption");let retry=gtk::Button::with_label("Retry Download");retry.set_visible(false);loading.append(&spinner);loading.append(&status);loading.append(&retry);stage.add_overlay(&loading);
        let top = bx(true, 10);
        top.set_valign(gtk::Align::Start);
        top.add_css_class("story-top");
        let segments = bx(false, 4);
        segments.set_homogeneous(true);
        top.append(&segments);
        let controls = bx(false, 8);
        let avatar = adw::Avatar::new(32, None, true);
        controls.append(&avatar);
        let names = bx(true, 1);
        names.set_hexpand(true);
        let owner = text("", "heading");
        names.append(&owner);
        names.append(&text("Today", "caption"));
        controls.append(&names);
        let pause = gtk::ToggleButton::builder()
            .icon_name("media-playback-pause-symbolic")
            .tooltip_text("Pause story")
            .build();
        pause.add_css_class("flat");
        controls.append(&pause);
        let edit=icon_button("document-edit-symbolic","Edit story caption");controls.append(&edit);
        let delete=icon_button("user-trash-symbolic","Delete story");controls.append(&delete);
        let close = icon_button("window-close-symbolic", "Close story");
        controls.append(&close);
        top.append(&controls);
        stage.add_overlay(&top);
        let bottom = bx(true, 12);
        bottom.set_valign(gtk::Align::End);
        bottom.add_css_class("story-bottom");
        let caption = wrap("", "");
        bottom.append(&caption);
        let actions = bx(false, 8);
        let reply = gtk::Entry::builder()
            .placeholder_text("Reply privately…")
            .hexpand(true)
            .build();
        actions.append(&reply);
        let like = gtk::ToggleButton::with_label("♡");
        like.add_css_class("flat");
        actions.append(&like);
        let send = icon_button("mail-send-symbolic", "Send story reply");
        send.set_child(Some(&gtk::Image::from_file(asset(
            "paper-plane-symbolic.svg",
        ))));
        actions.append(&send);
        bottom.append(&actions);
        stage.add_overlay(&bottom);
        let previous = icon_button("go-previous-symbolic", "Previous story");
        previous.add_css_class("circular");
        previous.set_halign(gtk::Align::Start);
        previous.set_margin_start(16);
        root.add_overlay(&previous);
        let next = icon_button("go-next-symbolic", "Next story");
        next.add_css_class("circular");
        next.set_halign(gtk::Align::End);
        next.set_margin_end(16);
        root.add_overlay(&next);
        let v = Rc::new(Self {
            root,
            _open: crate::focus_pause::ViewerGuard::new(),
            ui: Rc::downgrade(ui),
            index: Cell::new(index),
            picture,
            card,
            caption,
            owner,
            avatar,
            segments,
            bars: RefCell::new(vec![]),
            pause,
            reply,
            like,
            elapsed: Cell::new(0.),
            last: Cell::new(Instant::now()),
            held: Cell::new(false),
            pressed: Cell::new(Instant::now()),
            closing: Cell::new(false),
            timer: RefCell::new(None),
            animation: RefCell::new(None),
            current: RefCell::new(None), loading: Cell::new(false), load_revision: Cell::new(0), load_cancel: RefCell::new(None), player: RefCell::new(None), status, spinner, retry, edit:edit.clone(),delete:delete.clone(),
        });
        let weak=Rc::downgrade(&v);v.retry.connect_clicked(move |_|{if let Some(v)=weak.upgrade(){v.load();}});
        let weak=Rc::downgrade(&v);v.pause.connect_toggled(move |button|{if let Some(v)=weak.upgrade(){if let Some(player)=v.player.borrow().as_ref(){if button.is_active(){player.media.pause();}else{player.media.play();}}}});
        let weak=Rc::downgrade(&v);edit.connect_clicked(move |_|{if let Some(v)=weak.upgrade(){let story=v.current.borrow().clone();if let (Some(ui),Some(story))=(v.ui.upgrade(),story){if story.own{v.close();ui.edit_story_caption(story);}}}});
        let weak=Rc::downgrade(&v);delete.connect_clicked(move |_|{if let Some(v)=weak.upgrade(){let story=v.current.borrow().clone();if let (Some(ui),Some(story))=(v.ui.upgrade(),story){if story.own{v.close();ui.delete_story(story);}}}});
        let weak = Rc::downgrade(&v);
        close.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.close()
            }
        });
        let weak = Rc::downgrade(&v);
        previous.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.move_by(-1)
            }
        });
        let weak = Rc::downgrade(&v);
        next.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.move_by(1)
            }
        });
        let weak = Rc::downgrade(&v);
        v.like.connect_toggled(move |b| {
            b.set_label(if b.is_active() { "♥" } else { "♡" });
            if let Some(v) = weak.upgrade() {
                if let Some(ui) = v.ui.upgrade() {
                    if let Some(story) = ui.state.borrow_mut().stories.get_mut(v.index.get()) {
                        story.liked = b.is_active();
                    }
                }
            }
        });
        let weak = Rc::downgrade(&v);
        send.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.send_reply()
            }
        });
        let weak = Rc::downgrade(&v);
        v.reply.connect_activate(move |_| {
            if let Some(v) = weak.upgrade() {
                v.send_reply()
            }
        });
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(&v);
        click.connect_pressed(move |_, _, _, _| {
            if let Some(v) = weak.upgrade() {
                v.held.set(true);
                v.pressed.set(Instant::now())
            }
        });
        let weak = Rc::downgrade(&v);
        click.connect_released(move |_, _, x, _| {
            if let Some(v) = weak.upgrade() {
                v.held.set(false);
                if v.pressed.get().elapsed() < Duration::from_millis(250) {
                    v.move_by(if x < v.picture.width() as f64 / 3. {
                        -1
                    } else {
                        1
                    })
                }
            }
        });
        v.picture.add_controller(click);
        let background=gtk::GestureClick::new();
        background.set_button(gdk::BUTTON_PRIMARY);
        background.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak=Rc::downgrade(&v);let stage=stage.downgrade();
        background.connect_released(move |gesture,presses,x,y|{
            let (Some(v),Some(stage))=(weak.upgrade(),stage.upgrade())else{return;};
            if presses!=1{return;}
            let mut target=v.root.pick(x,y,gtk::PickFlags::DEFAULT);
            while let Some(widget)=target{if widget.is::<gtk::Button>()||widget.is::<gtk::Editable>(){return;}target=widget.parent();}
            if stage.compute_bounds(&v.root).is_some_and(|bounds|!bounds.contains_point(&graphene::Point::new(x as f32,y as f32))){gesture.set_state(gtk::EventSequenceState::Claimed);v.close();}
        });
        v.root.add_controller(background);
        let key = gtk::EventControllerKey::new();
        key.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&v);
        key.connect_key_pressed(move |_, k, _, _| {
            if let Some(v) = weak.upgrade() {
                if k == gdk::Key::Escape {
                    v.close();
                    return glib::Propagation::Stop;
                }
                if v.reply
                    .state_flags()
                    .contains(gtk::StateFlags::FOCUS_WITHIN)
                {
                    return glib::Propagation::Proceed;
                }
                match k {
                    gdk::Key::Left => v.move_by(-1),
                    gdk::Key::Right => v.move_by(1),
                    gdk::Key::space => v.pause.set_active(!v.pause.is_active()),
                    _ => return glib::Propagation::Proceed,
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        v.root.add_controller(key);
        v.load();
        v
    }
    fn load(self: &Rc<Self>) {
        if let Some(cancel)=self.load_cancel.borrow_mut().take(){cancel.cancel();}
        self.load_revision.set(self.load_revision.get().wrapping_add(1));self.player.borrow_mut().take();
        let Some(ui) = self.ui.upgrade() else { return };
        let story = {
            let mut s = ui.state.borrow_mut();
            let Some(story) = s.stories.get_mut(self.index.get()) else {
                return;
            };
            story.clone()
        };
        self.current.replace(Some(story.clone()));
        self.elapsed.set(0.);
        self.owner.set_text(&story.owner);
        self.avatar.set_text(Some(&story.owner));
        self.caption.set_text(&story.caption);
        self.like.set_active(story.liked);
        self.reply.set_text("");
        self.reply.set_visible(!story.own);
        self.edit.set_visible(story.own&&!story.id.is_empty()&&chrono::Utc::now().timestamp_millis().saturating_sub(story.published)<crate::stories::LIFETIME);
        self.delete.set_visible(story.own&&!story.id.is_empty());
        self.like.set_visible(ui.state.borrow().account.is_empty());
        if story.url.is_empty(){
            let path=std::path::PathBuf::from(&story.asset);self.picture.set_filename(Some(if path.is_absolute(){path}else{asset(&story.asset)}));self.loading.set(false);
        }else{
            self.picture.set_paintable(None::<&gdk::Paintable>);self.loading.set(true);self.status.set_text("Downloading story…");self.spinner.set_spinning(true);self.spinner.set_visible(true);self.retry.set_visible(false);
            self.load_story_media(&ui,&story);
        }
        clear(&self.segments);
        self.bars.borrow_mut().clear();
        for (i, other) in ui.state.borrow().stories.iter().enumerate() {
            if if story.jid.is_empty(){other.owner==story.owner}else{other.jid==story.jid} {
                let p = gtk::ProgressBar::new();
                p.set_hexpand(true);
                self.segments.append(&p);
                self.bars.borrow_mut().push((i, p));
            }
        }
        self.progress();
        ui.refresh_stories();
    }
    fn progress(&self) {
        for (i, b) in self.bars.borrow().iter() {
            b.set_fraction(if *i < self.index.get() {
                1.
            } else if *i == self.index.get() {
                (self.elapsed.get() / self.duration()).min(1.)
            } else {
                0.
            })
        }
    }
    pub fn open(self: &Rc<Self>) {
        self.root.set_opacity(0.);
        self.card.imp().progress.set(0.);self.card.queue_draw();
        self.root.grab_focus();
        let weak = Rc::downgrade(self);
        let a = adw::TimedAnimation::new(
            &self.root,
            0.,
            1.,
            200,
            adw::CallbackAnimationTarget::new(move |p| {
                if let Some(v) = weak.upgrade() {
                    v.root.set_opacity(p);
                    v.card.imp().progress.set(p);v.card.queue_draw();
                }
            }),
        );
        a.play();
        self.animation.replace(Some(a));
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(50), move || {
            let Some(v) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if v.closing.get() {
                return glib::ControlFlow::Break;
            }
            let delta = v
                .last
                .replace(Instant::now())
                .elapsed()
                .as_secs_f64()
                .min(0.1);
            let active = v.ui.upgrade().is_some_and(|u| u.window.is_active());
            if active
                && !v.loading.get()
                && !v.held.get()
                && !v.pause.is_active()
                && !v
                    .reply
                    .state_flags()
                    .contains(gtk::StateFlags::FOCUS_WITHIN)
            {
                v.elapsed.set(v.elapsed.get() + delta);
                v.progress();
                if v.elapsed.get() >= v.duration() {
                    v.move_by(1)
                }
            }
            glib::ControlFlow::Continue
        });
        self.timer.replace(Some(id));
    }
    pub fn move_by(self: &Rc<Self>, delta: i32) {
        let Some(ui) = self.ui.upgrade() else { return };
        let index = (self.index.get() as i32 + delta).max(0) as usize;
        if index >= ui.state.borrow().stories.len() {
            self.close();
            return;
        }
        self.index.set(index);
        self.load();
    }
    fn send_reply(self: &Rc<Self>) {
        let value = self.reply.text();
        if value.trim().is_empty() {
            return;
        }
        let Some(ui) = self.ui.upgrade() else { return };
        let Some(story) = self.current.borrow().clone() else { return; };
        if !story.jid.is_empty(){
            let id={ui.state.borrow_mut().chat_for(&story.jid).id.clone()};ui.select_chat(&id);
            ui.queue_text(&format!("Reply to story: {}\n{}",if story.caption.is_empty(){story.url.as_str()}else{story.caption.as_str()},value.trim()));self.close();return;
        }
        let id = {
            let mut s = ui.state.borrow_mut();
            if let Some(c) = s.chats.iter().find(|c| c.name == story.owner) {
                c.id.clone()
            } else {
                let id = new_id();
                s.chats.push(Chat {
                    id: id.clone(),
                    name: story.owner,
                    subtitle: "Last seen recently".into(),
                    color: "blue".into(),
                    notifications: "all".into(),
                    ..Default::default()
                });
                id
            }
        };
        ui.select_chat(&id);
        ui.send_content(value.as_str(), "text");
        self.close();
    }
    pub fn close(self: &Rc<Self>) {
        if self.closing.replace(true) {
            return;
        }
        if let Some(cancel)=self.load_cancel.borrow_mut().take(){cancel.cancel();}
        self.player.borrow_mut().take();
        if let Some(id) = self.timer.borrow_mut().take() {
            id.remove()
        }
        if let Some(a) = self.animation.borrow().as_ref() {
            a.pause()
        }
        let weak = Rc::downgrade(self);
        let a = adw::TimedAnimation::new(
            &self.root,
            self.root.opacity(),
            0.,
            180,
            adw::CallbackAnimationTarget::new(move |p| {
                if let Some(v) = weak.upgrade() {
                    v.root.set_opacity(p);
                    v.card.imp().progress.set(p);v.card.queue_draw();
                }
            }),
        );
        let v = self.clone();
        a.connect_done(move |_| {
            if let Some(ui) = v.ui.upgrade() {
                ui.overlay.remove_overlay(&v.root);
                if ui
                    .active_story
                    .borrow()
                    .as_ref()
                    .is_some_and(|active| Rc::ptr_eq(active, &v))
                {
                    ui.active_story.borrow_mut().take();
                    ui.mark_visible_chat_read();
                }
            }
            v.animation.borrow_mut().take();
        });
        self.animation.replace(Some(a.clone()));
        a.play();
    }
}

#[cfg(test)]mod story_native_tests{
    use super::*;
    fn wait(mut ready:impl FnMut()->bool){let ctx=glib::MainContext::default();let end=Instant::now()+Duration::from_secs(7);while Instant::now()<end{for _ in 0..50{if !ctx.pending(){break;}ctx.iteration(false);}if ready(){return;}std::thread::sleep(Duration::from_millis(2));}assert!(ready(),"story media did not settle");}
    #[test]#[ignore="requires private GTK display and image loader sandbox"]
    fn live_story_snapshot_decodes_off_thread_and_marks_seen(){
        let app=adw::Application::builder().application_id("com.negzero.MonogramStoryMediaFixture").flags(gio::ApplicationFlags::NON_UNIQUE).build();app.register(None::<&gio::Cancellable>).unwrap();let ui=Ui::new(&app,true);let owner="alice@example.invalid";
        ui.store.save_account(&Account{jid:owner.into(),host:String::new(),port:5222,direct_tls:false}).unwrap();let peer="bob@example.invalid";let mut state=State::live(owner,vec![Chat{id:"friend".into(),jid:peer.into(),name:"Friend".into(),..Default::default()}]);state.current_mut().messages.push(Message{id:"initial".into(),sender:peer.into(),text:"Initial chat row".into(),timestamp:"2026-11-15T10:00:00Z".into(),..Default::default()});ui.store.save(&state).unwrap();ui.activate_state(state);ui.window.present();wait(||ui.window.is_mapped());
        let windows=crate::native_input::command().args(["search","--onlyvisible","--pid",&std::process::id().to_string(),"--name","^Monogram$"]).output().unwrap();let window=String::from_utf8(windows.stdout).unwrap().lines().next().unwrap().to_owned();assert!(crate::native_input::command().args(["windowfocus","--sync",&window]).status().unwrap().success());wait(||ui.reading_current_chat());
        let image=gdk::MemoryTexture::new(64,64,gdk::MemoryFormat::R8g8b8a8,&glib::Bytes::from_owned(vec![255;64*64*4]),64*4);let path=std::env::temp_dir().join(format!("monogram-story-fixture-{}.png",new_id()));std::fs::write(&path,image.save_to_png_bytes()).unwrap();
        let entry=crate::stories::Entry{id:"media-fixture".into(),owner:owner.into(),url:"https://example.invalid/story.png".into(),mime:"image/png".into(),caption:"Media fixture".into(),published:chrono::Utc::now().timestamp_millis()};ui.store.stories_replace(owner,owner,&[entry.clone()],entry.published).unwrap();
        gtk::Settings::default().unwrap().set_property("gtk-enable-animations",true);
        let started=Instant::now();ui.open_story_item(Story{owner:"You".into(),id:entry.id.clone(),jid:owner.into(),url:entry.url,mime:entry.mime,published:entry.published,caption:entry.caption,asset:path.to_string_lossy().into_owned(),own:true,..Default::default()});assert!(started.elapsed()<Duration::from_millis(400));let viewer=ui.active_story.borrow().as_ref().unwrap().clone();assert!(viewer.loading.get());
        let frames=Rc::new(RefCell::new(Vec::new()));let samples=frames.clone();let card=viewer.card.downgrade();let clock=ui.window.frame_clock().unwrap();
        let animation_signal=clock.connect_after_paint(move |_|{if let Some(card)=card.upgrade(){samples.borrow_mut().push(card.imp().progress.get());}});
        wait(||viewer.card.imp().progress.get()>=0.999);
        assert!(frames.borrow().iter().any(|p|*p>0.&&*p<1.),"entry needs rendered intermediate transform frames");
        wait(||!viewer.loading.get()&&viewer.picture.paintable().is_some());wait(||ui.store.stories_seen(owner,owner,&entry.id).unwrap());assert!(viewer.edit.is_visible()&&viewer.delete.is_visible());assert!(!ui.reading_current_chat(),"story overlay suspends underlying-chat reads");
        ui.receive_message(owner,peer.into(),Message{id:"behind-story".into(),wire_id:"behind-story".into(),sender:peer.into(),text:"Arrived behind story".into(),timestamp:"2026-11-15T11:00:00Z".into(),..Default::default()},false,None);assert_eq!(ui.state.borrow().current().unread,1);
        let bounds=viewer.root.compute_bounds(&ui.window).unwrap();
        assert!(crate::native_input::command().args(["mousemove","--sync","--window",&window,&(bounds.x()+2.).round().to_string(),&(bounds.y()+bounds.height()-4.).round().to_string(),"click","1"]).status().unwrap().success());
        wait(||ui.active_story.borrow().is_none());
        assert!(frames.borrow().windows(2).any(|p|p[1]>0.&&p[1]<p[0]),"exit needs rendered intermediate transform frames");clock.disconnect(animation_signal);
        wait(||ui.state.borrow().current().unread==0&&ui.store.unread_count(owner,peer)==0);
        let video_path=std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reaction-video.mp4");let video_entry=crate::stories::Entry{id:"video-fixture".into(),owner:owner.into(),url:"https://example.invalid/story.mp4".into(),mime:"video/mp4".into(),caption:"Video fixture".into(),published:chrono::Utc::now().timestamp_millis()};ui.store.stories_replace(owner,owner,&[video_entry.clone()],video_entry.published).unwrap();
        ui.open_story_item(Story{owner:"You".into(),id:video_entry.id.clone(),jid:owner.into(),url:video_entry.url,mime:video_entry.mime,published:video_entry.published,caption:video_entry.caption,asset:video_path.to_string_lossy().into_owned(),own:true,..Default::default()});let video=ui.active_story.borrow().as_ref().unwrap().clone();video.pause.set_active(true);wait(||!video.loading.get()&&video.player.borrow().is_some());assert!(video.picture.paintable().is_some());ui.composer.buffer().set_text("Keep this draft");
        let again=video.current.borrow().clone().unwrap();video.root.grab_focus();
        assert!(crate::native_input::command().args(["key","Escape"]).status().unwrap().success());wait(||ui.active_story.borrow().is_none());assert_eq!(ui.composer_text(),"Keep this draft");
        gtk::Settings::default().unwrap().set_property("gtk-enable-animations",false);
        ui.open_story_item(again);let video=ui.active_story.borrow().as_ref().unwrap().clone();assert_eq!(video.card.imp().progress.get(),1.);video.pause.set_active(true);wait(||!video.loading.get());video.reply.grab_focus();video.reply.set_text("Unsent reply");
        assert!(crate::native_input::command().args(["key","Escape"]).status().unwrap().success());wait(||ui.active_story.borrow().is_none());assert_eq!(ui.composer_text(),"Keep this draft");assert!(video.player.borrow().is_none());ui.window.close();std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod edit_button_tests {
    use super::edit_button_shown;
    use crate::file_share::Attachment;

    fn media(name: &str, mime: &str, sticker: bool) -> Attachment {
        Attachment {
            wire_url: String::new(),
            name: name.into(),
            mime: mime.into(),
            size: None,
            width: None,
            height: None,
            hashes: Default::default(),
            manual: false,
            sticker,
            voice: false,
        }
    }

    #[test]
    fn the_edit_button_shows_on_pictures_whatever_they_are_called() {
        for (name, mime) in [("photo.jpg", "image/jpeg"), ("1f3c9a7e", "image/png"), ("pic", ""), ("a.gif", "image/gif"), ("a.avif", "image/avif")] {
            assert!(edit_button_shown(true, Some(&media(name, mime, false))), "{name} {mime}");
        }
    }

    #[test]
    fn it_stays_while_nothing_is_known_yet_instead_of_vanishing() {
        assert!(edit_button_shown(true, None), "the neighbours are still loading");
    }

    #[test]
    fn it_is_not_offered_on_videos_stickers_or_when_signed_out() {
        assert!(!edit_button_shown(true, Some(&media("clip.mp4", "video/mp4", false))));
        assert!(!edit_button_shown(true, Some(&media("s.webp", "image/webp", true))));
        assert!(!edit_button_shown(false, Some(&media("photo.jpg", "image/jpeg", false))));
        assert!(!edit_button_shown(false, None));
    }
}

#[cfg(test)]
mod panel_shortcut_tests {
    use super::*;
    #[gtk::test]
    #[ignore = "requires private KWin Wayland and keyring"]
    fn media_keys_switch_and_toggle_from_the_composer() {
        let app = adw::Application::builder().application_id("com.negzero.MediaKeysFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        assert!(!ui.media_initialized.get(), "the offscreen pane stays lazy at startup");
        for jid in ["first@fixture.invalid", "second@fixture.invalid"] {
            ui.store.save_account(&Account { jid: jid.into(), host: "fixture.invalid".into(), port: 5222, direct_tls: false }).unwrap();
        }
        let mut first_account = State::live("first@fixture.invalid", vec![]);
        first_account.chat_for("friend@fixture.invalid");
        ui.activate_state(first_account);
        assert!(!ui.media_initialized.get(), "account activation does not build the pane");
        assert_eq!(ui.media_stack.pages().n_items(), 0, "account activation does not pre-populate the unbuilt stack");
        ui.window.set_title(Some("Monogram media keys fixture"));
        ui.window.present();ui.composer.grab_focus();
        let pump = || { let until=Instant::now()+Duration::from_millis(220);while Instant::now()<until {for _ in 0..100 {if !glib::MainContext::default().pending(){break;}glib::MainContext::default().iteration(false);}std::thread::sleep(Duration::from_millis(2));}};
        pump();
        let last = Rc::new(Cell::new(Instant::now()));
        let maximum_gap = Rc::new(Cell::new(Duration::ZERO));
        let (tick_last, tick_gap) = (last.clone(), maximum_gap.clone());
        let heartbeat = glib::timeout_add_local(Duration::from_millis(8), move || {
            tick_gap.set(tick_gap.get().max(tick_last.replace(Instant::now()).elapsed()));
            glib::ControlFlow::Continue
        });
        let first_open = Instant::now();
        ui.toggle_media_tab("gifs");
        assert!(first_open.elapsed() < Duration::from_millis(400), "first media-pane feedback took {:?}", first_open.elapsed());
        pump();
        heartbeat.remove();
        assert!(maximum_gap.get() < Duration::from_millis(400), "cold GIF first paint blocked GTK for {:?}", maximum_gap.get());
        assert!(ui.media_initialized.get());
        assert_eq!(ui.media_stack.visible_child_name().as_deref(), Some("gifs"), "a cold Ctrl+G target is not redirected to emoji");
        assert!(ui.utility.shows_sidebar());
        let content = ui.media_pane.content().expect("constructed media pane");
        ui.make_media();
        assert_eq!(ui.media_pane.content().as_ref(), Some(&content), "reopening retains the constructed widgets");
        ui.media_stack.set_visible_child_name("stickers");
        let second_account = State::live("second@fixture.invalid", vec![]);
        ui.activate_state(second_account);
        let pages = ui.media_stack.pages();
        let names = (0..pages.n_items()).filter_map(|index| pages.item(index))
            .filter_map(|page| page.downcast::<gtk::StackPage>().ok())
            .filter_map(|page| page.name()).collect::<Vec<_>>();
        for name in ["emoji", "stickers", "gifs"] {
            assert_eq!(names.iter().filter(|candidate| candidate.as_str() == name).count(), 1, "{name} page stays unique after account activation");
        }
        assert_eq!(ui.media_stack.visible_child_name().as_deref(), Some("stickers"), "account activation retains the selected media tab");
        ui.toggle_media_tab("emoji");
        assert!(ui.utility.shows_sidebar());
        ui.toggle_media_tab("emoji");
        assert!(!ui.utility.shows_sidebar());
        pump();
        let result=crate::native_input::command().args(["search","--name","^Monogram media keys fixture$"]).output().unwrap();
        let id=String::from_utf8(result.stdout).unwrap().lines().last().unwrap().to_owned();
        assert!(crate::native_input::command().args(["windowfocus","--sync",&id]).status().unwrap().success());
        for (key, tab, shown) in [("ctrl+e","emoji",true),("ctrl+s","stickers",true),("ctrl+g","gifs",true),("ctrl+g","gifs",false),("ctrl+e","emoji",true)] {
            ui.composer.grab_focus();
            assert!(crate::native_input::command().args(["key","--clearmodifiers",key]).status().unwrap().success());pump();
            assert_eq!(ui.media_tabs.active_name().as_deref(),Some(tab),"{key}");
            assert_eq!(ui.media_stack.visible_child_name().as_deref(),Some(tab),"{key}");
            assert_eq!(ui.utility.shows_sidebar(),shown,"{key}");
        }
        ui.window.close();
    }

    #[gtk::test]
    #[ignore = "requires a private GTK display and keyring"]
    fn deferred_media_build_preserves_an_open_utility_pane() {
        let app = adw::Application::builder().application_id("com.negzero.MediaPaneFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        let alternate = adw::ToolbarView::new();
        ui.media_mode.replace("participants".into());
        ui.utility.set_sidebar(Some(&alternate));
        ui.utility.set_show_sidebar(true);
        ui.make_media();
        assert_eq!(ui.utility.sidebar().as_ref(), Some(alternate.upcast_ref()), "background media hydration must not replace the visible pane");
        assert!(ui.utility.shows_sidebar());
        ui.toggle_media_tab("emoji");
        assert_eq!(ui.utility.sidebar().as_ref(), Some(ui.media_pane.upcast_ref()));
        assert_eq!(ui.media_stack.visible_child_name().as_deref(), Some("emoji"));
        assert!(ui.utility.shows_sidebar());
        ui.window.close();
    }
}
