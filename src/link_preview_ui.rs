// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    link_preview_sources::{Action, Rules},
    link_previews::{Kind, Preview, Thumbnail},
    model::Message,
    ui::Ui,
    widgets::*,
};
use adw::prelude::*;
use gtk::{gio, glib};
use std::{cell::{Cell, RefCell}, rc::Rc};

const ARTICLE_THUMBNAIL: i32 = 88;
const LARGE_THUMBNAIL_WIDTH: i32 = 320;
const LARGE_THUMBNAIL_HEIGHT: i32 = 220;

/// Height of a large card's picture. A YouTube card always uses a 16:9 frame, whatever the
/// thumbnail's own shape, so every such card is the same height.
fn large_thumbnail_height(width: u32, height: u32, youtube: bool) -> i32 {
    let ratio = if youtube || width == 0 || height == 0 {
        16. / 9.
    } else {
        f64::from(width) / f64::from(height)
    };
    (f64::from(LARGE_THUMBNAIL_WIDTH) / ratio).round().clamp(120., f64::from(LARGE_THUMBNAIL_HEIGHT)) as i32
}

fn is_gif_preview_thumbnail(preview: &Preview) -> bool {
    preview.thumbnail.as_ref().is_some_and(|t| is_gif(&t.path))
}
/// A card that is shown as the bare GIF.
pub(crate) fn is_gif_preview(preview: &Preview) -> bool {
    is_gif_preview_thumbnail(preview)
}

/// A link that itself answered with a still picture (`Content-Type: image/*`), whatever its
/// address looks like; a page that merely has a picture keeps its card.
fn is_picture_link(preview: &Preview) -> bool {
    preview.direct_image
        && preview.kind == Kind::Photo
        && preview.thumbnail.as_ref().is_some_and(|t| !is_gif(&t.path))
}

/// A card shown as the bare picture, like a sent one: no frame, site name or title.
pub(crate) fn is_bare_preview(preview: &Preview) -> bool {
    is_gif_preview(preview) || is_picture_link(preview)
}

fn is_gif(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|extension| extension == "gif")
}

/// Show the first frame, then loop the GIF while the picture is on screen.
fn animate_gif(image: &AspectImage, path: &std::path::Path) {
    let (weak, path) = (image.downgrade(), path.to_owned());
    glib::spawn_future_local(async move {
        let source = path.clone();
        let prepared = gio::spawn_blocking(move || {
            let file = crate::gifs::file_attachment(&source).ok()?;
            let cancel = gio::Cancellable::new();
            let stopped = std::sync::atomic::AtomicBool::new(false);
            let image = crate::image_loader::preview(&file, &source, 640, &cancel, &stopped, true).ok()?;
            Some((file, image.texture))
        })
        .await;
        let Ok(Some((file, texture))) = prepared else { return };
        let Some(image) = weak.upgrade() else { return };
        image.set_paintable(Some(texture.upcast()));
        crate::image_loader::play(
            &image,
            path,
            file,
            640,
            |image| image.is_mapped(),
            |image, frame| image.set_paintable(Some(frame.upcast())),
        );
    });
}

/// A GIF card is drawn like a GIF attachment: at its own size up to 420x360, keeping its shape.
fn gif_picture(thumbnail: &Thumbnail, favorite: Option<(&str, &str)>) -> gtk::Widget {
    let image = AspectImage::thumbnail(if thumbnail.width == 0 { 420 } else { thumbnail.width as i32 }, false);
    if thumbnail.width > 0 && thumbnail.height > 0 {
        image.set_ratio(f64::from(thumbnail.width) / f64::from(thumbnail.height));
    }
    image.set_halign(gtk::Align::Start);
    image.set_valign(gtk::Align::Start);
    image.set_tooltip_text(Some("Link preview GIF"));
    animate_gif(&image, &thumbnail.path);
    let overlay = gtk::Overlay::builder().child(&image).halign(gtk::Align::Start).build();
    if let Some((owner, title)) = favorite {
        let star = crate::gif_star::Star::attach(&overlay);
        crate::image_ui::bind_gif_star(&star, owner, &thumbnail.path, title);
    }
    overlay.upcast()
}

/// A linked still is drawn like a picture attachment: at its own size up to 420x360, keeping its shape.
fn still_picture(thumbnail: &Thumbnail) -> gtk::Widget {
    let image = AspectImage::thumbnail(if thumbnail.width == 0 { 420 } else { thumbnail.width as i32 }, false);
    if thumbnail.width > 0 && thumbnail.height > 0 {
        image.set_ratio(f64::from(thumbnail.width) / f64::from(thumbnail.height));
    }
    image.set_halign(gtk::Align::Start);
    image.set_valign(gtk::Align::Start);
    image.set_tooltip_text(Some("Link preview picture"));
    // Same backend-produced local file as the card's other stills.
    if let Ok(texture) = gtk::gdk::Texture::from_filename(&thumbnail.path) {
        image.set_paintable(Some(texture.upcast()));
    }
    image.upcast()
}

/// `favorite` is the account and card title: a GIF card then gets the hover star that saves it.
fn preview_picture(
    thumbnail: &Thumbnail,
    large: bool,
    video: bool,
    favorite: Option<(&str, &str)>,
    bare_still: bool,
    youtube: bool,
) -> gtk::Widget {
    // This is a backend-produced, sandbox-decoded local file. Remote thumbnail
    // URLs must never reach GTK's native image loader.
    // GIFs never go through GTK's own loader: the sandboxed player verifies and draws them.
    if large && is_gif(&thumbnail.path) {
        return gif_picture(thumbnail, favorite);
    }
    if large && bare_still {
        return still_picture(thumbnail);
    }
    // Cards with a GIF are always large (see `link_preview_card_with`), so this is a still.
    let picture = gtk::Picture::for_filename(&thumbnail.path);
    picture.add_css_class("photo-tile");
    picture.set_content_fit(gtk::ContentFit::Cover);
    picture.set_can_shrink(true);
    picture.set_alternative_text(Some("Link preview thumbnail"));
    if large {
        let height = large_thumbnail_height(thumbnail.width, thumbnail.height, youtube);
        // Only the height is fixed. A fixed width would be a hard minimum: in a narrower chat
        // GTK would warn on every layout pass. The caller's clamp supplies the 320 px width.
        picture.set_size_request(-1, height);
    } else {
        picture.set_size_request(ARTICLE_THUMBNAIL, ARTICLE_THUMBNAIL);
        // A picture's natural width is its pixel width, and GTK boxes hand out spare room by
        // natural size, so a wide thumbnail would starve the text beside it. Cap it, and keep
        // it from stretching to the height of a long text column.
        let clamp = adw::Clamp::builder()
            .orientation(gtk::Orientation::Horizontal)
            .maximum_size(ARTICLE_THUMBNAIL)
            .tightening_threshold(ARTICLE_THUMBNAIL)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .child(&picture)
            .build();
        if !video {
            return clamp.upcast();
        }
    }
    if !video {
        return picture.upcast();
    }
    let overlay = gtk::Overlay::builder().child(&picture).build();
    let play = gtk::Image::from_icon_name("media-playback-start-symbolic");
    play.set_pixel_size(if large { 34 } else { 24 });
    play.set_halign(gtk::Align::Center);
    play.set_valign(gtk::Align::Center);
    play.set_can_target(false);
    overlay.add_overlay(&play);
    overlay.upcast()
}

/// Makes a picture open `view` when clicked, without the card also opening its link.
fn view_on_click(picture: &gtk::Widget, thumbnail: Thumbnail, view: Rc<dyn Fn(&Thumbnail, gtk::Widget)>) {
    let click = gtk::GestureClick::builder()
        .button(1)
        .propagation_phase(gtk::PropagationPhase::Capture)
        .build();
    // The card is a link button: claiming the press keeps it from activating on release.
    click.connect_pressed(|gesture, _, _, _| {
        gesture.set_state(gtk::EventSequenceState::Claimed);
    });
    let weak = picture.downgrade();
    click.connect_released(move |_, _, _, _| {
        if let Some(picture) = weak.upgrade() {
            view(&thumbnail, picture);
        }
    });
    picture.add_controller(click);
    picture.set_cursor_from_name(Some("zoom-in"));
    picture.set_tooltip_text(Some("View picture"));
}

fn metadata(preview: &Preview) -> gtk::Box {
    let words = bx(true, 2);
    words.set_hexpand(true);
    words.set_valign(gtk::Align::Start);
    let site = if preview.site_name.trim().is_empty() {
        preview.display_url.trim()
    } else {
        preview.site_name.trim()
    };
    if !site.is_empty() {
        let site = text(site, "reply-author");
        site.set_ellipsize(gtk::pango::EllipsizeMode::End);
        site.set_max_width_chars(38);
        site.set_single_line_mode(true);
        words.append(&site);
    }
    if !preview.title.trim().is_empty() {
        let title = wrap(preview.title.trim(), "heading");
        title.set_lines(3);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.set_max_width_chars(42);
        words.append(&title);
    }
    if !preview.description.trim().is_empty() {
        let description = wrap(preview.description.trim(), "reply-preview");
        description.set_lines(4);
        description.set_ellipsize(gtk::pango::EllipsizeMode::End);
        description.set_max_width_chars(42);
        words.append(&description);
    }
    words
}

/// Native preview surface. The validated destination is opened only by the
/// user's click; no player, iframe, or remote image is loaded here.
#[cfg(test)]
pub(crate) fn link_preview_card(preview: &Preview) -> gtk::LinkButton {
    link_preview_card_with(preview, None, None)
}

/// A large picture is clicked to look at it: `view` gets its file and the picture itself, and the
/// rest of the card still opens the link. Without `view` the whole card opens the link.
pub(crate) fn link_preview_card_with(
    preview: &Preview,
    view: Option<Rc<dyn Fn(&Thumbnail, gtk::Widget)>>,
    owner: Option<&str>,
) -> gtk::LinkButton {
    let content = bx(true, 6);
    let large = !matches!(&preview.kind, Kind::Article) || is_gif_preview_thumbnail(preview);
    let video = matches!(&preview.kind, Kind::Video);
    let youtube = preview.media.as_ref().is_some_and(|m| m.url.starts_with("https://www.youtube.com/embed/"));
    let words = metadata(preview);
    // A GIF is shown as the GIF alone, like a sent one: no frame, site name, title or blurb.
    let bare_still = is_picture_link(preview);
    let bare = large && (bare_still || preview.thumbnail.as_ref().is_some_and(|thumbnail| is_gif(&thumbnail.path)));
    if large {
        if !bare {
            content.append(&words);
        }
        if let Some(thumbnail) = preview.thumbnail.as_ref() {
            let picture = preview_picture(thumbnail, true, video, owner.map(|owner| (owner, preview.title.as_str())), bare_still, youtube);
            // The picture viewer shows stills; a GIF card opens its link instead.
            if let Some(view) = view.filter(|_| !is_gif(&thumbnail.path)) {
                view_on_click(&picture, thumbnail.clone(), view);
            }
            // Natural width 320, but free to shrink with the chat instead of refusing to.
            content.append(&if bare {
                picture.clone()
            } else {
                adw::Clamp::builder()
                    .orientation(gtk::Orientation::Horizontal)
                    .maximum_size(LARGE_THUMBNAIL_WIDTH)
                    .tightening_threshold(LARGE_THUMBNAIL_WIDTH)
                    .halign(gtk::Align::Start)
                    .child(&picture)
                    .build()
                    .upcast()
            });
        }
    } else {
        let row = bx(false, 9);
        row.append(&words);
        if let Some(thumbnail) = preview.thumbnail.as_ref() {
            row.append(&preview_picture(thumbnail, false, false, None, false, false));
        }
        content.append(&row);
    }
    let button = gtk::LinkButton::builder()
        .uri(&preview.url)
        .child(&content)
        .build();
    button.add_css_class("flat");
    if bare {
        button.add_css_class("gif-embed");
    } else {
        button.add_css_class("message-reply");
        button.add_css_class("link-preview");
    }
    button.set_halign(gtk::Align::Start);
    button.set_hexpand(false);
    button.set_tooltip_text(Some(&preview.display_url));
    let accessible = [preview.site_name.trim(), preview.title.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    let accessible = if accessible.is_empty() {
        format!("Open link to {}", preview.display_url)
    } else {
        format!("{accessible}. Open link")
    };
    button.update_property(&[gtk::accessible::Property::Label(&accessible)]);
    button
}

fn set_switch(row: &adw::SwitchRow, changing: &Cell<bool>, active: bool) {
    changing.set(true);
    row.set_active(active);
    changing.set(false);
}

#[derive(Clone)]
struct PermissionControls {
    automatic: glib::WeakRef<adw::SwitchRow>,
    encrypted: glib::WeakRef<adw::SwitchRow>,
    spinner: glib::WeakRef<gtk::Spinner>,
    automatic_changing: Rc<Cell<bool>>,
    encrypted_changing: Rc<Cell<bool>>,
    pending: Rc<Cell<bool>>,
}
impl PermissionControls {
    fn set_interactive(&self, interactive: bool) {
        if let Some(row) = self.automatic.upgrade() {
            row.set_sensitive(interactive);
        }
        if let Some(row) = self.encrypted.upgrade() {
            row.set_sensitive(interactive);
        }
    }
    fn set_pending(&self, pending: bool) {
        self.pending.set(pending);
        self.set_interactive(!pending);
        if let Some(spinner) = self.spinner.upgrade() {
            spinner.set_visible(pending);
            spinner.set_spinning(pending);
        }
    }
    fn sync(&self, ui: &Ui) {
        let (enabled, encrypted) = ui.link_preview_permissions();
        if let Some(row) = self.automatic.upgrade() {
            set_switch(&row, &self.automatic_changing, enabled);
        }
        if let Some(row) = self.encrypted.upgrade() {
            set_switch(&row, &self.encrypted_changing, encrypted);
        }
    }
}

fn same_owner(ui: &Ui, owner: &str, _generation: u64) -> bool {
    ui.state.borrow().account == owner
}

fn begin_permission_update(
    ui: Rc<Ui>,
    controls: PermissionControls,
    owner: String,
    generation: u64,
    enabled: bool,
    encrypted: bool,
) {
    if controls.pending.replace(true) {
        return;
    }
    controls.set_pending(true);
    // Construct the owned future first, then release the strong UI reference.
    // The SQLite transaction and queue transition stay outside the UI thread.
    let update = ui.set_link_preview_permissions(enabled, encrypted);
    let weak = Rc::downgrade(&ui);
    drop(ui);
    glib::MainContext::default().spawn_local(async move {
        let result = update.await;
        if let Some(ui) = weak
            .upgrade()
            .filter(|ui| same_owner(ui, &owner, generation))
        {
            // The getter is authoritative after both success and failure. This
            // also rolls the optimistic switch state back on a durable error.
            controls.sync(&ui);
            if let Err(error) = result {
                ui.notice(&error);
            }
        }
        controls.set_pending(false);
    });
}

fn consent(
    ui: &Rc<Ui>,
    row: &adw::SwitchRow,
    controls: PermissionControls,
    owner: String,
    generation: u64,
    enabled: bool,
    encrypted: bool,
    encrypted_only: bool,
) {
    // The switch never displays an enabled state before durable consent lands.
    let changing = if encrypted_only {
        &controls.encrypted_changing
    } else {
        &controls.automatic_changing
    };
    set_switch(row, changing, false);
    // Serialize consent with the sibling permission. Otherwise confirming an
    // older dialog could overwrite a setting changed while it was open.
    controls.set_interactive(false);
    let dialog = adw::AlertDialog::builder()
        .heading(if encrypted_only {
            "Allow Link Embeds in Encrypted Chats?"
        } else {
            "Enable Automatic Link Embeds?"
        })
        .body("When this device looks up a link, the linked destination and thumbnail host can see your IP address and the full requested URL, including its query. A preview of a link you send is attached to the message, so the title, description and a small thumbnail are visible to the people you send it to.")
        .build();
    dialog.add_responses(&[("cancel", "Cancel"), ("enable", "Enable")]);
    dialog.set_default_response(Some("cancel"));
    dialog.set_response_appearance("enable", adw::ResponseAppearance::Suggested);
    let weak = Rc::downgrade(ui);
    let cancelled = controls.clone();
    dialog.connect_response(Some("cancel"), move |_, _| {
        cancelled.set_interactive(true);
    });
    dialog.connect_response(Some("enable"), move |_, _| {
        let Some(ui) = weak.upgrade() else {
            controls.set_interactive(true);
            return;
        };
        if !same_owner(&ui, &owner, generation) {
            controls.set_interactive(true);
            return;
        }
        begin_permission_update(
            ui,
            controls.clone(),
            owner.clone(),
            generation,
            enabled,
            encrypted,
        );
    });
    dialog.present(Some(&ui.window));
}

fn consent_prompt_allowed(candidate: bool, action: Action, permissions: (bool, bool), encrypted: bool) -> bool {
    candidate && action == Action::Ask && permissions.0 && (!encrypted || permissions.1)
}

fn consent_prompt_widgets(host: &str) -> (gtk::Box, gtk::Button, gtk::Button) {
    let prompt = bx(true, 6);
    let host = crate::text_safety::visible(host, 253);
    let question = gtk::Label::new(Some(&format!("Load a preview from {host}?")));
    question.set_xalign(0.);
    question.set_wrap(true);
    question.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    question.set_max_width_chars(40);
    prompt.append(&question);
    let actions = bx(false, 6);
    let hide = gtk::Button::with_label("Keep Hidden");
    let load = gtk::Button::with_label("Load Preview");
    actions.append(&hide);
    actions.append(&load);
    prompt.append(&actions);
    (prompt, load, hide)
}

const SOURCE_ACTIONS: [Action; 3] = [Action::Allow, Action::Ask, Action::Block];

fn source_preferences_group() -> adw::PreferencesGroup {
    adw::PreferencesGroup::builder()
        .title("Sources")
        .description("Allow permits automatic previews when link previews are enabled. Ask requires your approval for each message. Block hides previews. Unlisted websites use Ask.\n\nFetching a preview contacts the website and any allowed image hosts directly. Those hosts can see your IP address and the URL requested from them.")
        .build()
}

fn source_combo_row(domain: &str, action: Action) -> adw::ComboRow {
    adw::ComboRow::builder()
        .title(domain)
        .use_markup(false)
        .model(&gtk::StringList::new(&["Allow", "Ask", "Block"]))
        .selected(SOURCE_ACTIONS.iter().position(|choice| *choice == action).unwrap_or(1) as u32)
        .build()
}

/// Rebuild only this dialog's source rows after an add, removal or defaults reset.
/// Each callback reloads the durable rules, so another open dialog cannot be overwritten.
fn refresh_source_rows(
    ui: &Rc<Ui>,
    owner: &str,
    group: &adw::PreferencesGroup,
    rows: &Rc<RefCell<Vec<adw::ComboRow>>>,
) {
    for row in rows.borrow_mut().drain(..) {
        group.remove(&row);
    }
    for (domain, action) in Rules::load(&ui.store, owner).entries() {
        let row = source_combo_row(&domain, action);
        let changing = Rc::new(Cell::new(false));
        let previous = Rc::new(Cell::new(row.selected()));
        let weak = Rc::downgrade(ui);
        let account = owner.to_owned();
        let source = domain.clone();
        row.connect_selected_notify(move |row| {
            if changing.get() {
                return;
            }
            let Some(ui) = weak.upgrade().filter(|ui| ui.state.borrow().account == account) else {
                return;
            };
            let mut rules = Rules::load(&ui.store, &account);
            let action = SOURCE_ACTIONS.get(row.selected() as usize).copied().unwrap_or(Action::Ask);
            let result = rules.set(&source, action).and_then(|()| ui.set_link_preview_sources(rules));
            if let Err(error) = result {
                changing.set(true);
                row.set_selected(previous.get());
                changing.set(false);
                ui.notice(&error);
            } else {
                previous.set(row.selected());
            }
        });
        let remove = gtk::Button::from_icon_name("list-remove-symbolic");
        remove.set_tooltip_text(Some("Remove Source"));
        remove.update_property(&[gtk::accessible::Property::Label("Remove Source")]);
        remove.set_valign(gtk::Align::Center);
        row.add_suffix(&remove);
        let weak = Rc::downgrade(ui);
        let account = owner.to_owned();
        let (weak_group, weak_rows) = (group.downgrade(), Rc::downgrade(rows));
        remove.connect_clicked(move |_| {
            let Some(ui) = weak.upgrade().filter(|ui| ui.state.borrow().account == account) else {
                return;
            };
            let mut rules = Rules::load(&ui.store, &account);
            rules.remove(&domain);
            match ui.set_link_preview_sources(rules) {
                Ok(()) => {
                    if let (Some(group), Some(rows)) = (weak_group.upgrade(), weak_rows.upgrade()) {
                        refresh_source_rows(&ui, &account, &group, &rows);
                    }
                }
                Err(error) => ui.notice(&error),
            }
        });
        group.add(&row);
        rows.borrow_mut().push(row);
    }
}

impl Ui {
    pub(crate) fn link_preview_consent_prompt(self: &Rc<Self>, message: &Message) -> Option<gtk::Box> {
        let url = crate::link_previews::candidate(message)?;
        if !consent_prompt_allowed(
            true,
            self.link_preview_source_action(message),
            self.link_preview_permissions(),
            message.encrypted,
        ) {
            return None;
        }
        let url = crate::link_previews::safe_url(&url).ok()?;
        let (prompt, load, hide) = consent_prompt_widgets(url.host_str()?);
        let (owner, peer) = {
            let state = self.state.borrow();
            (state.account.clone(), state.current().jid.clone())
        };
        for (button, allow) in [(load, true), (hide, false)] {
            let weak = Rc::downgrade(self);
            let (owner, peer, message) = (owner.clone(), peer.clone(), message.clone());
            button.connect_clicked(move |_| {
                let Some(ui) = weak.upgrade().filter(|ui| {
                    let state = ui.state.borrow();
                    state.account == owner && state.current().jid == peer
                }) else {
                    return;
                };
                if let Err(error) = ui.set_link_preview_message_consent(&message, allow) {
                    ui.notice(&error);
                }
            });
        }
        Some(prompt)
    }

    fn link_preview_sources_dialog(self: &Rc<Self>) {
        let owner = self.state.borrow().account.clone();
        if owner.is_empty() {
            return;
        }
        let page = adw::PreferencesPage::new();
        let sources = source_preferences_group();
        let rows = Rc::new(RefCell::new(Vec::new()));
        refresh_source_rows(self, &owner, &sources, &rows);
        page.add(&sources);

        let controls = adw::PreferencesGroup::builder()
            .description("Unknown sources ask before loading. Add a domain to choose its behavior.")
            .build();
        let domain = adw::EntryRow::builder().title("Domain").build();
        let add = gtk::Button::with_label("Add");
        add.set_valign(gtk::Align::Center);
        domain.add_suffix(&add);
        controls.add(&domain);
        let defaults = adw::ActionRow::builder().title("Built-in Defaults").build();
        let restore = gtk::Button::with_label("Restore Defaults");
        restore.set_valign(gtk::Align::Center);
        defaults.add_suffix(&restore);
        controls.add(&defaults);
        page.add(&controls);

        let weak = Rc::downgrade(self);
        let account = owner.clone();
        let (group, saved_rows, entry) = (sources.downgrade(), rows.clone(), domain.downgrade());
        add.connect_clicked(move |_| {
            let Some(ui) = weak.upgrade().filter(|ui| ui.state.borrow().account == account) else {
                return;
            };
            let Some(entry) = entry.upgrade() else { return };
            let mut rules = Rules::load(&ui.store, &account);
            let result = rules.set(entry.text().as_str(), Action::Ask)
                .and_then(|()| ui.set_link_preview_sources(rules));
            match result {
                Ok(()) => {
                    entry.set_text("");
                    if let Some(group) = group.upgrade() {
                        refresh_source_rows(&ui, &account, &group, &saved_rows);
                    }
                }
                Err(error) => ui.notice(&error),
            }
        });
        let weak = Rc::downgrade(self);
        let group = sources.downgrade();
        restore.connect_clicked(move |_| {
            let Some(ui) = weak.upgrade().filter(|ui| ui.state.borrow().account == owner) else {
                return;
            };
            match ui.set_link_preview_sources(Rules::default()) {
                Ok(()) => {
                    if let Some(group) = group.upgrade() {
                        refresh_source_rows(&ui, &owner, &group, &rows);
                    }
                }
                Err(error) => ui.notice(&error),
            }
        });
        // PreferencesPage provides its own scrolling; dialog supplies the native
        // HeaderBar and ToolbarView and routes notices into the active dialog.
        self.dialog("Preview Sources", &page, 560, 600);
    }

    /// Account-scoped controls. Registration is intentionally deferred until
    /// the root worker lands the cache-backed permission hooks.
    pub(crate) fn link_preview_preferences(self: &Rc<Self>) -> adw::PreferencesGroup {
        let (enabled, encrypted) = self.link_preview_permissions();
        let group = adw::PreferencesGroup::builder()
            .title("Link Previews")
            .description(
                "Off by default. When on, this device looks up permitted links itself and attaches previews to messages you send. Source rules also control previews that arrive with a message.",
            )
            .build();
        let automatic = adw::SwitchRow::builder()
            .title("Automatic Link Embeds")
            .subtitle("Look up the first HTTPS link in messages you send, and in messages from contacts and joined rooms that came without a preview")
            .active(enabled)
            .build();
        let encrypted_row = adw::SwitchRow::builder()
            .title("Allow in Encrypted Chats")
            .subtitle("Separate permission for links revealed after decryption")
            .active(encrypted)
            .build();
        let spinner = gtk::Spinner::new();
        spinner.set_visible(false);
        spinner.set_tooltip_text(Some("Saving link preview permissions"));
        automatic.add_suffix(&spinner);

        let generation = self.generation.get();
        let owner = self.state.borrow().account.clone();
        let source_owner = owner.clone();
        let sources = crate::components::NavRow::new(
            "network-server-symbolic",
            "Sources",
            Some("Choose which sites may load previews; unknown sources ask first"),
        );
        let weak = Rc::downgrade(self);
        sources.connect_activated(move |_| {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.state.borrow().account == source_owner) {
                ui.link_preview_sources_dialog();
            }
        });
        let enhanced_account = owner.clone();
        let enhanced_row = adw::SwitchRow::builder()
            .title("Enhanced Preview")
            .subtitle("Show the actual picture of X and Instagram posts instead of a thumbnail, and find the video of X posts. Applies to messages from now on. Off until you turn it on, even with link embeds on")
            .active(crate::link_preview_logic::enhanced_enabled(&self.store, &owner))
            .build();
        automatic
            .bind_property("active", &enhanced_row, "sensitive")
            .sync_create()
            .build();
        let controls = PermissionControls {
            automatic: automatic.downgrade(),
            encrypted: encrypted_row.downgrade(),
            spinner: spinner.downgrade(),
            automatic_changing: Rc::new(Cell::new(false)),
            encrypted_changing: Rc::new(Cell::new(false)),
            pending: Rc::new(Cell::new(false)),
        };
        let weak = Rc::downgrade(self);
        let guard = controls.clone();
        let account = owner.clone();
        automatic.connect_active_notify(move |row| {
            if guard.automatic_changing.get() || guard.pending.get() {
                return;
            }
            let Some(ui) = weak
                .upgrade()
                .filter(|ui| same_owner(ui, &account, generation))
            else {
                return;
            };
            let (current, encrypted) = ui.link_preview_permissions();
            if row.is_active() == current {
                return;
            }
            if row.is_active() {
                consent(
                    &ui,
                    row,
                    guard.clone(),
                    account.clone(),
                    generation,
                    true,
                    encrypted,
                    false,
                );
            } else {
                begin_permission_update(
                    ui,
                    guard.clone(),
                    account.clone(),
                    generation,
                    false,
                    encrypted,
                );
            }
        });

        let weak = Rc::downgrade(self);
        let guard = controls.clone();
        encrypted_row.connect_active_notify(move |row| {
            if guard.encrypted_changing.get() || guard.pending.get() {
                return;
            }
            let Some(ui) = weak
                .upgrade()
                .filter(|ui| same_owner(ui, &owner, generation))
            else {
                return;
            };
            let (enabled, current) = ui.link_preview_permissions();
            if row.is_active() == current {
                return;
            }
            if row.is_active() {
                consent(
                    &ui,
                    row,
                    guard.clone(),
                    owner.clone(),
                    generation,
                    enabled,
                    true,
                    true,
                );
            } else {
                begin_permission_update(
                    ui,
                    guard.clone(),
                    owner.clone(),
                    generation,
                    enabled,
                    false,
                );
            }
        });

        let enhanced_changing = Rc::new(Cell::new(false));
        let weak = Rc::downgrade(self);
        enhanced_row.connect_active_notify(move |row| {
            if enhanced_changing.get() {
                return;
            }
            let Some(ui) = weak
                .upgrade()
                .filter(|ui| same_owner(ui, &enhanced_account, generation))
            else {
                return;
            };
            if !row.is_active() {
                if !ui.set_enhanced_previews(false) {
                    set_switch(row, &enhanced_changing, true);
                }
                return;
            }
            // The switch only shows on once the choice is saved.
            set_switch(row, &enhanced_changing, false);
            let dialog = adw::AlertDialog::builder()
                .heading("Enable Enhanced Preview?")
                .body("For X and Instagram posts this device loads the full-size picture from their media servers, which can see your IP address and when you read the message. Finding an X post's video also requires allowing d.fxtwitter.com in Sources. That third-party service (FxEmbed) sees the post's address and your IP address. Videos play only when you press play. This applies only to messages from the moment you turn it on; earlier ones keep the preview they have.")
                .build();
            dialog.add_responses(&[("cancel", "Cancel"), ("enable", "Enable")]);
            dialog.set_default_response(Some("cancel"));
            dialog.set_response_appearance("enable", adw::ResponseAppearance::Suggested);
            let (weak, row, changing) = (Rc::downgrade(&ui), row.downgrade(), enhanced_changing.clone());
            dialog.connect_response(Some("enable"), move |_, _| {
                if let (Some(ui), Some(row)) = (weak.upgrade(), row.upgrade())
                    && ui.set_enhanced_previews(true)
                {
                    set_switch(&row, &changing, true);
                }
            });
            dialog.present(Some(&ui.window));
        });

        group.add(&automatic);
        group.add(&encrypted_row);
        group.add(&sources);
        group.add(&enhanced_row);
        group
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        inline_emoji_ui::InlineMessageText,
        packs::{InlineAsset, InlineEmoji, InlineRange},
    };

    #[test]
    fn consent_requires_a_candidate_ask_and_both_applicable_permissions() {
        use crate::link_preview_sources::Action;
        assert!(consent_prompt_allowed(true, Action::Ask, (true, false), false));
        assert!(consent_prompt_allowed(true, Action::Ask, (true, true), true));
        assert!(!consent_prompt_allowed(false, Action::Ask, (true, true), false));
        assert!(!consent_prompt_allowed(true, Action::Allow, (true, true), false));
        assert!(!consent_prompt_allowed(true, Action::Block, (true, true), false));
        assert!(!consent_prompt_allowed(true, Action::Ask, (false, true), false));
        assert!(!consent_prompt_allowed(true, Action::Ask, (true, false), true));
    }

    #[test]
    fn an_unknown_source_needs_inline_consent() {
        let action = crate::link_preview_sources::Rules::default().action("https://unknown.example/post");
        assert!(consent_prompt_allowed(true, action, (true, true), false));
    }

    #[test]
    #[ignore = "requires private GTK display"]
    fn native_consent_names_the_host_and_exposes_both_choices() {
        gtk::init().unwrap();
        let (prompt, load, hide) = consent_prompt_widgets("unknown.example");
        let mut found = Vec::new();
        labels(prompt.upcast_ref(), &mut found);
        assert!(found.iter().any(|label| label.text() == "Load a preview from unknown.example?"));
        assert!(found.iter().all(|label| !label.uses_markup()));
        assert_eq!(load.label().as_deref(), Some("Load Preview"));
        assert_eq!(hide.label().as_deref(), Some("Keep Hidden"));
        assert!(load.is_focusable() && hide.is_focusable());
    }

    #[test]
    #[ignore = "requires private GTK display"]
    fn source_settings_explain_unknown_sources_and_ip_exposure() {
        adw::init().unwrap();
        let group = source_preferences_group();
        assert!(group.description().is_some_and(|description| description.contains("IP address")));
        let row = source_combo_row("unknown.example", crate::link_preview_sources::Action::Ask);
        assert_eq!(row.selected(), 1);
        let model = row.model().unwrap().downcast::<gtk::StringList>().unwrap();
        assert_eq!(model.n_items(), 3);
        assert_eq!(model.string(0).as_deref(), Some("Allow"));
        assert_eq!(model.string(1).as_deref(), Some("Ask"));
        assert_eq!(model.string(2).as_deref(), Some("Block"));
        assert_eq!(source_combo_row("youtube.com", crate::link_preview_sources::Action::Allow).selected(), 0);
        assert_eq!(source_combo_row("blocked.example", crate::link_preview_sources::Action::Block).selected(), 2);
    }

    #[test]
    #[ignore = "requires private GTK display"]
    fn native_preferences_expose_and_open_the_sources_row() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.PreviewSourcesNavigationFixture")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.state.borrow_mut().account = "preview-navigation@example.invalid".into();
        ui.window.present();
        let page = adw::PreferencesPage::new();
        let group = ui.link_preview_preferences();
        page.add(&group);
        let (preferences, _) = ui.dialog("Privacy", &page, 600, 700);
        fn sources_row(widget: &gtk::Widget) -> Option<crate::components::NavRow> {
            if let Some(row) = widget.downcast_ref::<crate::components::NavRow>()
                && row.title() == "Sources"
            {
                return Some(row.clone());
            }
            let mut child = widget.first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                if let Some(row) = sources_row(&widget) {
                    return Some(row);
                }
            }
            None
        }
        let sources = sources_row(group.upcast_ref()).expect("Sources is in the actual Link Previews group");
        assert!(sources.is_visible() && sources.is_activatable());
        sources.emit_by_name::<()>("activated", &[]);
        let dialog = ui.window.visible_dialog().expect("Sources opens a dialog");
        assert_eq!(dialog.title(), "Preview Sources");
        let mut found = Vec::new();
        labels(dialog.child().unwrap().upcast_ref(), &mut found);
        assert!(found.iter().any(|label| label.text().contains("IP address")));
        dialog.force_close();
        preferences.force_close();
        ui.window.close();
    }

    #[test]
    #[ignore = "requires private GTK display"]
    fn native_message_consent_is_scoped_and_source_blocks_revoke_it() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.PreviewConsentFixture")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.state.borrow_mut().account = "preview-consent@example.invalid".into();
        let owner = ui.state.borrow().account.clone();
        ui.store.set_pref(&format!("link-previews-enabled:{owner}"), "true").unwrap();
        let first = Message {
            id: "preview-consent-first".into(),
            text: "https://unknown.example/post".into(),
            kind: "text".into(),
            ..Message::default()
        };
        let second = Message { id: "preview-consent-second".into(), ..first.clone() };
        ui.state.borrow_mut().current_mut().messages = vec![first.clone(), second.clone()];
        fn choice(prompt: &gtk::Box, name: &str) -> gtk::Button {
            let actions = prompt.last_child().unwrap();
            let mut child = actions.first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                if let Ok(button) = widget.downcast::<gtk::Button>()
                    && button.label().as_deref() == Some(name)
                {
                    return button;
                }
            }
            panic!("missing consent action {name}");
        }
        let prompt = ui.link_preview_consent_prompt(&first).expect("unknown source asks");
        choice(&prompt, "Load Preview").emit_clicked();
        assert_eq!(ui.link_preview_source_action(&first), Action::Allow);
        assert!(ui.link_preview_consent_prompt(&first).is_none());
        assert_eq!(ui.link_preview_source_action(&second), Action::Ask, "approval is not URL-wide");
        let prompt = ui.link_preview_consent_prompt(&second).unwrap();
        choice(&prompt, "Keep Hidden").emit_clicked();
        assert_eq!(ui.link_preview_source_action(&second), Action::Block);
        assert!(ui.link_preview_consent_prompt(&second).is_none());
        let edited = Message { text: "https://unknown.example/edited".into(), ..first.clone() };
        assert_eq!(ui.link_preview_source_action(&edited), Action::Ask);
        let media_permit = ui.link_preview_media_permit().expect("explicit playback has a revocable source permit");
        let mut rules = Rules::load(&ui.store, &owner);
        rules.set("unknown.example", Action::Block).unwrap();
        ui.set_link_preview_sources(rules).unwrap();
        assert!(!media_permit.allowed(), "changing sources cancels in-flight video resolution");
        assert_eq!(ui.link_preview_source_action(&first), Action::Block, "source blocks override old approval");
        assert!(ui.link_preview_for_message(&first).is_none());
        ui.state.borrow_mut().account = "another-preview-account@example.invalid".into();
        assert_eq!(ui.link_preview_source_action(&first), Action::Ask, "consent is account-scoped");
        choice(&prompt, "Load Preview").emit_clicked();
        assert_eq!(ui.link_preview_source_action(&second), Action::Ask, "a stale callback cannot approve another account");
        ui.window.close();
    }

    #[test]
    #[ignore = "requires private GTK display"]
    fn native_source_rows_save_and_roll_back_on_storage_failure() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.PreviewSourcesFixture")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        let owner = "preview-sources@example.invalid";
        ui.state.borrow_mut().account = owner.into();
        let group = source_preferences_group();
        let rows = Rc::new(RefCell::new(Vec::new()));
        refresh_source_rows(&ui, owner, &group, &rows);
        let youtube = rows.borrow().iter().find(|row| row.title() == "youtube.com").unwrap().clone();
        youtube.set_selected(2);
        assert_eq!(Rules::load(&ui.store, owner).action("https://youtube.com/watch?v=test"), Action::Block);
        ui.store.db.pragma_update(None, "query_only", true).unwrap();
        youtube.set_selected(0);
        assert_eq!(youtube.selected(), 2, "a failed save restores the last durable choice");
        assert_eq!(Rules::load(&ui.store, owner).action("https://youtube.com/watch?v=test"), Action::Block);
        ui.store.db.pragma_update(None, "query_only", false).unwrap();
        ui.state.borrow_mut().account = "different-preview-owner@example.invalid".into();
        youtube.set_selected(1);
        assert_eq!(Rules::load(&ui.store, owner).action("https://youtube.com/watch?v=test"), Action::Block);
        assert_eq!(Rules::load(&ui.store, "different-preview-owner@example.invalid").action("https://youtube.com/"), Action::Allow);
        ui.window.close();
    }

    #[test]
    fn youtube_card_height_does_not_depend_on_the_thumbnail_shape() {
        assert_eq!(large_thumbnail_height(480, 360, true), 180);
        assert_eq!(large_thumbnail_height(1280, 720, true), 180);
        assert_eq!(large_thumbnail_height(0, 0, true), 180);
        assert_eq!(large_thumbnail_height(480, 360, false), 220);
        assert_eq!(large_thumbnail_height(1280, 720, false), 180);
    }

    #[test]
    fn only_a_link_that_answered_with_a_picture_is_a_bare_picture() {
        let card = |direct_image: bool, kind: Kind, file: &str| Preview {
            url: "https://example.com/whatever".into(),
            display_url: "example.com".into(),
            site_name: String::new(),
            title: String::new(),
            description: String::new(),
            kind,
            thumbnail: Some(Thumbnail { path: file.into(), width: 10, height: 10 }),
            media: None,
            enhanced: false,
            direct_image,
            cache: crate::link_previews::Cache::Default,
        };
        // The address does not matter (no extension above): the server said image/*.
        assert!(is_bare_preview(&card(true, Kind::Photo, "t.png")));
        assert!(!is_bare_preview(&card(false, Kind::Photo, "t.png")), "a page that has a picture keeps its card");
        assert!(!is_bare_preview(&card(true, Kind::Article, "t.png")));
        assert!(is_bare_preview(&card(false, Kind::Photo, "t.gif")), "a GIF card is bare as before");
    }

    fn labels(widget: &gtk::Widget, found: &mut Vec<gtk::Label>) {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            found.push(label.clone());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            labels(&current, found);
            child = current.next_sibling();
        }
    }

    fn aspect_images(widget: &gtk::Widget, found: &mut Vec<AspectImage>) {
        if let Some(image) = widget.downcast_ref::<AspectImage>() {
            found.push(image.clone());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            aspect_images(&current, found);
            child = current.next_sibling();
        }
    }
    fn pictures(widget: &gtk::Widget, found: &mut Vec<gtk::Picture>) {
        if let Some(picture) = widget.downcast_ref::<gtk::Picture>() {
            found.push(picture.clone());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            pictures(&current, found);
            child = current.next_sibling();
        }
    }

    #[gtk::test]
    fn native_links_selection_and_preview_clamp() {
        gtk::init().unwrap();
        let source = "😀 Open example.org/a?q=1 and https://second.example/path.";
        let links =
            crate::link_previews::clickable_urls(source, Some(&crate::spoilers::Context::clear()));
        assert_eq!(links.len(), 2);

        let body = wrap(source, "message-text");
        let status = bx(false, 2);
        status.append(&label("12:34", "message-meta"));
        let message = MessageText::with_links(&body, &status, links.clone());
        assert_eq!(body.text(), format!("{source} \u{fffc}"));
        assert!(
            body.label()
                .contains("<a href=\"https://example.org/a?q=1\"")
        );
        assert!(
            body.label()
                .contains("<a href=\"https://second.example/path\"")
        );
        body.select_region(0, source.chars().count() as i32);
        assert_eq!(
            body.selection_bounds(),
            Some((0, source.chars().count() as i32))
        );
        message.refresh_shape();
        // Markup attributes remain GTK-owned; explicit attributes only retain custom shapes.
        assert!(
            body.layout().attributes()
                .is_some_and(|attrs| attrs.attributes().len() >= 3)
        );

        let plain = wrap(source, "message-text");
        linkify_message_label(&plain, source, &links);
        assert_eq!(plain.text(), source);
        assert!(plain.is_selectable());

        let asset = InlineAsset::new("image/png".into(), vec![1]).unwrap();
        let emoji = InlineEmoji::new(
            source.into(),
            vec![InlineRange {
                start: 0,
                end: 1,
                asset: asset.clone(),
            }],
        )
        .unwrap();
        let bytes = glib::Bytes::from_owned(vec![0x55; 20 * 20 * 4]);
        let texture =
            gtk::gdk::MemoryTexture::new(20, 20, gtk::gdk::MemoryFormat::R8g8b8a8, &bytes, 20 * 4);
        let inline_status = bx(false, 2);
        inline_status.append(&label("12:34", "message-meta"));
        let (linked_root, linked_inline) = InlineMessageText::new(source, &emoji, Some(&inline_status), &links);
        linked_inline.set_texture(&asset.cid, texture.clone().upcast());
        let inline_message = linked_root
            .first_child()
            .and_downcast::<MessageText>()
            .unwrap();
        inline_message.set_compact(true);
        let mut inline_labels = Vec::new();
        labels(linked_root.upcast_ref(), &mut inline_labels);
        assert!(inline_labels[0].label().contains("<a href="));
        assert!(
            inline_labels[0]
                .layout().attributes()
                .is_some_and(|attrs| attrs.attributes().len() >= 4)
        );
        let mut inline_pictures = Vec::new();
        pictures(linked_root.upcast_ref(), &mut inline_pictures);
        assert!(inline_pictures.iter().any(gtk::Picture::is_visible));

        let (preview_root, preview_inline) = InlineMessageText::new(source, &emoji, None, &links);
        preview_inline.set_texture(&asset.cid, texture.upcast());
        let mut preview_labels = Vec::new();
        labels(preview_root.upcast_ref(), &mut preview_labels);
        assert!(preview_labels[0].label().contains("<a href="));
        let mut preview_pictures = Vec::new();
        pictures(preview_root.upcast_ref(), &mut preview_pictures);
        assert!(preview_pictures.iter().any(gtk::Picture::is_visible));

        let preview = Preview {
            url: "https://example.org/a?q=1".into(),
            display_url: "example.org/a?q=1".into(),
            site_name: "Example".into(),
            title: "A deliberately long cached title that must stay inside the native card clamp even when the message bubble is narrow".into(),
            description: "A deliberately long cached description that must stay inside four native lines. It remains metadata below the message text and never replaces the clickable source URL.".into(),
            kind: Kind::Article,
            thumbnail: None,
            media: None,
            enhanced: false, direct_image: false, cache: crate::link_previews::Cache::Default,
        };
        let card = link_preview_card(&preview);
        assert_eq!(card.uri(), preview.url);
        let mut card_labels = Vec::new();
        labels(card.upcast_ref(), &mut card_labels);
        assert!(
            card_labels
                .iter()
                .any(|label| label.text() == preview.title && label.lines() == 3)
        );
        assert!(
            card_labels
                .iter()
                .any(|label| label.text() == preview.description && label.lines() == 4)
        );
    }
    #[test]
    #[ignore = "requires private GTK display"]
    fn link_only_bubble_fits_painted_content() {
        gtk::init().unwrap();
        let css=gtk::CssProvider::new();css.load_from_path(asset("style.css"));
        gtk::style_context_add_provider_for_display(&gtk::gdk::Display::default().unwrap(),&css,gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        let source="https://github.com/doromiert/monogram-desktop/pull/1";
        let body=wrap(source,"message-text");
        linkify_message_label(&body,source,&crate::link_previews::clickable_urls(source,None));
        let preview=Preview{url:source.into(),display_url:source.into(),site_name:"GitHub".into(),title:"Pure-Rust sticker renderer, no Java in the Arch package, opt-in Discord emoji completion by raluvy95 · Pull Request #1 · doromiert/monogram-desktop".into(),description:"What changed Sticker renderer Replaces the rlottie C helper with src/bin/monogram-sticker-renderer.rs, which uses the pure-Rust rasterlottie crate. Protocol, size/frame limits, ...".into(),kind:Kind::Article,thumbnail:None,media:None,enhanced:false,direct_image:false,cache:crate::link_previews::Cache::Default};
        let card=link_preview_card(&preview);
        let bubble=crate::components::MessageBubble::new(crate::components::BubbleKind::Text);bubble.append(&body);bubble.append(&card);
        let meta=label("14:25","message-meta");meta.set_halign(gtk::Align::End);bubble.append(&meta);
        let clamp=MessageBubbleLimit::new(&bubble,false);clamp.set_valign(gtk::Align::Start);
        let window=gtk::Window::builder().default_width(1400).default_height(300).child(&clamp).build();window.present();
        let context=glib::MainContext::default();let deadline=std::time::Instant::now()+std::time::Duration::from_millis(200);while std::time::Instant::now()<deadline {context.iteration(false);std::thread::sleep(std::time::Duration::from_millis(1));}
        let painted=body.layout().pixel_size().0.max(card.width());
        eprintln!("Link-only bubble content={}, text={}, preview={}, natural={}",bubble.width(),body.layout().pixel_size().0,card.width(),bubble.measure(gtk::Orientation::Horizontal,-1).1);
        // A few pixels of slack: font rounding differs between machines.
        assert!(bubble.width()<=painted+4,"Unused trailing bubble space: {}px",bubble.width()-painted);
        let source="https://x.com/NyxieonLmao/status/2121897437790945370?a=1cpwWZJOz21HzYAYEQs&s=19";
        let wrapped=wrap(source,"message-text");
        linkify_message_label(&wrapped,source,&crate::link_previews::clickable_urls(source,None));
        bubble.remove(&body);bubble.prepend(&wrapped);
        bubble.remove(&card);
        let card=link_preview_card(&Preview {url:source.into(),display_url:source.into(),site_name:"X (formerly Twitter)".into(),title:"SmugMonke (@NyxieonLmao) on X".into(),description:"Nice n quiet".into(),thumbnail:Some(Thumbnail {path:asset("icons/mobile-emoji/emoji_tabs_faves.png"),width:88,height:88}),..preview.clone()});
        bubble.insert_child_after(&card,Some(&wrapped));
        let settle=||{let until=std::time::Instant::now()+std::time::Duration::from_millis(200);while std::time::Instant::now()<until {context.iteration(false);std::thread::sleep(std::time::Duration::from_millis(1));}};
        settle();
        assert!(wrapped.layout().line_count()>1);
        let painted=wrapped.layout().pixel_size().0.max(card.width());
        // A few pixels of slack: font rounding differs between machines.
        assert!(bubble.width()<=painted+4,"Wrapped link left unused trailing bubble space: {}px (text {}, card {})",bubble.width()-painted,wrapped.layout().pixel_size().0,card.width());
        assert_eq!(clamp.height(),clamp.measure(gtk::Orientation::Vertical,clamp.width()).1,"wrapped preview height uses its fitted width");
        settle();let stable=(bubble.width(),bubble.height(),wrapped.layout().line_count());settle();assert_eq!(stable,(bubble.width(),bubble.height(),wrapped.layout().line_count()),"fitting converges without width/height oscillation");
        window.set_default_size(280,400);settle();assert!(clamp.width()<=280);assert!(wrapped.layout().pixel_size().0<=wrapped.width());
        window.close();
    }

    /// Regression for the clipped link-preview bubble: a long link with an article card and a
    /// wide thumbnail in a narrow chat must stay inside its bubble with a usable text column.
    #[test]
    #[ignore = "uses the network, a private GTK display, bubblewrap and glycin loaders"]
    fn live_tenor_link_shows_an_animating_gif_with_the_star() {
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let privacy = crate::link_previews::Privacy::new("live-card@example.invalid", true, false);
        let source = "https://tenor.com/view/sunday-gif-19457956";
        let permit = privacy.ticket(false).expect("permit");
        let preview = runtime
            .block_on(crate::link_previews::fetch(source, &permit, false))
            .expect("the live Tenor preview");
        assert_eq!(preview.kind, Kind::Photo);
        gtk::init().unwrap();
        let css = gtk::CssProvider::new();
        css.load_from_path(asset("style.css"));
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let card = link_preview_card_with(&preview, None, Some("live-card@example.invalid"));
        let window = gtk::Window::builder().default_width(420).default_height(520).child(&card).build();
        window.present();
        let mut found = Vec::new();
        aspect_images(card.upcast_ref(), &mut found);
        assert_eq!(found.len(), 1);
        let context = glib::MainContext::default();
        let pump = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while found[0].paintable().is_none() && std::time::Instant::now() < deadline {
            pump(20);
        }
        assert!(found[0].paintable().is_some(), "the GIF never appeared");
        // It animates: the paintable object changes while the card is on screen.
        let first = found[0].paintable().unwrap();
        let mut changed = false;
        for _ in 0..60 {
            pump(50);
            if found[0].paintable().is_some_and(|now| now != first) {
                changed = true;
                break;
            }
        }
        assert!(changed, "the GIF did not advance to another frame");
        // Hover the GIF: the star slides in, top left.
        let overlay = found[0].parent().and_downcast::<gtk::Overlay>().expect("the GIF sits in an overlay");
        let motion = overlay
            .observe_controllers()
            .into_iter()
            .flatten()
            .find_map(|c| c.downcast::<gtk::EventControllerMotion>().ok())
            .expect("hover controller");
        motion.emit_by_name::<()>("enter", &[&20.0f64, &20.0f64]);
        pump(400);
        let star = {
            let mut stack = vec![card.clone().upcast::<gtk::Widget>()];
            let mut star = None;
            while let Some(widget) = stack.pop() {
                if widget.has_css_class("gif-star") {
                    star = Some(widget.clone());
                }
                let mut child = widget.first_child();
                while let Some(current) = child {
                    child = current.next_sibling();
                    stack.push(current);
                }
            }
            star.expect("the star")
        };
        assert!(star.is_mapped() && star.height() > 0, "the star is shown while hovering");
        let at = star.compute_point(&found[0], &gtk::graphene::Point::new(0., 0.)).unwrap();
        assert!(at.x() < found[0].width() as f32 / 2. && at.y() < found[0].height() as f32 / 2., "top left, at {:?}", (at.x(), at.y()));
        if let Some(out) = std::env::var_os("MONOGRAM_LINK_CAPTURE") {
            let snapshot = gtk::Snapshot::new();
            gtk::WidgetPaintable::new(Some(&window)).snapshot(&snapshot, window.width() as f64, window.height() as f64);
            window.renderer().unwrap().render_texture(&snapshot.to_node().unwrap(), None).save_to_png(&out).unwrap();
        }
        window.close();
    }

    #[test]
    #[ignore = "requires private GTK display, bubblewrap and glycin loaders"]
    fn a_gif_preview_is_drawn_by_the_sandboxed_player_not_gtks_loader() {
        gtk::init().unwrap();
        let path = std::env::temp_dir().join(format!("monogram-preview-{}.gif", std::process::id()));
        std::fs::write(&path, b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0\x3b").unwrap();
        let source = "https://tenor.com/view/sunday-gif-19457956";
        let preview = Preview {
            url: source.into(),
            display_url: "tenor.com".into(),
            site_name: "Tenor".into(),
            title: "Sunday GIF".into(),
            description: String::new(),
            kind: Kind::Photo,
            thumbnail: Some(Thumbnail { path: path.clone(), width: 1, height: 1 }),
            media: None,
            enhanced: false, direct_image: false, cache: crate::link_previews::Cache::Default,
        };
        let card = link_preview_card(&preview);
        let window = gtk::Window::builder().child(&card).build();
        window.present();
        let mut found = Vec::new();
        aspect_images(card.upcast_ref(), &mut found);
        assert_eq!(found.len(), 1);
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while found[0].paintable().is_none() && std::time::Instant::now() < deadline {
            context.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let drawn = found[0].paintable().is_some();
        // The saved-GIF star is only offered when the card knows the account.
        let starred = |card: &gtk::LinkButton| {
            let mut stack = vec![card.clone().upcast::<gtk::Widget>()];
            while let Some(widget) = stack.pop() {
                if widget.has_css_class("gif-star") {
                    return true;
                }
                let mut child = widget.first_child();
                while let Some(current) = child {
                    child = current.next_sibling();
                    stack.push(current);
                }
            }
            false
        };
        assert!(!starred(&card), "no account, no star");
        let with_star = link_preview_card_with(&preview, None, Some("me@example.invalid"));
        assert!(starred(&with_star), "a GIF card carries the hover star");
        let _ = std::fs::remove_file(&path);
        window.close();
        assert!(drawn, "the GIF never appeared in the card");
    }

    #[test]
    #[ignore = "requires private GTK display"]
    fn long_link_with_thumbnail_stays_inside_its_bubble() {
        gtk::init().unwrap();
        let css=gtk::CssProvider::new();css.load_from_path(asset("style.css"));
        gtk::style_context_add_provider_for_display(&gtk::gdk::Display::default().unwrap(),&css,gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        let path=std::env::temp_dir().join(format!("monogram-preview-{}.png",std::process::id()));
        let pixels=vec![160u8;600*400*4];
        gtk::gdk::MemoryTexture::new(600,400,gtk::gdk::MemoryFormat::R8g8b8a8,&glib::Bytes::from_owned(pixels),600*4).save_to_png(&path).unwrap();
        let source="https://x.com/stonetoss/status/2121649346471219227?a=OryBhoQnfblv81EkuT0&s=19";
        let body=wrap(source,"message-text");
        linkify_message_label(&body,source,&crate::link_previews::clickable_urls(source,None));
        let preview=Preview{url:source.into(),display_url:"x.com/stonetoss/status/2121649346471219227".into(),site_name:"X (formerly Twitter)".into(),title:"Stoneto-ss Comics (@stonetoss)".into(),description:"Stoneto-ss Comics (@stonetoss) on X".into(),kind:Kind::Article,thumbnail:Some(Thumbnail{path:path.clone(),width:600,height:400}),media:None,enhanced:false,direct_image:false,cache:crate::link_previews::Cache::Default};
        let card=link_preview_card(&preview);
        let bubble=crate::components::MessageBubble::new(crate::components::BubbleKind::Text);bubble.append(&body);bubble.append(&card);
        let meta=label("14:25","message-meta");meta.set_halign(gtk::Align::End);bubble.append(&meta);
        let clamp=MessageBubbleLimit::new(&bubble,false);
        let window=gtk::Window::builder().default_width(600).default_height(320).child(&clamp).build();window.present();
        let context=glib::MainContext::default();let deadline=std::time::Instant::now()+std::time::Duration::from_millis(300);while std::time::Instant::now()<deadline {context.iteration(false);std::thread::sleep(std::time::Duration::from_millis(1));}
        let (body_text,card_width,bubble_width)=(body.layout().pixel_size().0,card.width(),bubble.width());
        let mut found=Vec::new();labels(card.upcast_ref(),&mut found);
        let column=found.iter().map(|l|l.width()).max().unwrap_or(0);
        eprintln!("bubble={bubble_width} body.width={} body.text={body_text} card={card_width} text-column={column} natural={}",body.width(),bubble.measure(gtk::Orientation::Horizontal,-1).1);
        if let Some(out)=std::env::var_os("MONOGRAM_LINK_CAPTURE") {
            let snapshot=gtk::Snapshot::new();
            gtk::WidgetPaintable::new(Some(&window)).snapshot(&snapshot,window.width() as f64,window.height() as f64);
            window.renderer().unwrap().render_texture(&snapshot.to_node().unwrap(),None).save_to_png(&out).unwrap();
        }
        let _=std::fs::remove_file(&path);
        assert!(body_text<=bubble_width,"link text ({body_text}px) is wider than its bubble ({bubble_width}px)");
        assert!(column>=110,"preview text column is crushed to {column}px");
        window.close();
    }
    /// The timeline scrolls with a horizontal policy of Never, so GTK hands its widest child's
    /// minimum width to the whole chat pane. A single unbreakable link must not do that: it made
    /// the window request more width than its breakpoint bin had (a libadwaita warning on every
    /// layout pass).
    #[test]
    #[ignore = "requires private GTK display"]
    fn long_link_does_not_raise_the_timelines_minimum_width() {
        gtk::init().unwrap();
        let css=gtk::CssProvider::new();css.load_from_path(asset("style.css"));
        gtk::style_context_add_provider_for_display(&gtk::gdk::Display::default().unwrap(),&css,gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        let source="https://x.com/stonetoss/status/2121649346471219227?a=OryBhoQnfblv81EkuT0&s=19";
        let body=wrap(source,"message-text");
        linkify_message_label(&body,source,&crate::link_previews::clickable_urls(source,None));
        // The link label wraps anywhere, so its own minimum is small. What matters is that the
        // timeline does not ask for more than the narrow limit, whatever the label reports.
        let bubble=crate::components::MessageBubble::new(crate::components::BubbleKind::Text);bubble.append(&body);
        let column=bx(true,0);column.append(&MessageBubbleLimit::new(&bubble,false));
        let scroller=scroll(&column);
        let minimum=scroller.measure(gtk::Orientation::Horizontal,-1).0;
        assert!(minimum<=360,"a long link raised the timeline's minimum width to {minimum}px");
    }

    /// Clicking a large picture opens it in the viewer; a card built without a viewer has no such
    /// click, and the viewer really opens on the picture's file.
    #[test]
    #[ignore = "requires private GTK display"]
    fn a_large_picture_opens_the_viewer() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.PreviewViewerFixture")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.window.present();
        let directory = std::env::temp_dir().join(format!("monogram-preview-viewer-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("picture.png");
        let texture = gtk::gdk::MemoryTexture::new(
            64,
            48,
            gtk::gdk::MemoryFormat::B8g8r8a8Premultiplied,
            &glib::Bytes::from_owned(vec![200u8; 64 * 48 * 4]),
            64 * 4,
        );
        texture.save_to_png(&path).unwrap();
        let preview = Preview {
            url: "https://x.com/a/status/1".into(),
            display_url: "x.com".into(),
            site_name: "X".into(),
            title: "Post".into(),
            description: String::new(),
            kind: Kind::Photo,
            thumbnail: Some(Thumbnail { path: path.clone(), width: 64, height: 48 }),
            media: None,
            enhanced: false, direct_image: false, cache: crate::link_previews::Cache::Default,
        };
        let clicks = |card: &gtk::LinkButton| {
            let mut found = Vec::new();
            pictures(card.upcast_ref(), &mut found);
            let picture = found.first().expect("the large picture").clone();
            picture
                .observe_controllers()
                .iter::<glib::Object>()
                .flatten()
                .filter(|controller| controller.is::<gtk::GestureClick>())
                .count()
        };
        let card = link_preview_card_with(&preview, Some(Rc::new(|_, _| {})), None);
        assert_eq!(clicks(&card), 1, "the picture is clickable");
        assert!(
            card.measure(gtk::Orientation::Horizontal, -1).0 < LARGE_THUMBNAIL_WIDTH,
            "a large picture must not force a minimum width, or narrow chats warn on every layout"
        );
        assert_eq!(clicks(&link_preview_card(&preview)), 0, "without a viewer the card only links");
        assert!(ui.active_media.borrow().is_none());
        // Signed in, the picture is still no chat message: the viewer must neither close itself
        // on opening nor ignore being closed.
        ui.state.borrow_mut().account = "me@example.invalid".into();
        ui.view_picture("Post", path.clone(), None);
        assert!(ui.active_media.borrow().is_some(), "the viewer opened");
        let viewer = ui.active_media.borrow().clone().unwrap();
        let context = glib::MainContext::default();
        let settle = std::time::Instant::now() + std::time::Duration::from_millis(600);
        while std::time::Instant::now() < settle {
            context.iteration(false);
        }
        assert!(viewer.root.parent().is_some(), "the viewer stays open on a signed-in account");
        fn shown(widget: &gtk::Widget, tooltip: &str) -> Option<bool> {
            if widget.is::<gtk::Button>() && widget.tooltip_text().as_deref() == Some(tooltip) {
                return Some(widget.is_visible());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = shown(&current, tooltip) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        let root = viewer.root.upcast_ref::<gtk::Widget>();
        assert_eq!(shown(root, "Edit a copy and add it to your message"), Some(true), "a preview picture can be edited");
        assert_eq!(shown(root, "Download a copy"), Some(false), "a preview picture is no attachment to download");
        viewer.close();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while ui.active_media.borrow().is_some() && std::time::Instant::now() < deadline {
            context.iteration(false);
        }
        assert!(ui.active_media.borrow().is_none(), "closing the viewer really closes it");
        let _ = std::fs::remove_dir_all(directory);
        ui.window.close();
    }
}
