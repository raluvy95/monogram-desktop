use crate::ui::favorite_order::{self, Kind as FavoriteKind};
use crate::{
    packs::{Asset, Job, Kind, Library, Pack, Snapshot},
    ui::Ui,
};
use adw::prelude::*;
use gtk::{gio, glib};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    sync::OnceLock,
    time::Duration,
};

pub(crate) async fn lottie_permit() -> tokio::sync::OwnedSemaphorePermit {
    static WORKERS: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
    WORKERS
        .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(4)))
        .clone()
        .acquire_owned()
        .await
        .expect("lottie worker semaphore remains open")
}

fn lottie_visible(picture: &gtk::Picture, scroll: &glib::WeakRef<gtk::ScrolledWindow>) -> bool {
    scroll.upgrade().is_some_and(|scroll| {
        picture.compute_bounds(&scroll).is_some_and(|bounds| {
            bounds.y() + bounds.height() >= 0. && bounds.y() <= scroll.height() as f32
                && bounds.x() + bounds.width() >= 0. && bounds.x() <= scroll.width() as f32
        })
    })
}

fn wait_lottie_visible(
    picture: glib::WeakRef<gtk::Picture>,
    spinner: glib::WeakRef<gtk::Spinner>,
    scroll: glib::WeakRef<gtk::ScrolledWindow>,
    source: LottieSource,
    serial: Rc<Cell<u64>>,
    expected: u64,
) {
    glib::timeout_add_local_once(Duration::from_millis(100), move || {
        if serial.get() != expected {
            return;
        }
        let (Some(picture), Some(spinner), Some(scroll)) =
            (picture.upgrade(), spinner.upgrade(), scroll.upgrade())
        else {
            return;
        };
        if lottie_visible(&picture, &scroll.downgrade()) {
            start_lottie(&picture, &spinner, &scroll, source, serial);
        } else {
            wait_lottie_visible(
                picture.downgrade(),
                spinner.downgrade(),
                scroll.downgrade(),
                source,
                serial,
                expected,
            );
        }
    });
}

fn schedule_lottie_frame(
    picture: glib::WeakRef<gtk::Picture>,
    spinner: glib::WeakRef<gtk::Spinner>,
    scroll: glib::WeakRef<gtk::ScrolledWindow>,
    source: LottieSource,
    serial: Rc<Cell<u64>>,
    expected: u64,
    cancel: gio::Cancellable,
    decoder: crate::lottie::Decoder,
    delay: Duration,
) {
    glib::timeout_add_local_once(delay.max(Duration::from_millis(16)), move || {
        let Some(picture_now) = picture.upgrade() else {
            return;
        };
        if serial.get() != expected || cancel.is_cancelled() {
            return;
        }
        if crate::focus_pause::frozen() {
            return schedule_lottie_frame(picture, spinner, scroll, source, serial, expected, cancel, decoder, Duration::from_millis(100));
        }
        if !lottie_visible(&picture_now, &scroll) {
            cancel.cancel();
            let waiting = expected.wrapping_add(1);
            serial.set(waiting);
            drop(decoder);
            wait_lottie_visible(picture, spinner, scroll, source, serial, waiting);
            return;
        }
        let picture_after = picture.clone();
        let scroll_after = scroll.clone();
        let serial_after = serial.clone();
        let cancel_after = cancel.clone();
        glib::spawn_future_local(async move {
            let permit = lottie_permit().await;
            // The tile may have scrolled away while this waited for a slot: do not spend one on a
            // frame nobody will see, and close its decoder off the main thread.
            if serial_after.get() != expected || cancel_after.is_cancelled() || picture_after.upgrade().is_none() {
                drop(permit);
                gio::spawn_blocking(move || drop(decoder));
                return;
            }
            let result = gio::spawn_blocking(move || {
                let mut decoder = decoder;
                let frame = decoder.frame();
                (decoder, frame)
            })
            .await;
            drop(permit);
            let Ok((decoder, Ok(frame))) = result else {
                return;
            };
            let Some(picture) = picture_after.upgrade() else {
                return;
            };
            if serial_after.get() != expected || cancel_after.is_cancelled() {
                return;
            }
            picture.set_paintable(Some(&frame.texture));
            schedule_lottie_frame(
                picture.downgrade(),
                spinner,
                scroll_after,
                source,
                serial_after,
                expected,
                cancel_after,
                decoder,
                frame.delay,
            );
        });
    });
}

fn start_lottie(
    picture: &gtk::Picture,
    spinner: &gtk::Spinner,
    scroll: &gtk::ScrolledWindow,
    source: LottieSource,
    serial: Rc<Cell<u64>>,
) {
    let expected = serial.get().wrapping_add(1);
    serial.set(expected);
    let cancel = gio::Cancellable::new();
    let picture_weak = picture.downgrade();
    let spinner_weak = spinner.downgrade();
    let scroll_weak = scroll.downgrade();
    let source_frames = source.clone();
    glib::spawn_future_local(async move {
        let permit = lottie_permit().await;
        // This waited its turn behind every other tile. Jumping to the end of a long pack maps and
        // unmaps hundreds of tiles on the way, and each of those is still in the queue: without
        // this check every one of them would decode in turn before the tiles on screen now.
        // A tile that has gone is skipped here, in microseconds, without opening anything.
        if serial.get() != expected || cancel.is_cancelled() {
            drop(permit);
            return;
        }
        let Some(live) = picture_weak.upgrade() else {
            drop(permit);
            return;
        };
        // Mapped but not in view (a row just beyond the edge): wait until it is, rather than
        // spending a decoder on it ahead of a tile you can see.
        if !lottie_visible(&live, &scroll_weak) {
            drop(permit);
            wait_lottie_visible(picture_weak, spinner_weak, scroll_weak, source_frames, serial, expected);
            return;
        }
        drop(live);
        let worker_cancel = cancel.clone();
        let result = gio::spawn_blocking(move || {
            let input = source()?;
            let mut decoder = crate::lottie::Decoder::open(input, 192, &worker_cancel)?;
            let frame = decoder.frame()?;
            Ok::<_, &'static str>((decoder, frame))
        })
        .await;
        drop(permit);
        let Some(picture) = picture_weak.upgrade() else {
            return;
        };
        let (decoder, frame) = match result {
            Ok(Ok(started)) => started,
            failure => {
                if serial.get() == expected && !cancel.is_cancelled() {
                    let reason = match failure {
                        Ok(Err(reason)) => reason,
                        _ => "The preview worker stopped",
                    };
                    eprintln!("Monogram preview failed: {reason}");
                    show_preview_error(&picture, reason);
                }
                return;
            }
        };
        if serial.get() != expected || cancel.is_cancelled() {
            return;
        }
        picture.set_paintable(Some(&frame.texture));
        if let Some(spinner) = spinner_weak.upgrade() {
            spinner.stop();
            spinner.set_visible(false);
        }
        schedule_lottie_frame(
            picture.downgrade(),
            spinner_weak,
            scroll_weak,
            source_frames,
            serial,
            expected,
            cancel,
            decoder,
            frame.delay,
        );
    });
}

/// Edge, in pixels, of the artwork decoded while a sticker is held; stickers are authored at 512.
const HQ_EDGE: u32 = 512;

/// Plays an animated sticker at full size into `picture` until `cancel` fires or it is dropped.
fn play_lottie_full_quality(
    picture: &gtk::Picture,
    ready: Rc<dyn Fn()>,
    cancel: gio::Cancellable,
    source: impl Fn() -> Result<crate::downloads::VerifiedFile, &'static str> + Send + Sync + 'static,
) {
    let picture = picture.downgrade();
    glib::spawn_future_local(async move {
        let worker_cancel = cancel.clone();
        let opened = gio::spawn_blocking(move || {
            let mut decoder = crate::lottie::Decoder::open(source()?, HQ_EDGE, &worker_cancel)?;
            let frame = decoder.frame()?;
            Ok::<_, &'static str>((decoder, frame))
        })
        .await;
        let Ok(Ok((mut decoder, mut frame))) = opened else { return };
        loop {
            let live = picture.upgrade().filter(|_| !cancel.is_cancelled());
            let Some(live) = live else {
                gio::spawn_blocking(move || drop(decoder));
                return;
            };
            live.set_paintable(Some(&frame.texture));
            ready();
            glib::timeout_future(frame.delay.max(Duration::from_millis(16))).await;
            if cancel.is_cancelled() {
                gio::spawn_blocking(move || drop(decoder));
                return;
            }
            let next = gio::spawn_blocking(move || {
                let mut decoder = decoder;
                let frame = decoder.frame();
                (decoder, frame)
            })
            .await;
            let Ok((next_decoder, Ok(next_frame))) = next else { return };
            decoder = next_decoder;
            frame = next_frame;
        }
    });
}

/// Replaces a tile's loading spinner with a stock GNOME icon when its artwork cannot be shown.
fn show_preview_error(picture: &gtk::Picture, reason: &str) {
    if let Some(button) = picture.ancestor(gtk::Button::static_type()).and_downcast::<gtk::Button>() {
        button.set_icon_name("image-missing-symbolic");
        button.set_tooltip_text(Some(reason));
    }
}

type LottieSource=Arc<dyn Fn()->Result<crate::downloads::VerifiedFile,&'static str>+Send+Sync>;

fn install_lottie(
    picture: &gtk::Picture,
    spinner: &gtk::Spinner,
    scroll: &gtk::ScrolledWindow,
    verified: crate::downloads::VerifiedFile,
) {
    install_lottie_reopenable(picture,spinner,scroll,move||verified.reopen());
}
fn install_lottie_reopenable(picture:&gtk::Picture,spinner:&gtk::Spinner,scroll:&gtk::ScrolledWindow,open:impl Fn()->Result<crate::downloads::VerifiedFile,&'static str>+Send+Sync+'static) {
    let source:LottieSource=Arc::new(open);
    let serial = Rc::new(Cell::new(0));
    let picture_weak = picture.downgrade();
    let spinner_weak = spinner.downgrade();
    let scroll_weak = scroll.downgrade();
    let source_map = source.clone();
    let serial_map = serial.clone();
    picture.connect_map(move |_| {
        if let (Some(picture), Some(spinner), Some(scroll)) = (
            picture_weak.upgrade(),
            spinner_weak.upgrade(),
            scroll_weak.upgrade(),
        ) {
            start_lottie(
                &picture,
                &spinner,
                &scroll,
                source_map.clone(),
                serial_map.clone(),
            );
        }
    });
    let serial_unmap = serial.clone();
    picture.connect_unmap(move |_| serial_unmap.set(serial_unmap.get().wrapping_add(1)));
    if picture.is_mapped() {
        start_lottie(picture, spinner, scroll, source, serial);
    }
}

#[path = "gif_grid.rs"]
mod gif_grid;

/// Which saved GIFs the picker shows. `Uncategorized` is the placeholder every favorite without a
/// category belongs to; `Tag` is a suggestion derived from provider tags.
#[derive(Clone, Debug, PartialEq, Eq)]
enum GifFilter {
    Uncategorized,
    Category(String),
    Tag(String),
}
impl GifFilter {
    fn allows(filter: &Option<GifFilter>, item: &crate::gifs::GifItem) -> bool {
        match filter {
            None => true,
            Some(GifFilter::Uncategorized) => item.category.is_none(),
            Some(GifFilter::Category(name)) => item.category.as_ref() == Some(name),
            Some(GifFilter::Tag(tag)) => item.tags.contains(tag),
        }
    }
}

/// What the picker shows when the search box is empty: two cards, then the chosen list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GifMode {
    Landing,
    Favorites,
    Recents,
}
impl GifMode {
    /// Typing a query searches both saved lists (or the provider), whatever card was open.
    fn effective(self, query: &str) -> Option<GifMode> {
        if query.is_empty() { Some(self) } else { None }
    }
}

/// Cheap identity of the saved lists, to skip redrawing an unchanged page.
fn fingerprint(snapshot: &crate::gifs::Snapshot) -> Vec<String> {
    let line = |kind: &str, item: &crate::gifs::GifItem| {
        format!("{kind}|{}|{:?}|{}", item.id, item.category, item.tags.len())
    };
    snapshot
        .favorites
        .iter()
        .map(|item| line("f", item))
        .chain(snapshot.recents.iter().map(|item| line("r", item)))
        .collect()
}

pub(crate) struct GifLibraryPage {
    pub(crate) root: gtk::Box,
    snapshot: RefCell<Option<crate::gifs::Snapshot>>,
    configured_known: Cell<bool>,
    checking_keys: Cell<bool>,
    landing: gtk::Box,
    back: gtk::Button,
    mode: Cell<GifMode>,
    filters: gtk::Box,
    filter: RefCell<Option<GifFilter>>,
    add_link: gtk::Button,
    ui: std::rc::Weak<Ui>,
    library: crate::gifs::Library,
    status: gtk::Label,
    grid: gif_grid::Mosaic,
    scroll: gtk::ScrolledWindow,
    favorite_preview: favorite_order::Preview,
    items: RefCell<Vec<crate::gifs::GifItem>>,
    add_key: gtk::Button,
    retry: gtk::Button,
    configured: Cell<bool>,
    saved_view: Cell<bool>,
    failed: Cell<bool>,
    request: RefCell<Option<crate::gifs::Request>>,
    request_serial: Cell<u64>,
    query: RefCell<String>,
    offset: RefCell<Option<String>>,
    on_send: Box<dyn Fn(std::path::PathBuf)>,
    /// A search result is handed over as its link, which the chat then previews as a GIF.
    on_link: Box<dyn Fn(String)>,
}

/// The address a provider GIF is shared as: its GIF file on the provider's own host, without the
/// query string (tracking and session parameters belong to this client, not to the chat). None for
/// any GIF kept from elsewhere, which is shared as the stored file.
fn gif_link(item: &crate::gifs::GifItem) -> Option<String> {
    let address = item.original.url.as_deref()?;
    if !crate::gifs::valid_asset_url(address) {
        return None;
    }
    let mut url = reqwest::Url::parse(address).ok()?;
    if url.scheme() != "https" || !url.path().to_ascii_lowercase().ends_with(".gif") {
        return None;
    }
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

impl GifLibraryPage {
    pub(crate) fn new(
        library: crate::gifs::Library,
        parent: &adw::ApplicationWindow,
        ui: std::rc::Weak<Ui>,
        on_send: impl Fn(std::path::PathBuf) + 'static,
        on_link: impl Fn(String) + 'static,
    ) -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.add_css_class("gif-library-page");
        root.set_margin_start(10);
        root.set_margin_end(10);
        root.set_margin_bottom(10);
        root.set_vexpand(true);
        let feedback = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let status = gtk::Label::builder()
            .xalign(0.)
            .wrap(true)
            .hexpand(true)
            .build();
        status.add_css_class("dim-label");
        feedback.append(&status);
        let add_key = gtk::Button::with_label("Add key");
        add_key.set_visible(false);
        feedback.append(&add_key);
        let retry = gtk::Button::with_label("Retry");
        retry.set_visible(false);
        feedback.append(&retry);
        let add_link = gtk::Button::with_label("Add link");
        add_link.set_visible(false);
        add_link.set_tooltip_text(Some("Save this GIF link to Favorites"));
        feedback.append(&add_link);
        root.append(&feedback);
        let back = gtk::Button::from_icon_name("go-previous-symbolic");
        back.add_css_class("flat");
        back.set_tooltip_text(Some("Back to Favorites and Recent"));
        back.set_visible(false);
        feedback.prepend(&back);
        let landing = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        landing.set_homogeneous(true);
        landing.add_css_class("gif-landing");
        root.append(&landing);
        let filters = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        filters.add_css_class("gif-category-bar");
        filters.set_visible(false);
        let filter_scroll = gtk::ScrolledWindow::builder()
            .child(&filters)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .build();
        root.append(&filter_scroll);
        let grid = gif_grid::Mosaic::new(|_| gtk::Box::new(gtk::Orientation::Vertical, 0).upcast());
        grid.add_css_class("gif-library-grid");
        let scroll = gtk::ScrolledWindow::builder()
            .child(&grid)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();
        let favorite_preview = favorite_order::Preview::new(&scroll);
        root.append(&favorite_preview);
        let page = Rc::new(Self {
            root,
            snapshot: RefCell::new(None),
            configured_known: Cell::new(false),
            checking_keys: Cell::new(false),
            landing,
            back,
            mode: Cell::new(GifMode::Landing),
            filters,
            filter: RefCell::new(None),
            add_link,
            ui,
            library,
            status,
            grid,
            scroll: scroll.clone(),
            favorite_preview,
            items: RefCell::new(Vec::new()),
            add_key,
            retry,
            configured: Cell::new(false),
            saved_view: Cell::new(true),
            failed: Cell::new(false),
            request: RefCell::new(None),
            request_serial: Cell::new(0),
            query: RefCell::new(String::new()),
            offset: RefCell::new(None),
            on_send: Box::new(on_send),
            on_link: Box::new(on_link),
        });
        let weak = Rc::downgrade(&page);
        page.grid.set_factory(move |index| {
            let Some(page) = weak.upgrade() else {
                return gtk::Box::new(gtk::Orientation::Vertical, 0).upcast();
            };
            let item = page.items.borrow().get(index).cloned();
            item.map(|item| page.gif_tile(item))
                .unwrap_or_else(|| gtk::Box::new(gtk::Orientation::Vertical, 0).upcast())
        });
        let weak = Rc::downgrade(&page);
        page.favorite_preview.set_layout(move |keys, preview| {
            let page = weak.upgrade()?;
            let items = page.items.borrow();
            let owner = page.library.account();
            let mut ratios = Vec::with_capacity(items.len());
            for key in keys {
                let item = items.iter().find(|item| {
                    item.favorite && favorite_order::gif_key(owner, &item.id) == *key
                })?;
                ratios.push(item.preview.width.max(1) as f64 / item.preview.height.max(1) as f64);
            }
            ratios.extend(
                items.iter().filter(|item| !item.favorite).map(|item| {
                    item.preview.width.max(1) as f64 / item.preview.height.max(1) as f64
                }),
            );
            let origin = page
                .grid
                .compute_point(preview, &gtk::graphene::Point::new(0., 0.))?;
            Some(
                page.grid
                    .prospective_rects(&ratios)
                    .into_iter()
                    .take(keys.len())
                    .map(|rect| {
                        gtk::graphene::Rect::new(
                            origin.x() + rect.x as f32,
                            origin.y() + rect.y as f32,
                            rect.width as f32,
                            rect.height as f32,
                        )
                    })
                    .collect(),
            )
        });
        let weak = Rc::downgrade(&page);
        scroll.vadjustment().connect_value_changed(move |_| {
            if let Some(page) = weak.upgrade() {
                page.grid.refresh();
                page.maybe_load_more();
            }
        });
        let weak = Rc::downgrade(&page);
        scroll.vadjustment().connect_changed(move |_| {
            if let Some(page) = weak.upgrade() {
                page.grid.refresh();
                page.maybe_load_more();
            }
        });
        let weak = Rc::downgrade(&page);
        scroll.connect_map(move |_| {
            if let Some(page) = weak.upgrade() {
                page.grid.refresh();
                page.maybe_load_more();
            }
        });
        let weak = Rc::downgrade(&page);
        let parent = parent.downgrade();
        page.add_key.connect_clicked(move |_| {
            if let (Some(page), Some(parent)) = (weak.upgrade(), parent.upgrade()) {
                page.settings(&parent);
            }
        });
        let weak = Rc::downgrade(&page);
        page.back.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.mode.set(GifMode::Landing);
                page.show_saved();
            }
        });
        let weak = Rc::downgrade(&page);
        page.add_link.connect_clicked(move |button| {
            let Some(page) = weak.upgrade() else { return };
            let address = page.query.borrow().clone();
            button.set_sensitive(false);
            page.status.set_label("Saving GIF link…");
            let library = page.library.clone();
            glib::spawn_future_local(async move {
                let result = library
                    .add_link(&address, crate::gifs::Request::new())
                    .await;
                page.add_link.set_sensitive(true);
                match result {
                    Ok(_) => {
                        page.status.set_label("Link saved to Favorites");
                        page.add_link.set_visible(false);
                        page.query.replace(String::new());
                        page.show_saved();
                    }
                    Err(error) => page.status.set_label(&error.to_string()),
                }
            });
        });
        let weak = Rc::downgrade(&page);
        page.retry.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.failed.set(false);
                let append = page.offset.borrow().is_some();
                page.load(append);
            }
        });
        page.show_saved();
        page
    }

    pub(crate) fn bind_search(self: &Rc<Self>, search: &gtk::SearchEntry) {
        let weak = Rc::downgrade(self);
        search.connect_search_changed(move |search| {
            let Some(page) = weak.upgrade().filter(|page| page.root.is_mapped()) else {
                return;
            };
            page.query.replace(search.text().trim().to_string());
            page.add_link
                .set_visible(page.query.borrow().starts_with("https://"));
            page.offset.replace(None);
            page.failed.set(false);
            if page.configured.get() && !page.query.borrow().is_empty() {
                page.load(false);
            } else {
                page.show_saved();
            }
        });
    }

    /// Shows the saved lists at once from the last snapshot (no keyring or database wait), then
    /// refreshes quietly and redraws only when something actually changed.
    fn show_saved(self: &Rc<Self>) {
        self.saved_view.set(true);
        if let Some(request) = self.request.take() {
            request.cancel();
        }
        let serial = self.request_serial.get().wrapping_add(1);
        self.request_serial.set(serial);
        let cached = self.snapshot.borrow().clone();
        match &cached {
            Some(snapshot) => self.apply_saved(snapshot),
            None => self.status.set_label("Loading saved GIFs…"),
        }
        let library = self.library.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let saved = library.snapshot().await;
            let Some(page) = weak
                .upgrade()
                .filter(|page| page.request_serial.get() == serial)
            else {
                return;
            };
            match saved {
                Ok(snapshot) => {
                    let unchanged = cached
                        .as_ref()
                        .is_some_and(|old| fingerprint(old) == fingerprint(&snapshot));
                    page.snapshot.replace(Some(snapshot.clone()));
                    if !unchanged {
                        page.apply_saved(&snapshot);
                    }
                }
                Err(error) => page.status.set_label(&error.to_string()),
            }
        });
        self.check_keys();
    }

    /// The keyring is asked once, independently of showing the saved GIFs, so a slow or locked
    /// keyring can never hold the page back.
    fn check_keys(self: &Rc<Self>) {
        if self.configured_known.get() || self.checking_keys.replace(true) {
            return;
        }
        let library = self.library.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let configured = library.configured().await;
            let Some(page) = weak.upgrade() else { return };
            page.checking_keys.set(false);
            let has_key = matches!(configured, Ok(true));
            page.configured.set(has_key);
            page.configured_known.set(configured.is_ok());
            page.add_key.set_visible(!has_key);
            let snapshot = page.snapshot.borrow().clone();
            if page.saved_view.get()
                && let Some(snapshot) = snapshot
            {
                page.apply_saved(&snapshot);
            }
            if let Err(error) = configured {
                page.status.set_label(&error.to_string());
            }
        });
    }

    fn apply_saved(self: &Rc<Self>, snapshot: &crate::gifs::Snapshot) {
        let has_key = self.configured.get();
        {
                    let query = self.query.borrow().to_lowercase();
                    let view = self.mode.get().effective(&query);
                    self.landing.set_visible(view == Some(GifMode::Landing));
                    self.favorite_preview
                        .set_visible(view != Some(GifMode::Landing));
                    self.back.set_visible(
                        view.is_some_and(|mode| mode != GifMode::Landing),
                    );
                    if view == Some(GifMode::Landing) {
                        self.rebuild_filters(&[]);
                        self.show_landing(&snapshot);
                        self.status.set_label(if has_key {
                            "Search above, or open Favorites or Recent"
                        } else {
                            "Open Favorites or Recent · Add a GIF provider key to search online"
                        });
                        self.render(Vec::new(), false);
                    } else {
                        let favorites_view = view == Some(GifMode::Favorites);
                        self.rebuild_filters(if favorites_view {
                            &snapshot.favorites
                        } else {
                            &[]
                        });
                        let filter = self.filter.borrow().clone();
                        let mut items: Vec<_> = match view {
                            Some(GifMode::Recents) => snapshot.recents.clone(),
                            _ => snapshot
                                .favorites
                                .iter()
                                .filter(|item| GifFilter::allows(&filter, item))
                                .cloned()
                                .collect(),
                        };
                        if favorites_view {
                            self.sort_saved_favorites(&mut items);
                        } else if view.is_none() {
                            let ids: std::collections::HashSet<_> =
                                items.iter().map(|item| item.id.clone()).collect();
                            items.extend(
                                snapshot
                                    .recents
                                    .iter().cloned()
                                    .filter(|item| !ids.contains(&item.id)),
                            );
                        }
                        items.retain(|item| {
                            query.is_empty()
                                || item.title.to_lowercase().contains(&query)
                                || item.tags.iter().any(|tag| tag.contains(&query))
                        });
                        self.status.set_label(match view {
                            Some(GifMode::Favorites) => "Favorites",
                            Some(GifMode::Recents) => "Recent · the last 20 GIFs you used",
                            _ if has_key => "Saved GIFs",
                            _ => "Saved GIFs · Add a GIF provider key to search online",
                        });
                        self.render(items, false);
                    }
                        }
    }

    fn maybe_load_more(self: &Rc<Self>) {
        let adjustment = self.scroll.vadjustment();
        if self.root.is_mapped()
            && self.request.borrow().is_none()
            && !self.failed.get()
            && self.offset.borrow().is_some()
            && adjustment.value() + adjustment.page_size() + 300. >= adjustment.upper()
        {
            self.load(true);
        }
    }

    fn show_results_view(&self) {
        self.landing.set_visible(false);
        self.favorite_preview.set_visible(true);
        self.back.set_visible(false);
        self.filters.set_visible(false);
    }

    fn load(self: &Rc<Self>, append: bool) {
        if append && self.request.borrow().is_some() {
            return;
        }
        let offset = if append { self.offset.borrow().clone() } else { None };
        if append && offset.is_none() {
            return;
        }
        self.saved_view.set(false);
        // Search results use the grid, never the Favorites/Recent cards or their filters.
        self.show_results_view();
        if let Some(request) = self.request.take() {
            request.cancel();
        }
        self.failed.set(false);
        self.retry.set_visible(false);
        if !append {
            self.offset.replace(None);
            self.render(Vec::new(), false);
            self.scroll.vadjustment().set_value(0.);
        }
        self.status.set_label(if append {
            "Loading more GIFs…"
        } else if self.query.borrow().is_empty() {
            "Loading trending GIFs…"
        } else {
            "Searching GIFs…"
        });
        let request = crate::gifs::Request::new();
        let serial = self.request_serial.get().wrapping_add(1);
        self.request_serial.set(serial);
        self.request.replace(Some(request.clone()));
        let library = self.library.clone();
        let query = self.query.borrow().clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = library.search(query, offset.clone(), request).await;
            let Some(page) = weak
                .upgrade()
                .filter(|page| page.request_serial.get() == serial)
            else {
                return;
            };
            page.request.take();
            match result {
                Ok(result) => {
                    page.offset.replace(
                        result
                            .next
                            .filter(|next| offset.as_ref() != Some(next)),
                    );
                    page.status.set_label(
                        &if result.items.is_empty() && page.items.borrow().is_empty() {
                            "No GIFs found".to_owned()
                        } else if let Some(provider) = result.provider {
                            if result.stale {
                                format!("Offline · showing earlier {} results", provider.name())
                            } else {
                                format!("Powered by {}", provider.name())
                            }
                        } else {
                            "GIF search".to_owned()
                        },
                    );
                    page.render(result.items, append);
                    let weak = Rc::downgrade(&page);
                    glib::idle_add_local_once(move || {
                        if let Some(page) = weak.upgrade() {
                            page.maybe_load_more();
                        }
                    });
                }
                Err(error) => {
                    page.failed.set(true);
                    page.status.set_label(&error.to_string());
                    if matches!(
                        error,
                        crate::gifs::Error::KeyRequired | crate::gifs::Error::KeyRejected
                    ) {
                        page.add_key.set_visible(true);
                    } else {
                        page.retry.set_visible(true);
                    }
                }
            }
        });
    }

    fn render(self: &Rc<Self>, items: Vec<crate::gifs::GifItem>, append: bool) {
        if !append {
            self.items.borrow_mut().clear();
        }
        let mut current = self.items.borrow_mut();
        let mut ids: std::collections::HashSet<_> =
            current.iter().map(|item| item.id.clone()).collect();
        current.extend(items.into_iter().filter(|item| ids.insert(item.id.clone())));
        let ratios = current
            .iter()
            .map(|item| item.preview.width.max(1) as f64 / item.preview.height.max(1) as f64)
            .collect();
        drop(current);
        self.grid.set_items(ratios, append);
    }

    fn gif_tile(self: &Rc<Self>, item: crate::gifs::GifItem) -> gtk::Widget {
        let tile = gtk::Overlay::new();
        tile.add_css_class("gif-library-tile");
        let button = gtk::Button::builder().tooltip_text(&item.title).build();
        button.add_css_class("gif-library-item");
        button.add_css_class("loading");
        let spinner = gtk::Spinner::new();
        spinner.set_size_request(24, 24);
        spinner.set_halign(gtk::Align::Center);
        spinner.set_valign(gtk::Align::Center);
        spinner.start();
        button.set_child(Some(&spinner));
        tile.set_child(Some(&button));
        let star = crate::gif_star::Star::attach(&tile);
        star.set_eligible(true);
        star.set_saved(item.favorite);
        if self.saved_view.get()
            && item.favorite
            && self.mode.get() == GifMode::Favorites
            && self.query.borrow().is_empty()
        {
            tile.add_overlay(&self.category_menu(&item));
            if let Some(ui) = self.ui.upgrade() {
                let owner = self.library.account().to_string();
                let preview_key = favorite_order::gif_key(&owner, &item.id);
                let weak = Rc::downgrade(self);
                favorite_order::attach(
                    &ui,
                    &button,
                    &self.favorite_preview,
                    FavoriteKind::Gifs,
                    favorite_order::gif_key(&owner, &item.id),
                    move || {
                        weak.upgrade()
                            .map(|page| {
                                page.items
                                    .borrow()
                                    .iter()
                                    .filter(|item| item.favorite)
                                    .map(|item| favorite_order::gif_key(&owner, &item.id))
                                    .collect()
                            })
                            .unwrap_or_default()
                    },
                );
                self.favorite_preview.register(preview_key, &tile);
            }
        }
        let weak = Rc::downgrade(self);
        let preview_library = self.library.clone();
        let preview_item = item.clone();
        let button_weak = button.downgrade();
        let request = crate::gifs::Request::new();
        let cancelled = request.clone();
        button.connect_unmap(move |_| cancelled.cancel());
        glib::spawn_future_local(async move {
            let Ok(asset) = preview_library.preview(preview_item.clone(), request).await else {
                Self::preview_failed(&button_weak);
                return;
            };
            let (Some(path), Some(file)) = (asset.path.clone(), asset.attachment()) else {
                Self::preview_failed(&button_weak);
                return;
            };
            let play_path = path.clone();
            let play_file = file.clone();
            let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let cancel = gio::Cancellable::new();
            let worker_stopped = stopped.clone();
            let decoded = gio::spawn_blocking(move || {
                crate::image_loader::preview(&file, &path, 320, &cancel, &worker_stopped, true)
            })
            .await;
            let Ok(Ok(image)) = decoded else {
                Self::preview_failed(&button_weak);
                return;
            };
            if let (Some(page), Some(button)) = (weak.upgrade(), button_weak.upgrade()) {
                let picture = gtk::Picture::for_paintable(&image.texture);
                picture.set_content_fit(gtk::ContentFit::Cover);
                button.remove_css_class("loading");
                button.set_child(Some(&picture));
                let scroll = page.scroll.downgrade();
                crate::image_loader::play(
                    &picture,
                    play_path,
                    play_file,
                    320,
                    move |picture| {
                        scroll.upgrade().is_some_and(|scroll| {
                            picture.compute_bounds(&scroll).is_some_and(|bounds| {
                                bounds.y() + bounds.height() >= 0.
                                    && bounds.y() <= scroll.height() as f32
                            })
                        })
                    },
                    |picture, texture| picture.set_paintable(Some(&texture)),
                );
            }
        });
        let weak = Rc::downgrade(self);
        let favorite_item = item.clone();
        star.connect_requested(move |star, enabled| {
            let Some(page) = weak.upgrade() else { return };
            star.set_busy(true);
            let star = star.clone();
            let library = page.library.clone();
            let item = favorite_item.clone();
            let weak = Rc::downgrade(&page);
            glib::spawn_future_local(async move {
                let result = library
                    .set_favorite(item.clone(), enabled, crate::gifs::Request::new())
                    .await;
                star.set_busy(false);
                let Some(page) = weak.upgrade() else { return };
                match result {
                    Ok(_) => {
                        for entry in page
                            .items
                            .borrow_mut()
                            .iter_mut()
                            .filter(|entry| entry.id == item.id)
                        {
                            entry.favorite = enabled;
                        }
                    }
                    Err(error) => {
                        star.set_saved(!enabled);
                        page.status.set_label(&error.to_string());
                    }
                }
            });
        });
        let weak = Rc::downgrade(self);
        let library = self.library.clone();
        button.connect_clicked(move |_| {
            let Some(page) = weak.upgrade() else {
                return;
            };
            let Some(ui) = page.ui.upgrade() else { return };
            let peer = ui.state.borrow().current().jid.clone();
            let owner = ui.state.borrow().account.clone();
            let generation = ui.generation.get();
            // A GIF that lives on a provider's own host becomes its link, whether it came from a
            // search, Favorites or Recents: nothing is downloaded to send, and the chat shows the
            // same GIF preview as for any pasted link. A GIF from anywhere else (a chat server's
            // upload CDN, an imported file) stays as stored and is attached as a file.
            if let Some(link) = gif_link(&item) {
                (page.on_link)(link);
                page.status.set_label("Link added to the message");
                let (library, item) = (library.clone(), item.clone());
                glib::spawn_future_local(async move {
                    let _ = library.remember(item, crate::gifs::Request::new()).await;
                });
                return;
            }
            page.status.set_label("Preparing GIF…");
            let library = library.clone();
            let item = item.clone();
            let weak = Rc::downgrade(&page);
            glib::spawn_future_local(async move {
                let request = crate::gifs::Request::new();
                let asset = match library.original(item.clone(), request.clone()).await {
                    Ok(asset) => asset,
                    Err(error) => {
                        if let Some(page) = weak.upgrade() {
                            page.status.set_label(&error.to_string());
                        }
                        return;
                    }
                };
                let Some(path) = asset.path else {
                    return;
                };
                let _ = library.remember(item, crate::gifs::Request::new()).await;
                if let Some(page) = weak.upgrade() {
                    if page.ui.upgrade().is_some_and(|ui| {
                        ui.generation.get() == generation
                            && ui.state.borrow().account == owner
                            && ui.state.borrow().current().jid == peer
                    }) {
                        (page.on_send)(path);
                        page.status.set_label("Saved GIFs");
                    } else {
                        page.status
                            .set_label("Chat changed. Choose the GIF again to attach it here.");
                    }
                }
            });
        });
        tile.upcast()
    }

    fn preview_failed(button: &glib::WeakRef<gtk::Button>) {
        if let Some(button) = button.upgrade() {
            button.remove_css_class("loading");
            let image = gtk::Image::from_icon_name("image-missing-symbolic");
            image.set_pixel_size(24);
            button.set_child(Some(&image));
            button.set_tooltip_text(Some("Preview unavailable. Click to attach this GIF."));
        }
    }

    fn show_landing(self: &Rc<Self>, snapshot: &crate::gifs::Snapshot) {
        while let Some(child) = self.landing.first_child() {
            self.landing.remove(&child);
        }
        let favorites = snapshot.favorites.first().cloned();
        let recent = snapshot.recents.first().cloned();
        self.landing.append(&self.landing_card(
            "Favorites",
            "starred-symbolic",
            snapshot.favorites.len(),
            favorites,
            GifMode::Favorites,
        ));
        self.landing.append(&self.landing_card(
            "Recent",
            "document-open-recent-symbolic",
            snapshot.recents.len(),
            recent,
            GifMode::Recents,
        ));
    }

    fn landing_card(
        self: &Rc<Self>,
        title: &str,
        icon: &str,
        count: usize,
        cover: Option<crate::gifs::GifItem>,
        mode: GifMode,
    ) -> gtk::Button {
        let card = gtk::Button::new();
        card.add_css_class("gif-landing-card");
        card.add_css_class(if mode == GifMode::Favorites {
            "favorites"
        } else {
            "recent"
        });
        let overlay = gtk::Overlay::new();
        let picture = gtk::Picture::new();
        picture.set_content_fit(gtk::ContentFit::Cover);
        picture.set_can_shrink(true);
        overlay.set_child(Some(&picture));
        let label = gtk::Box::new(gtk::Orientation::Vertical, 2);
        label.set_halign(gtk::Align::Center);
        label.set_valign(gtk::Align::Center);
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        head.set_halign(gtk::Align::Center);
        head.append(&gtk::Image::from_icon_name(icon));
        let name = gtk::Label::new(Some(title));
        name.add_css_class("gif-landing-title");
        head.append(&name);
        label.append(&head);
        let sub = gtk::Label::new(Some(&match count {
            0 => "Nothing yet".to_owned(),
            1 => "1 GIF".to_owned(),
            n => format!("{n} GIFs"),
        }));
        sub.add_css_class("gif-landing-count");
        label.append(&sub);
        overlay.add_overlay(&label);
        card.set_child(Some(&overlay));
        let weak = Rc::downgrade(self);
        card.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.mode.set(mode);
                page.show_saved();
            }
        });
        if let Some(item) = cover {
            let library = self.library.clone();
            let request = crate::gifs::Request::new();
            let cancelled = request.clone();
            card.connect_unmap(move |_| cancelled.cancel());
            let picture = picture.downgrade();
            glib::spawn_future_local(async move {
                let Ok(asset) = library.preview(item, request).await else { return };
                let (Some(path), Some(file)) = (asset.path.clone(), asset.attachment()) else {
                    return;
                };
                let cancel = gio::Cancellable::new();
                let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let decoded = gio::spawn_blocking(move || {
                    crate::image_loader::preview(&file, &path, 320, &cancel, &stopped, true)
                })
                .await;
                if let (Ok(Ok(image)), Some(picture)) = (decoded, picture.upgrade()) {
                    picture.set_paintable(Some(&image.texture));
                }
            });
        }
        card
    }

    fn rebuild_filters(self: &Rc<Self>, favorites: &[crate::gifs::GifItem]) {
        while let Some(child) = self.filters.first_child() {
            self.filters.remove(&child);
        }
        self.filters.set_visible(!favorites.is_empty());
        if favorites.is_empty() {
            self.filter.replace(None);
            return;
        }
        let mut categories: Vec<String> = favorites
            .iter()
            .filter_map(|item| item.category.clone())
            .collect();
        categories.sort();
        categories.dedup();
        let suggestions: Vec<_> = crate::gif_providers::suggest_categories(favorites)
            .into_iter()
            .filter(|(tag, _)| !categories.contains(tag))
            .collect();
        let mut choices = vec![(None, "All".to_owned(), None)];
        choices.push((
            Some(GifFilter::Uncategorized),
            "Uncategorized".to_owned(),
            None,
        ));
        for name in categories {
            choices.push((Some(GifFilter::Category(name.clone())), name, None));
        }
        for (tag, count) in suggestions {
            choices.push((
                Some(GifFilter::Tag(tag.clone())),
                format!("#{tag}"),
                Some(format!("Suggested from tags · {count} GIFs")),
            ));
        }
        if !choices.iter().any(|(f, _, _)| *f == *self.filter.borrow()) {
            self.filter.replace(None);
        }
        let mut group: Option<gtk::ToggleButton> = None;
        for (filter, label, tip) in choices {
            let button = gtk::ToggleButton::with_label(&label);
            button.add_css_class("pill");
            button.set_tooltip_text(tip.as_deref());
            if let Some(group) = &group {
                button.set_group(Some(group));
            } else {
                group = Some(button.clone());
            }
            button.set_active(filter == *self.filter.borrow());
            let weak = Rc::downgrade(self);
            button.connect_toggled(move |button| {
                let Some(page) = weak.upgrade() else { return };
                if button.is_active() && *page.filter.borrow() != filter {
                    page.filter.replace(filter.clone());
                    if page.saved_view.get() {
                        page.show_saved();
                    }
                }
            });
            self.filters.append(&button);
        }
    }

    /// Popover on a favorite: pick an existing category, a tag suggestion, or type a new name.
    fn category_menu(self: &Rc<Self>, item: &crate::gifs::GifItem) -> gtk::MenuButton {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let mut names: Vec<String> = self
            .items
            .borrow()
            .iter()
            .filter(|other| other.favorite)
            .filter_map(|other| other.category.clone())
            .collect();
        names.sort();
        names.dedup();
        let suggested = crate::gif_providers::suggest_categories(
            &self.items.borrow().iter().filter(|i| i.favorite).cloned().collect::<Vec<_>>(),
        );
        for (tag, _) in suggested {
            if item.tags.contains(&tag) && !names.contains(&tag) {
                names.push(tag);
            }
        }
        let menu = gtk::MenuButton::builder()
            .icon_name("folder-symbolic")
            .tooltip_text("Move to category")
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .build();
        menu.add_css_class("flat");
        menu.add_css_class("gif-category");
        menu.set_margin_top(4);
        menu.set_margin_end(4);
        let popover = gtk::Popover::new();
        let apply = {
            let weak = Rc::downgrade(self);
            let item = item.clone();
            let popover = popover.downgrade();
            Rc::new(move |category: Option<String>| {
                if let Some(popover) = popover.upgrade() {
                    popover.popdown();
                }
                let Some(page) = weak.upgrade() else { return };
                let library = page.library.clone();
                let item = item.clone();
                glib::spawn_future_local(async move {
                    match library.set_category(&item, category).await {
                        Ok(_) => page.show_saved(),
                        Err(error) => page.status.set_label(&error.to_string()),
                    }
                });
            })
        };
        let none = gtk::Button::with_label("Uncategorized");
        none.add_css_class("flat");
        let a = apply.clone();
        none.connect_clicked(move |_| a(None));
        list.append(&none);
        for name in names {
            let button = gtk::Button::with_label(&name);
            button.add_css_class("flat");
            let a = apply.clone();
            button.connect_clicked(move |_| a(Some(name.clone())));
            list.append(&button);
        }
        let entry = gtk::Entry::builder()
            .placeholder_text("New category")
            .max_length(32)
            .build();
        let a = apply.clone();
        entry.connect_activate(move |entry| {
            let text = entry.text().to_string();
            if crate::gif_providers::clean_category(&text).is_some() {
                a(Some(text));
            }
        });
        list.append(&entry);
        popover.set_child(Some(&list));
        menu.set_popover(Some(&popover));
        menu
    }

    fn sort_saved_favorites(&self, items: &mut [crate::gifs::GifItem]) {
        if let Some(ui) = self.ui.upgrade() {
            if let Some(order) = ui.favorite_orders.borrow().get(&FavoriteKind::Gifs) {
                order.sort(items, |item| {
                    favorite_order::gif_key(self.library.account(), &item.id)
                });
            }
        }
    }

    fn refresh_saved_order(self: &Rc<Self>) {
        if !self.saved_view.get() {
            return;
        }
        let old = self.items.borrow().clone();
        let (mut favorites, recent): (Vec<_>, Vec<_>) =
            old.iter().cloned().partition(|item| item.favorite);
        self.sort_saved_favorites(&mut favorites);
        favorites.extend(recent);
        let old_index_for_new: Vec<_> = favorites
            .iter()
            .filter_map(|item| old.iter().position(|old| old.id == item.id))
            .collect();
        let ratios = favorites
            .iter()
            .map(|item| item.preview.width.max(1) as f64 / item.preview.height.max(1) as f64)
            .collect();
        if self.grid.reorder_items(ratios, &old_index_for_new) {
            self.items.replace(favorites);
        }
    }
    pub(crate) fn settings(self: &Rc<Self>, parent: &impl IsA<gtk::Widget>) {
        use crate::gif_providers::Provider;
        let names: Vec<_> = Provider::ALL.iter().map(|p| p.name()).collect();
        let chooser = adw::ComboRow::builder()
            .title("Provider")
            .model(&gtk::StringList::new(&names))
            .build();
        let entry = adw::PasswordEntryRow::builder().build();
        let link = gtk::LinkButton::builder()
            .halign(gtk::Align::Start)
            .build();
        let selected = {
            let chooser = chooser.clone();
            move || {
                Provider::ALL
                    .get(chooser.selected() as usize)
                    .copied()
                    .unwrap_or(Provider::Giphy)
            }
        };
        let describe = {
            let (entry, link, selected) = (entry.clone(), link.clone(), selected.clone());
            move || {
                let provider = selected();
                entry.set_title(&format!("{} API key", provider.name()));
                entry.set_text("");
                link.set_uri(provider.key_url());
                link.set_label(&format!("Get a {} API key", provider.name()));
            }
        };
        describe();
        chooser.connect_selected_notify({
            let describe = describe.clone();
            move |_| describe()
        });
        let group = adw::PreferencesGroup::builder()
            .description("Searches and previews connect directly to the chosen provider. Each key is stored in the system keyring for this account; saved GIFs remain available offline. Saving a key makes that provider the one used for search.")
            .build();
        group.add(&chooser);
        group.add(&entry);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.set_margin_top(12);
        body.set_margin_bottom(18);
        body.set_margin_start(18);
        body.set_margin_end(18);
        body.append(&group);
        body.append(&link);
        let remove_button = gtk::Button::with_label("Remove Key");
        remove_button.add_css_class("destructive-action");
        let save_button = gtk::Button::with_label("Save");
        save_button.add_css_class("suggested-action");
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_halign(gtk::Align::End);
        buttons.append(&remove_button);
        buttons.append(&save_button);
        body.append(&buttons);
        let header = adw::HeaderBar::new();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&body));
        // A wide dialog: AdwAlertDialog caps its width, so this is a regular dialog.
        let dialog = adw::Dialog::builder()
            .title("GIF Search")
            .content_width(520)
            .child(&view)
            .build();
        // Start on the provider currently used for search.
        let library = self.library.clone();
        let chooser_weak = chooser.downgrade();
        glib::spawn_future_local(async move {
            if let (Ok(Some(active)), Some(chooser)) =
                (library.active_provider().await, chooser_weak.upgrade())
                && let Some(index) = Provider::ALL.iter().position(|p| *p == active)
            {
                chooser.set_selected(index as u32);
            }
        });
        let apply = {
            let weak = Rc::downgrade(self);
            let dialog = dialog.downgrade();
            Rc::new(move |remove: bool| {
                let Some(page) = weak.upgrade() else {
                    return;
                };
                let library = page.library.clone();
                let value = zeroize::Zeroizing::new(entry.text().trim().to_string());
                let provider = selected();
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
                page.status.set_label(if remove {
                    "Removing GIF search key…"
                } else {
                    "Saving GIF search key…"
                });
                page.add_key.set_sensitive(false);
                glib::spawn_future_local(async move {
                    let result = if remove {
                        library.remove_key(provider).await
                    } else {
                        library.save_key(provider, value).await
                    };
                    page.add_key.set_sensitive(true);
                    match result {
                        Ok(()) => {
                            let has_key = library.configured().await.unwrap_or(false);
                            page.configured.set(has_key);
                            page.add_key.set_visible(!has_key);
                            if has_key && !remove {
                                page.load(false);
                            } else {
                                page.show_saved();
                            }
                        }
                        Err(error) => page.status.set_label(&error.to_string()),
                    }
                });
            })
        };
        let a = apply.clone();
        save_button.connect_clicked(move |_| a(false));
        remove_button.connect_clicked(move |_| apply(true));
        dialog.set_default_widget(Some(&save_button));
        dialog.present(Some(parent));
    }
}

impl Drop for GifLibraryPage {
    fn drop(&mut self) {
        if let Some(request) = self.request.borrow_mut().take() {
            request.cancel();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PackLibraryAction {
    ImportXmsp,
    ImportTelegram,
    Create,
    Manage,
    Edit,
}

#[derive(Clone, Debug)]
pub(crate) enum PackSelection {
    Sticker(Asset),
    CustomEmoji { item_id: i64, fallback: String },
}

#[derive(Clone)]
enum PickerRow {
    Heading(i64, String),
    Empty(String),
    Emoji(Vec<crate::emoji_completion::EmojiEntry>),
    Pack(Vec<crate::packs::Item>),
    Favorites(Vec<FavoriteEntry>),
    Recent(Vec<FavoriteEntry>),
}

#[derive(Clone)]
enum FavoriteEntry {
    Emoji(crate::emoji_completion::EmojiEntry),
    Pack(crate::packs::Item),
}
impl FavoriteEntry {
    fn key(&self, owner: &str) -> String {
        match self {
            Self::Emoji(entry) => favorite_order::emoji_key(&entry.text),
            Self::Pack(item) => favorite_order::pack_key(owner, item.id),
        }
    }
}

struct PackPreviewCell {
    button: glib::WeakRef<gtk::Button>,
    picture: gtk::Picture,
    spinner: gtk::Spinner,
    item_id: i64,
    skip_activation: Rc<Cell<bool>>,
}

fn pack_selector_button(icon: &str, title: &str) -> gtk::ToggleButton {
    let picture = crate::emoji_picker_ui::mobile_emoji_icon(icon, 24);
    picture.add_css_class("emoji-category-icon");
    let button = gtk::ToggleButton::builder()
        .child(&picture)
        .tooltip_text(title)
        .valign(gtk::Align::Center)
        .build();
    button.set_size_request(30, 30);
    button.update_property(&[gtk::accessible::Property::Label(title)]);
    button
}

/// Native pack-backed sticker/custom-emoji page. The controller owns no
/// fixtures: every visible item comes from the account's pack snapshot.
pub(crate) struct PackLibraryPage {
    pub(crate) root: gtk::Box,
    library: Library,
    kind: Kind,
    status: gtk::Label,
    progress: gtk::ProgressBar,
    cancel: gtk::Button,
    selector: gtk::Box,
    group_anchor: Option<gtk::ToggleButton>,
    external_selector: bool,
    model: gio::ListStore,
    list: gtk::ListView,
    scroll: gtk::ScrolledWindow,
    favorite_preview: favorite_order::Preview,
    ui: std::rc::Weak<Ui>,
    query: RefCell<String>,
    anchors: RefCell<std::collections::HashMap<i64, u32>>,
    section_scroll: Rc<crate::emoji_picker_ui::SectionScroll>,
    section_buttons: RefCell<std::collections::HashMap<i64, gtk::ToggleButton>>,
    favorites: RefCell<std::collections::HashSet<i64>>,
    favorite_keys: RefCell<Vec<String>>,
    preview_active: Cell<usize>,
    preview_epoch: Cell<u64>,
    preview_queue: RefCell<Vec<PackPreviewCell>>,
    hovered_video: Cell<Option<i64>>,
    pending_items: RefCell<std::collections::HashSet<i64>>,
    video_preview: RefCell<Option<(glib::WeakRef<gtk::Picture>, gtk::gdk::Texture, Rc<crate::video_ui::Playback>)>>,
    selected: RefCell<Option<i64>>,
    sections: RefCell<Vec<(i64, String, Vec<crate::packs::Item>)>>,
    job: RefCell<Option<Job>>,
    on_select: Box<dyn Fn(PackSelection)>,
    on_view: Box<dyn Fn(i64)>,
    on_manage: Box<dyn Fn(&Rc<PackLibraryPage>, PackLibraryAction, Option<i64>)>,
}

impl PackLibraryPage {
    pub(crate) fn new(
        library: Library,
        kind: Kind,
        ui: std::rc::Weak<Ui>,
        selector_hosts: Option<(gtk::Box, gtk::Box, gtk::ToggleButton)>,
        on_select: impl Fn(PackSelection) + 'static,
        on_view: impl Fn(i64) + 'static,
        on_manage: impl Fn(&Rc<PackLibraryPage>, PackLibraryAction, Option<i64>) + 'static,
    ) -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.add_css_class("pack-library-page");
        root.set_vexpand(true);
        let external_selector = selector_hosts.is_some();
        if !external_selector {
            root.add_css_class("sticker-sidebar");
        }
        let (selector, settings, group_anchor) = if let Some(hosts) = selector_hosts {
            (hosts.0, hosts.1, Some(hosts.2))
        } else {
            let bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
            bar.add_css_class("pack-selector");
            bar.set_vexpand(false);
            bar.set_valign(gtk::Align::Start);
            let selector = gtk::Box::new(gtk::Orientation::Horizontal, 2);
            selector.add_css_class("emoji-category-bar");
            let settings = gtk::Box::new(gtk::Orientation::Horizontal, 2);
            let selector_scroll = crate::widgets::horizontal_strip(&selector);
            selector_scroll.set_hexpand(true);
            selector_scroll.set_vexpand(false);
            selector_scroll.set_valign(gtk::Align::Start);
            bar.append(&selector_scroll);
            bar.append(&settings);
            root.append(&bar);
            (selector, settings, None)
        };
        while let Some(child) = selector.first_child() {
            selector.remove(&child);
        }
        while let Some(child) = settings.first_child() {
            settings.remove(&child);
        }
        let import = gtk::Button::builder().label("Import XMSP Pack…").build();
        let telegram = gtk::Button::builder()
            .label("Connect Telegram Pack…")
            .build();
        let create = gtk::Button::builder()
            .label(match kind {
                Kind::Stickers => "Create sticker pack",
                Kind::Emoji => "Create custom emoji pack",
            })
            .build();
        let manage = gtk::Button::builder().label("Manage Packs…").build();
        let menu = gtk::Box::new(gtk::Orientation::Vertical, 2);
        menu.add_css_class("message-menu-panel");
        for button in [&import, &telegram, &create, &manage] {
            crate::widgets::style_context_button(button);
            button.add_css_class("picker-menu-row");
            menu.append(button);
        }
        let popover = gtk::Popover::builder()
            .has_arrow(false)
            .child(&menu)
            .build();
        popover.add_css_class("message-menu");
        for button in [&import, &telegram, &create, &manage] {
            let popup = popover.downgrade();
            button.connect_clicked(move |_| {
                if let Some(popup) = popup.upgrade() {
                    popup.popdown();
                }
            });
        }
        let settings_icon =
            crate::emoji_picker_ui::mobile_emoji_icon("smiles_tab_settings.webp", 24);
        settings_icon.add_css_class("emoji-category-icon");
        let gear = gtk::MenuButton::builder()
            .child(&settings_icon)
            .tooltip_text("Pack settings")
            .popover(&popover)
            .build();
        gear.add_css_class("flat");
        gear.add_css_class("picker-settings");
        gear.set_valign(gtk::Align::Center);
        settings.append(&gear);

        let status = gtk::Label::builder()
            .label("Loading packs…")
            .wrap(true)
            .xalign(0.)
            .build();
        status.add_css_class("dim-label");
        root.append(&status);
        let progress_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        progress_row.add_css_class("pack-library-progress");
        let progress = gtk::ProgressBar::new();
        progress.set_hexpand(true);
        progress_row.append(&progress);
        let cancel = gtk::Button::builder()
            .icon_name("process-stop-symbolic")
            .tooltip_text("Cancel operation")
            .build();
        cancel.add_css_class("flat");
        progress_row.append(&cancel);
        progress_row.set_visible(false);
        root.append(&progress_row);
        let model = gio::ListStore::new::<glib::BoxedAnyObject>();
        let factory = gtk::SignalListItemFactory::new();
        let list = gtk::ListView::new(
            Some(gtk::NoSelection::new(Some(model.clone()))),
            Some(factory.clone()),
        );
        list.add_css_class("picker-section-list");
        let scroll = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .build();
        let favorite_preview = favorite_order::Preview::new(&scroll);
        root.append(&favorite_preview);
        let section_scroll = crate::emoji_picker_ui::SectionScroll::new(&list, &scroll);
        let page = Rc::new(Self {
            root,
            library,
            kind,
            status,
            progress,
            cancel: cancel.clone(),
            selector,
            group_anchor,
            external_selector,
            model,
            list,
            scroll: scroll.clone(),
            favorite_preview,
            ui,
            query: RefCell::new(String::new()),
            anchors: RefCell::new(Default::default()),
            section_scroll,
            section_buttons: RefCell::new(Default::default()),
            favorites: RefCell::new(std::collections::HashSet::new()),
            favorite_keys: RefCell::new(Vec::new()),
            preview_active: Cell::new(0),
            preview_epoch: Cell::new(0),
            preview_queue: RefCell::new(Vec::new()),
            hovered_video: Cell::new(None),
            pending_items: RefCell::new(Default::default()),
            video_preview: RefCell::new(None),
            selected: RefCell::new(None),
            sections: RefCell::new(Default::default()),
            job: RefCell::new(None),
            on_select: Box::new(on_select),
            on_view: Box::new(on_view),
            on_manage: Box::new(on_manage),
        });
        {
            let weak = Rc::downgrade(&page);
            factory.connect_bind(move |_, item| {
                let Some(page) = weak.upgrade() else { return };
                let item = item.downcast_ref::<gtk::ListItem>().unwrap();
                let Some(data) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
                    return;
                };
                let child = page.row_widget(&data.borrow::<PickerRow>());
                item.set_child(Some(&child));
                page.section_scroll.bind(item);
            });
            let weak = Rc::downgrade(&page);
            factory.connect_unbind(move |_, item| {
                let item = item.downcast_ref::<gtk::ListItem>().unwrap();
                if let Some(page) = weak.upgrade() {
                    page.section_scroll.unbind(item);
                }
                item.set_child(gtk::Widget::NONE);
            });
            let weak = Rc::downgrade(&page);
            page.section_scroll.watch(move |position| {
                if let Some(page) = weak.upgrade() {
                    let id = page
                        .anchors
                        .borrow()
                        .iter()
                        .filter(|(_, start)| **start <= position)
                        .max_by_key(|(_, start)| **start)
                        .map(|(id, _)| *id);
                    if let Some(id) = id
                        && *page.selected.borrow() != Some(id)
                    {
                        page.selected.replace(Some(id));
                        if let Some(button) = page.section_buttons.borrow().get(&id) {
                            button.set_active(true);
                        }
                        (page.on_view)(id);
                    }
                }
            });
            let weak = Rc::downgrade(&page);
            scroll.vadjustment().connect_value_changed(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.stop_video_preview();
                    page.pump_pack_previews();
                }
            });
            let weak = Rc::downgrade(&page);
            scroll.vadjustment().connect_changed(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.pump_pack_previews();
                }
            });
        }
        {
            let weak = Rc::downgrade(&page);
            import.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    (page.on_manage)(&page, PackLibraryAction::ImportXmsp, None);
                }
            });
        }
        {
            let weak = Rc::downgrade(&page);
            telegram.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    (page.on_manage)(&page, PackLibraryAction::ImportTelegram, None);
                }
            });
        }
        {
            let weak = Rc::downgrade(&page);
            create.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    (page.on_manage)(&page, PackLibraryAction::Create, None);
                }
            });
        }
        {
            let weak = Rc::downgrade(&page);
            cancel.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade()
                    && let Some(job) = page.job.borrow().as_ref()
                {
                    job.cancel();
                }
            });
        }
        {
            let weak = Rc::downgrade(&page);
            manage.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    (page.on_manage)(&page, PackLibraryAction::Manage, *page.selected.borrow());
                }
            });
        }
        page.refresh();
        page
    }

    pub(crate) fn track_job(self: &Rc<Self>, job: Job) {
        self.job.replace(Some(job));
        let Some(progress_row) = self.progress.parent() else {
            return;
        };
        progress_row.set_visible(true);
        self.cancel.set_sensitive(true);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
            let Some(page) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let Some(job) = page.job.borrow().as_ref().cloned() else {
                return glib::ControlFlow::Break;
            };
            let state = job.progress();
            page.status.set_label(&state.stage);
            page.status.set_visible(true);
            if state.total > 0 {
                page.progress
                    .set_fraction((state.current as f64 / state.total as f64).clamp(0., 1.));
            } else {
                page.progress.pulse();
            }
            if state.active {
                glib::ControlFlow::Continue
            } else {
                page.cancel.set_sensitive(false);
                if let Some(error) = state.error {
                    page.status.set_label(&error);
                } else {
                    page.refresh();
                }
                page.job.take();
                glib::ControlFlow::Break
            }
        });
    }

    pub(crate) fn refresh(self: &Rc<Self>) {
        self.status.set_label("Loading packs…");
        self.status.set_visible(true);
        let library = self.library.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = library.snapshot().await;
            let Some(page) = weak
                .upgrade()
                .filter(|page| page.library.account() == library.account())
            else {
                return;
            };
            match result {
                Ok(snapshot) => page.show_snapshot(snapshot),
                Err(error) => {
                    page.status.set_label(&error.to_string());
                    page.status.set_visible(true);
                }
            }
        });
    }

    fn show_snapshot(self: &Rc<Self>, snapshot: Snapshot) {
        self.pending_items.replace(snapshot.packs.iter().filter(|p|p.sync_pending).flat_map(|p|p.items.iter().map(|i|i.id)).collect());
        self.section_buttons.borrow_mut().clear();
        while let Some(child) = self.selector.first_child() {
            self.selector.remove(&child);
        }
        let packs = snapshot
            .packs
            .into_iter()
            .filter(|pack| pack.kind == self.kind && pack.installed)
            .collect::<Vec<_>>();
        let all_items = packs
            .iter()
            .flat_map(|pack| pack.items.iter().cloned())
            .map(|item| (item.id, item))
            .collect::<std::collections::HashMap<_, _>>();
        self.favorites
            .replace(snapshot.favorites.iter().copied().collect());
        let sections = [
            (
                -1,
                "Favorites",
                snapshot
                    .favorites
                    .iter()
                    .filter_map(|id| all_items.get(id).cloned())
                    .collect::<Vec<_>>(),
            ),
            (
                -2,
                "Recent",
                snapshot
                    .recent
                    .iter()
                    .filter_map(|id| all_items.get(id).cloned())
                    .collect::<Vec<_>>(),
            ),
        ]
        .into_iter()
        .collect::<Vec<_>>();
        self.sections.replace(
            sections
                .iter()
                .map(|(id, title, items)| (*id, title.to_string(), items.clone()))
                .chain(
                    packs
                        .iter()
                        .map(|pack| (pack.id, pack.name.clone(), pack.items.clone())),
                )
                .collect(),
        );
        let selected = (*self.selected.borrow())
            .filter(|id| {
                packs.iter().any(|pack| pack.id == *id)
                    || sections.iter().any(|(section, _, _)| section == id)
            })
            .unwrap_or(-1);
        self.selected.replace(Some(selected));
        let mut group = self.group_anchor.clone();
        if !self.external_selector {
            for (id, title, _items) in &sections {
                let icon = if *id == -1 {
                    "emoji_tabs_faves.webp"
                } else {
                    "msg_emoji_recent.webp"
                };
                let button = pack_selector_button(icon, title);
                button.add_css_class("flat");
                button.add_css_class("pack-selector-item");
                if let Some(first) = &group {
                    button.set_group(Some(first));
                } else {
                    group = Some(button.clone());
                }
                button.set_active(*id == selected);
                let weak = Rc::downgrade(self);
                let id = *id;
                button.connect_clicked(move |button| {
                    button.set_active(true);
                    if let Some(page) = weak.upgrade() {
                        page.selected.replace(Some(id));
                        page.show_section(id);
                        (page.on_view)(id);
                    }
                });
                self.section_buttons.borrow_mut().insert(id, button.clone());
                self.selector.append(&button);
            }
        }
        for pack in &packs {
            let button = gtk::ToggleButton::builder()
                .tooltip_text(&pack.name)
                .build();
            button.add_css_class("flat");
            button.add_css_class("pack-selector-item");
            button.set_valign(gtk::Align::Center);
            button.set_size_request(30, 30);
            if let Some(first) = &group {
                button.set_group(Some(first));
            } else {
                group = Some(button.clone());
            }
            button.set_active(pack.id == selected);
            self.attach_pack_drag(&button, pack.id);
            let weak = Rc::downgrade(self);
            let preview = button.downgrade();
            let library = self.library.clone();
            if pack.sync_pending {
                let downloading=gtk::Spinner::new();downloading.start();downloading.set_size_request(22,22);button.set_child(Some(&downloading));button.set_tooltip_text(Some(&format!("{} · Downloading…",pack.name)));
            } else if let Some(item) = pack.items.first() {
                let item = item.id;
                let icon_page=weak.clone();
                glib::spawn_future_local(async move {
                    let Ok((asset, verified)) = library.verified_asset(item, Job::new()).await
                    else {
                        return;
                    };
                    let Some(button) = preview.upgrade() else {
                        return;
                    };
                    let picture = gtk::Picture::new();
                    picture.set_size_request(24, 24);
                    picture.set_can_shrink(true);
                    picture.set_content_fit(gtk::ContentFit::Contain);
                    // Source media dimensions must not size the pack category strip.
                    let icon_size = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                    icon_size.set_size_request(24, 24);
                    let overlay = gtk::Overlay::builder().child(&icon_size).build();
                    overlay.add_overlay(&picture);
                    let spinner = gtk::Spinner::new();
                    spinner.start();
                    overlay.add_overlay(&spinner);
                    button.set_child(Some(&overlay));
                    let Some(page) = icon_page.upgrade() else { return; };
                    let viewport = page.selector.ancestor(gtk::ScrolledWindow::static_type())
                        .and_downcast::<gtk::ScrolledWindow>()
                        .unwrap_or_else(|| page.scroll.clone());
                    let mime = asset.item.mime.clone();
                    let library = page.library.clone();
                    if mime == "application/x-tgsticker" {
                        drop(verified);
                        install_lottie_reopenable(&picture, &spinner, &viewport,
                            move || library.reopen_preview(&asset));
                    } else if mime.starts_with("image/") {
                        drop(verified);
                        let visible = viewport.downgrade();
                        let busy = spinner.downgrade();
                        crate::image_loader::play_input(&picture, 32,
                            move |p| lottie_visible(p, &visible),
                            move |p, texture| {
                                p.set_paintable(Some(&texture));
                                if let Some(s) = busy.upgrade() { s.stop(); s.set_visible(false); }
                            }, true, move || library.reopen_preview(&asset));
                    } else if mime == "video/webm"
                        && gio::spawn_blocking(crate::video_ui::initialize).await.unwrap_or(false)
                    {
                        if let Some(player) = crate::video_ui::Playback::new(verified) {
                            picture.set_paintable(Some(&player.media));
                            spinner.stop();
                            spinner.set_visible(false);
                            let visible = viewport.downgrade();
                            let playing = Rc::new(Cell::new(false));
                            let state = playing.clone();
                            let keep = player.clone();
                            picture.connect_unmap(move |_| {
                                keep.media.pause();
                                state.set(false);
                            });
                            picture.add_tick_callback(move |p, _| {
                                let active = lottie_visible(p, &visible);
                                if playing.replace(active) != active {
                                    if active { player.media.play(); } else { player.media.pause(); }
                                }
                                glib::ControlFlow::Continue
                            });
                        }
                    }
                });
            }
            self.section_buttons
                .borrow_mut()
                .insert(pack.id, button.clone());
            let pack = pack.clone();
            button.connect_clicked(move |button| {
                button.set_active(true);
                if let Some(page) = weak.upgrade() {
                    page.selected.replace(Some(pack.id));
                    page.show_pack(Some(&pack));
                    (page.on_view)(pack.id);
                }
            });
            self.selector.append(&button);
        }
        if selected >= 0 {
            self.selected.replace(Some(selected));
        }
        self.rebuild_rows();
    }

    fn show_pack(self: &Rc<Self>, pack: Option<&Pack>) {
        if let Some(pack) = pack {
            self.show_section(pack.id);
        }
    }

    pub(crate) fn show_section(self: &Rc<Self>, id: i64) {
        self.selected.replace(Some(id));
        if let Some(position) = self.anchors.borrow().get(&id).copied() {
            self.section_scroll.jump(position);
        }
    }

    pub(crate) fn search(self: &Rc<Self>, query: &str) {
        self.query.replace(query.to_owned());
        self.rebuild_rows();
    }

    pub(crate) fn rebuild_rows(self: &Rc<Self>) {
        self.stop_video_preview();
        self.preview_epoch
            .set(self.preview_epoch.get().wrapping_add(1));
        self.preview_queue.borrow_mut().clear();
        let mut rows = Vec::new();
        self.anchors.borrow_mut().clear();
        self.favorite_keys.borrow_mut().clear();
        self.status.set_visible(false);
        let query = self.query.borrow().trim().to_lowercase();
        let ui = self.ui.upgrade();
        let preferences = ui
            .as_ref()
            .and_then(|ui| ui.store.emoji_preferences().ok())
            .unwrap_or_default();
        let sections = self.sections.borrow().clone();
        for (id, title, items) in sections {
            if !query.is_empty() && id < 0 {
                continue;
            }
            let items: Vec<_> = items
                .into_iter()
                .filter(|item| {
                    query.is_empty()
                        || item.name.to_lowercase().contains(&query)
                        || item.emoji.contains(&query)
                        || title.to_lowercase().contains(&query)
                })
                .collect();
            let builtin: Vec<_> = if self.kind == Kind::Emoji && query.is_empty() && id < 0 {
                let saved = if id == -1 {
                    &preferences.favorites
                } else {
                    &preferences.recent
                };
                saved
                    .iter()
                    .filter_map(|emoji| crate::emoji_completion::catalog_entry(emoji).cloned())
                    .collect()
            } else {
                Vec::new()
            };
            if !query.is_empty() && items.is_empty() {
                continue;
            }
            self.push_heading(&mut rows, id, &title);
            if query.is_empty() && matches!(id,-1|-2) && self.section_collapsed(id) { continue; }
            if id == -1 {
                let owner = self.library.account();
                let mut entries: Vec<_> = builtin
                    .into_iter()
                    .map(FavoriteEntry::Emoji)
                    .chain(items.into_iter().map(FavoriteEntry::Pack))
                    .collect();
                let category = if self.kind == Kind::Emoji {
                    FavoriteKind::Emoji
                } else {
                    FavoriteKind::Stickers
                };
                if let Some(ui) = ui.as_ref() {
                    if let Some(order) = ui.favorite_orders.borrow().get(&category) {
                        order.sort(&mut entries, |entry| entry.key(owner));
                    }
                }
                self.favorite_keys
                    .replace(entries.iter().map(|entry| entry.key(owner)).collect());
                for row in entries.chunks(if self.kind == Kind::Emoji { 8 } else { 4 }) {
                    Self::push_row(&mut rows, PickerRow::Favorites(row.to_vec()));
                }
                if entries.is_empty() {
                    Self::push_row(&mut rows, PickerRow::Empty("No favorites yet".into()));
                }
                continue;
            }
            if id == -2 && self.kind==Kind::Emoji {
                let owner=self.library.account();let mut entries=builtin.into_iter().map(FavoriteEntry::Emoji).chain(items.into_iter().map(FavoriteEntry::Pack)).collect::<Vec<_>>();
                let saved=ui.as_ref().map(|ui|ui.store.pref("picker:recent:emoji","[]")).unwrap_or_else(||"[]".into());let order:Vec<String>=serde_json::from_str(&saved).unwrap_or_default();entries.sort_by_key(|entry|order.iter().position(|key|key==&entry.key(owner)).unwrap_or(usize::MAX));
                for row in entries.chunks(8){Self::push_row(&mut rows,PickerRow::Recent(row.to_vec()));}
                if entries.is_empty(){Self::push_row(&mut rows,PickerRow::Empty("No recent yet".into()));}continue;
            }
            for row in builtin.chunks(8) {
                Self::push_row(&mut rows, PickerRow::Emoji(row.to_vec()));
            }
            for row in items.chunks(if self.kind == Kind::Emoji { 8 } else { 4 }) {
                Self::push_row(&mut rows, PickerRow::Pack(row.to_vec()));
            }
            if rows.len() == self.anchors.borrow()[&id] as usize + 1 {
                Self::push_row(
                    &mut rows,
                    PickerRow::Empty(format!("No {} yet", title.to_lowercase())),
                );
            }
        }
        if self.kind == Kind::Emoji {
            let entries = if query.is_empty() {
                crate::emoji_completion::catalog().to_vec()
            } else {
                crate::emoji_completion::search(&query)
            };
            for (id, title, groups) in crate::emoji_picker_ui::builtin_categories() {
                let entries: Vec<_> = entries
                    .iter()
                    .filter(|entry| groups.contains(&entry.group))
                    .cloned()
                    .collect();
                if entries.is_empty() {
                    continue;
                }
                self.push_heading(&mut rows, id, title);
                for row in entries.chunks(8) {
                    Self::push_row(&mut rows, PickerRow::Emoji(row.to_vec()));
                }
            }
        }
        if rows.is_empty() {
            Self::push_row(&mut rows, PickerRow::Empty("No matches".into()));
        }
        self.model.splice(0, self.model.n_items(), &rows);
    }

    fn attach_pack_drag(self: &Rc<Self>, button: &gtk::ToggleButton, id: i64) {
        let source = gtk::DragSource::builder().actions(gtk::gdk::DragAction::MOVE).build();
        source.connect_prepare(move |_, _, _| {Some(gtk::gdk::ContentProvider::for_value(&id.to_string().to_value()))});
        source.connect_drag_begin(|source,_|source.set_icon(Some(&gtk::WidgetPaintable::new(gtk::Widget::NONE)),0,0));
        button.add_controller(source);
        let target = gtk::DropTarget::new(String::static_type(), gtk::gdk::DragAction::MOVE);
        target.set_preload(true);
        target.connect_enter(|_, _, _| gtk::gdk::DragAction::MOVE);
        let hovered = Rc::new(Cell::new(None));
        let hover = hovered.clone();
        let weak = Rc::downgrade(self);
        target.connect_motion(move |target, _, _| {
            let Some(page) = weak.upgrade() else { return gtk::gdk::DragAction::empty(); };
            if let Some(from) = target.value().and_then(|v| v.get::<String>().ok()).and_then(|v|v.parse::<i64>().ok()) {
                if hover.replace(Some(from)) != Some(from) { page.move_pack_tab(from, id); }
            }
            gtk::gdk::DragAction::MOVE
        });
        let weak = Rc::downgrade(self);
        target.connect_drop(move |_, value, _, _| {
            let (Some(page), Some(from)) = (weak.upgrade(), value.get::<String>().ok().and_then(|v|v.parse::<i64>().ok())) else { return false; };
            if hovered.get() != Some(from) {page.move_pack_tab(from, id);}
            page.save_pack_bar_order();
            true
        });
        button.add_controller(target);
        button.update_property(&[gtk::accessible::Property::Description("Drag or use Alt+Left and Alt+Right to reorder packs")]);
        let keys=gtk::EventControllerKey::new();let weak=Rc::downgrade(self);let source=button.downgrade();keys.connect_key_pressed(move|_,key,_,modifiers|{
            if !modifiers.contains(gtk::gdk::ModifierType::ALT_MASK)||!matches!(key,gtk::gdk::Key::Left|gtk::gdk::Key::Right){return glib::Propagation::Proceed;}
            let(Some(page),Some(source))=(weak.upgrade(),source.upgrade())else{return glib::Propagation::Proceed;};let mut ordered=Vec::new();let buttons=page.section_buttons.borrow();let mut child=page.selector.first_child();while let Some(widget)=child{child=widget.next_sibling();if buttons.iter().any(|(id,b)|*id>=0&&b.upcast_ref::<gtk::Widget>()==&widget){ordered.push(widget);}}drop(buttons);
            let Some(from)=ordered.iter().position(|w|w==source.upcast_ref::<gtk::Widget>())else{return glib::Propagation::Proceed;};let to=if key==gtk::gdk::Key::Left{from.checked_sub(1)}else{from.checked_add(1).filter(|to|*to<ordered.len())};if let Some(to)=to{if from<to{page.selector.reorder_child_after(&source,Some(&ordered[to]));}else{page.selector.reorder_child_after(&source,ordered[to].prev_sibling().as_ref());}page.save_pack_bar_order();}glib::Propagation::Stop
        });button.add_controller(keys);
    }
    fn move_pack_tab(&self, from: i64, to: i64) {
        if from == to { return; }
        let buttons = self.section_buttons.borrow();
        let (Some(source), Some(target)) = (buttons.get(&from), buttons.get(&to)) else { return; };
        let mut order = Vec::new(); let mut child = self.selector.first_child();
        while let Some(widget) = child { child = widget.next_sibling(); order.push(widget); }
        let (Some(from), Some(to)) = (order.iter().position(|w| w == source.upcast_ref::<gtk::Widget>()), order.iter().position(|w| w == target.upcast_ref::<gtk::Widget>())) else { return; };
        if from < to { self.selector.reorder_child_after(source, Some(target)); }
        else { self.selector.reorder_child_after(source, target.prev_sibling().as_ref()); }
    }
    fn save_pack_bar_order(self:&Rc<Self>){
        let page=self.clone();
let mut ids=Vec::new();let buttons=page.section_buttons.borrow();let mut child=page.selector.first_child();while let Some(widget)=child{child=widget.next_sibling();if let Some((id,_))=buttons.iter().find(|(id,b)|**id>=0&&b.upcast_ref::<gtk::Widget>()==&widget){ids.push(*id);}}drop(buttons);
            page.status.set_label("Saving pack order…");page.status.set_visible(true);let library=page.library.clone();let kind=page.kind;glib::spawn_future_local(async move{match library.mutate(crate::packs::Mutation::Reorder{kind,ids}).await{Ok(_)=>page.refresh(),Err(error)=>page.status.set_label(&error.to_string())}});
    }
    fn collapsed_key(&self,id:i64)->String {format!("picker:collapsed:{}:{id}",if self.kind==Kind::Emoji{"emoji"}else{"stickers"})}
    fn section_collapsed(&self,id:i64)->bool {self.ui.upgrade().is_some_and(|ui|ui.store.pref(&self.collapsed_key(id),"false")=="true")}
    fn push_heading(&self, rows: &mut Vec<glib::BoxedAnyObject>, id: i64, title: &str) {
        self.anchors.borrow_mut().insert(id, rows.len() as u32);
        Self::push_row(rows, PickerRow::Heading(id,title.into()));
    }
    fn push_row(rows: &mut Vec<glib::BoxedAnyObject>, row: PickerRow) {
        rows.push(glib::BoxedAnyObject::new(row));
    }

    fn row_widget(self: &Rc<Self>, row: &PickerRow) -> gtk::Widget {
        match row {
            PickerRow::Favorites(entries) | PickerRow::Recent(entries) => {
                let row_kind=row;
                let row = gtk::Box::new(
                    gtk::Orientation::Horizontal,
                    if self.kind == Kind::Emoji { 2 } else { 6 },
                );
                row.set_homogeneous(true);
                let columns = if self.kind == Kind::Emoji { 8 } else { 4 };
                if let Some(ui) = self.ui.upgrade() {
                    for entry in entries {
                        let cell: gtk::Widget = match entry {
                            FavoriteEntry::Emoji(entry) => {
                                let Some(button) =
                                    crate::emoji_picker_ui::builtin_button(&ui, entry)
                                else {
                                    continue;
                                };
                                button.upcast()
                            }
                            FavoriteEntry::Pack(item) => self.pack_cell(item).upcast(),
                        };
                        let preview_cell = crate::widgets::SquareCell::new(&cell);
                        if matches!(row_kind,PickerRow::Favorites(_)) {
                        let weak = Rc::downgrade(self);
                        favorite_order::attach(
                            &ui,
                            &cell,
                            &self.favorite_preview,
                            if self.kind == Kind::Emoji {
                                FavoriteKind::Emoji
                            } else {
                                FavoriteKind::Stickers
                            },
                            entry.key(self.library.account()),
                            move || {
                                weak.upgrade()
                                    .map(|page| page.favorite_keys.borrow().clone())
                                    .unwrap_or_default()
                            },
                        );
                        self.favorite_preview
                            .register(entry.key(self.library.account()), &preview_cell);
                        }
                        row.append(&preview_cell);
                    }
                }
                for _ in entries.len()..columns {
                    row.append(&gtk::Box::new(gtk::Orientation::Horizontal, 0));
                }
                row.upcast()
            }
            PickerRow::Heading(id,title) if matches!(id,-1|-2) => {
                let button=gtk::Button::new();button.add_css_class("flat");button.add_css_class("picker-section-toggle");
                let body=gtk::Box::new(gtk::Orientation::Horizontal,6);let label=crate::widgets::text(title,"picker-section-heading");label.set_hexpand(true);body.append(&label);
                let collapsed=self.section_collapsed(*id);body.append(&gtk::Image::from_icon_name(if collapsed{"pan-end-symbolic"}else{"pan-down-symbolic"}));button.set_child(Some(&body));
                button.update_state(&[gtk::accessible::State::Expanded(Some(!collapsed))]);
                let weak=Rc::downgrade(self);let id=*id;button.connect_clicked(move|_|{if let Some(page)=weak.upgrade(){if let Some(ui)=page.ui.upgrade(){let _=ui.store.set_pref(&page.collapsed_key(id),if page.section_collapsed(id){"false"}else{"true"});page.rebuild_rows();}}});button.upcast()
            }
            PickerRow::Heading(id, title) if *id >= 0 => {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let label = crate::widgets::text(title, "picker-section-heading");
                label.set_hexpand(true); label.set_xalign(0.);
                let edit = crate::widgets::icon_button("document-edit-symbolic", "Edit Pack");
                edit.add_css_class("flat");
                let weak=Rc::downgrade(self); let id=*id;
                edit.connect_clicked(move |_| { if let Some(page)=weak.upgrade() { (page.on_manage)(&page, PackLibraryAction::Edit, Some(id)); } });
                row.append(&label);row.append(&edit);row.upcast()
            }
            PickerRow::Heading(_,title) | PickerRow::Empty(title) => {
                let label = crate::widgets::text(
                    title,
                    if matches!(row, PickerRow::Heading(..)) {
                        "picker-section-heading"
                    } else {
                        "dim-label"
                    },
                );
                label.set_margin_top(8);
                label.set_margin_bottom(6);
                label.upcast()
            }
            PickerRow::Emoji(entries) => {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
                row.set_homogeneous(true);
                if let Some(ui) = self.ui.upgrade() {
                    for entry in entries {
                        if let Some(button) = crate::emoji_picker_ui::builtin_button(&ui, entry) {
                            row.append(&crate::widgets::SquareCell::new(&button));
                        }
                    }
                }
                for _ in entries.len()..8 {
                    row.append(&gtk::Box::new(gtk::Orientation::Horizontal, 0));
                }
                row.upcast()
            }
            PickerRow::Pack(items) => {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                row.set_homogeneous(true);
                let columns = if self.kind == Kind::Emoji { 8 } else { 4 };
                for item in items {
                    row.append(&self.pack_cell(item));
                }
                for _ in items.len()..columns {
                    row.append(&gtk::Box::new(gtk::Orientation::Horizontal, 0));
                }
                row.upcast()
            }
        }
    }

    fn pack_cell(self: &Rc<Self>, item: &crate::packs::Item) -> gtk::Button {
        let button = gtk::Button::new();
        button.add_css_class("flat");
        button.add_css_class("pack-item");
        if self.kind == Kind::Emoji {
            button.add_css_class("custom-emoji-item");
        }
        button.set_size_request(
            if self.kind == Kind::Emoji { 42 } else { 64 },
            if self.kind == Kind::Emoji { 42 } else { 64 },
        );
        button.set_halign(gtk::Align::Fill);
        button.set_valign(gtk::Align::Start);
        button.set_tooltip_text(Some(&item.name));
        button.update_property(&[gtk::accessible::Property::Label(&item.name)]);
        let spinner = gtk::Spinner::new();
        spinner.start();
        let picture = gtk::Picture::new();
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Contain);
        picture.add_css_class("pack-item-picture");
        let overlay = gtk::Overlay::builder().child(&picture).build();
        overlay.add_overlay(&spinner);
        let star = gtk::Image::from_icon_name("starred-symbolic");
        star.set_halign(gtk::Align::End);
        star.set_valign(gtk::Align::Start);
        star.set_margin_top(3);
        star.set_margin_end(3);
        star.set_visible(self.favorites.borrow().contains(&item.id));
        star.add_css_class("pack-favorite");
        overlay.add_overlay(&star);
        let frame = gtk::AspectFrame::builder()
            .ratio(1.)
            .obey_child(false)
            .child(&overlay)
            .build();
        button.set_child(Some(&frame));
        if self.pending_items.borrow().contains(&item.id){
            button.set_tooltip_text(Some(&format!("{} · Downloading…",item.name)));button.set_sensitive(false);return button;
        }
        let skip_activation=Rc::new(Cell::new(false));
        if let Some(ui)=self.ui.upgrade(){crate::picker_zoom::attach(&ui,&button,skip_activation.clone());}
        let alternate=gtk::GestureClick::new();alternate.set_button(1);alternate.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak=Rc::downgrade(self);let id=item.id;let skip=skip_activation.clone();
        alternate.connect_pressed(move|gesture,_,_,_|{let alt=gesture.current_event_state().contains(gtk::gdk::ModifierType::ALT_MASK);skip.set(alt);if alt{gesture.set_state(gtk::EventSequenceState::Claimed);if let Some(page)=weak.upgrade(){page.toggle_item_favorite(id);}}});button.add_controller(alternate);
        let secondary=gtk::GestureClick::new();secondary.set_button(3);let weak=Rc::downgrade(self);let target=button.downgrade();let skip=skip_activation.clone();
        secondary.connect_pressed(move|gesture,_,x,y|{
            gesture.set_state(gtk::EventSequenceState::Claimed);
            let(Some(page),Some(button))=(weak.upgrade(),target.upgrade())else{return;};
            let menu=gtk::Popover::builder().has_arrow(false).autohide(true).build();menu.add_css_class("message-menu");menu.set_parent(&button);menu.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32,y as i32,1,1)));
            let body=gtk::Box::new(gtk::Orientation::Vertical,0);body.add_css_class("message-menu-panel");
            let favorite=gtk::Button::with_label(if page.favorites.borrow().contains(&id){"Remove from Favorites"}else{"Add to Favorites"});crate::widgets::style_context_button(&favorite);
            let weak=Rc::downgrade(&page);let pop=menu.downgrade();favorite.connect_clicked(move|_|{if let Some(pop)=pop.upgrade(){pop.popdown();}if let Some(page)=weak.upgrade(){page.toggle_item_favorite(id);}});body.append(&favorite);
            let send=gtk::Button::with_label(if page.kind==Kind::Emoji{"Insert Emoji"}else{"Send Sticker"});crate::widgets::style_context_button(&send);let target=button.downgrade();let pop=menu.downgrade();let skip=skip.clone();send.connect_clicked(move|_|{if let Some(pop)=pop.upgrade(){pop.popdown();}skip.set(false);if let Some(button)=target.upgrade(){button.emit_clicked();}});body.append(&send);
            menu.set_child(Some(&body));menu.connect_closed(|pop|{if pop.parent().is_some(){pop.unparent();}});menu.popup();
        });button.add_controller(secondary);
        self.preview_queue.borrow_mut().push(PackPreviewCell {
            button: button.downgrade(),
            picture,
            spinner,
            item_id: item.id,
            skip_activation,
        });
        let weak = Rc::downgrade(self);
        button.connect_map(move |_| {
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(page) = weak.upgrade() {
                    page.pump_pack_previews();
                }
            });
        });
        button
    }

    fn toggle_item_favorite(self:&Rc<Self>,id:i64) {
        let enabled=!self.favorites.borrow().contains(&id);let library=self.library.clone();let weak=Rc::downgrade(self);
        glib::spawn_future_local(async move{if library.mutate(crate::packs::Mutation::Favorite{item:id,value:enabled}).await.is_ok(){if let Some(page)=weak.upgrade(){page.refresh();}}});
    }
    fn stop_video_preview(&self) {
        self.hovered_video.set(None);
        if let Some((image,poster,player))=self.video_preview.borrow_mut().take(){
            if let Some(image)=image.upgrade(){image.set_paintable(Some(&poster));}
            player.media.pause();
        }
    }
    fn start_video_preview(self:&Rc<Self>,id:i64,picture:&gtk::Picture,poster:&gtk::gdk::Texture) {
        self.stop_video_preview();self.hovered_video.set(Some(id));
        let weak=Rc::downgrade(self);let image=picture.downgrade();let poster=poster.clone();let library=self.library.clone();let epoch=self.preview_epoch.get();
        glib::spawn_future_local(async move{
            let result=library.verified_asset(id,Job::new()).await;
            if !gio::spawn_blocking(crate::video_ui::initialize).await.unwrap_or(false){return;}
            let (Some(page),Some(image),Ok((_,verified)))=(weak.upgrade(),image.upgrade(),result)else{return;};
            if page.hovered_video.get()!=Some(id)||page.preview_epoch.get()!=epoch||!image.is_mapped(){return;}
            if let Some(player)=crate::video_ui::Playback::new(verified){
                // Keep the poster on screen until the stream has a decoded frame; swapping
                // paintables immediately shows an empty picture while the video loads.
                let swapped=Rc::new(Cell::new(false));let target=image.downgrade();
                player.media.connect_invalidate_contents(move|media|{
                    if swapped.get()||media.intrinsic_width()<=0{return;}
                    if let Some(image)=target.upgrade(){swapped.set(true);image.set_paintable(Some(media));}
                });
                player.media.play();page.video_preview.replace(Some((image.downgrade(),poster,player)));
            }
        });
    }
    fn pump_pack_previews(self: &Rc<Self>) {
        self.preview_queue
            .borrow_mut()
            .retain(|cell| cell.button.upgrade().is_some());
        while self.preview_active.get() < 4 {
            let next = self.preview_queue.borrow().iter().position(|cell| {
                cell.button.upgrade().is_some_and(|button| {
                    button.compute_bounds(&self.scroll).is_some_and(|bounds| {
                        bounds.y() + bounds.height() >= -96.
                            && bounds.y() <= self.scroll.height() as f32 + 96.
                    })
                })
            });
            let Some(index) = next else {
                return;
            };
            let cell = self.preview_queue.borrow_mut().remove(index);
            let epoch = self.preview_epoch.get();
            self.preview_active.set(self.preview_active.get() + 1);
            let weak = Rc::downgrade(self);
            let library = self.library.clone();
            let account = library.account().to_string();
            glib::spawn_future_local(async move {
                let result = match library.verified_asset(cell.item_id, Job::new()).await {
                    Ok((asset,verified)) if asset.item.mime=="video/webm" => gio::spawn_blocking(move||{
                        use std::os::fd::AsRawFd;
                        // Extracting a poster decodes video, so keep it in the preview cache.
                        let root=crate::preview_cache::account_root(&account);
                        let key=crate::preview_cache::key("poster",1500,&asset.item.file);
                        let modified=std::fs::metadata(&asset.path).and_then(|m|m.modified()).ok();
                        if let Some(bytes)=root.as_deref().and_then(|root|crate::preview_cache::load(root,&key,modified)) {
                            return Ok((asset,verified,Some(crate::image_loader::EncodedPreview{bytes,width:0,height:0})));
                        }
                        let path=std::path::PathBuf::from(format!("/proc/self/fd/{}",verified.0.as_raw_fd()));
                        let poster=crate::image_loader::encode_webm_preview(&path,&gio::Cancellable::new(),1500)
                            .map_err(crate::packs::Error)?;
                        if let Some(root)=&root {crate::preview_cache::store(root,&key,&poster.bytes);}
                        Ok((asset,verified,Some(poster)))
                    }).await.unwrap_or(Err(crate::packs::Error("Video preview failed"))),
                    Ok((asset,verified)) if asset.item.mime.starts_with("image/") => gio::spawn_blocking(move||{
                        let root=crate::preview_cache::account_root(&account);
                        let key=crate::preview_cache::key("still",192,&asset.item.file);
                        let modified=std::fs::metadata(&asset.path).and_then(|m|m.modified()).ok();
                        let cached=root.as_deref().and_then(|root|crate::preview_cache::load(root,&key,modified))
                            .map(|bytes|crate::image_loader::EncodedPreview{bytes,width:0,height:0});
                        Ok((asset,verified,cached))
                    }).await.unwrap_or(Err(crate::packs::Error("Image preview failed"))),
                    Ok((asset,verified))=>Ok((asset,verified,None)),
                    Err(error)=>Err(error),
                };
                let Some(page) = weak.upgrade() else {
                    return;
                };
                page.preview_active
                    .set(page.preview_active.get().saturating_sub(1));
                if page.preview_epoch.get() == epoch
                    && let Some(button) = cell.button.upgrade()
                {
                    page.finish_pack_preview(button, cell.picture, cell.spinner, cell.skip_activation, result);
                }
                page.pump_pack_previews();
            });
        }
    }

    fn finish_pack_preview(
        self: &Rc<Self>,
        button: gtk::Button,
        picture: gtk::Picture,
        spinner: gtk::Spinner,
        skip_activation: Rc<Cell<bool>>,
        result: crate::packs::Result<(Asset, crate::downloads::VerifiedFile, Option<crate::image_loader::EncodedPreview>)>,
    ) {
        let (asset, verified, poster) = match result {
            Ok(asset) => asset,
            Err(error) => {
                spinner.stop();
                spinner.set_visible(false);
                button.set_icon_name("image-missing-symbolic");
                button.set_tooltip_text(Some(&error.to_string()));
                return;
            }
        };
        let weak = Rc::downgrade(self);
        let recent_library = self.library.clone();
        let selection_asset = asset.clone();
        button.connect_clicked(move |button| {
            if skip_activation.replace(false){return;}
            if let Some(page) = weak.upgrade() {
                let library = recent_library.clone();let owner=library.account().to_string();let weak_ui=page.ui.clone();let kind=page.kind;
                let item = selection_asset.item.id;
                glib::spawn_future_local(async move {
                    let _ = library.mutate(crate::packs::Mutation::Recent { item }).await;
                    if kind==Kind::Emoji {if let Some(ui)=weak_ui.upgrade(){let key=favorite_order::pack_key(&owner,item);let _=ui.store.write_snapshot(move|store|store.record_picker_recent(&key)).await;}}
                });
                let selection = match page.kind {
                    Kind::Stickers => PackSelection::Sticker(selection_asset.clone()),
                    Kind::Emoji => PackSelection::CustomEmoji {
                        item_id: selection_asset.item.id,
                        fallback: selection_asset.item.emoji.clone(),
                    },
                };
                if page.kind==Kind::Stickers {if let Some(ui)=page.ui.upgrade(){ui.send_animation.remember_sticker_source(button);}}
                (page.on_select)(selection);
            }
        });
        if asset.item.mime == "video/webm" {
            drop(verified);
            if let Some(poster)=poster.and_then(|p|gtk::gdk::Texture::from_bytes(&glib::Bytes::from_owned(p.bytes)).ok()) {
                picture.set_paintable(Some(&poster));spinner.stop();spinner.set_visible(false);
                let motion=gtk::EventControllerMotion::new();let weak=Rc::downgrade(self);let image=picture.downgrade();let id=asset.item.id;
                motion.connect_enter(move|_,_,_|{if let(Some(page),Some(image))=(weak.upgrade(),image.upgrade()){page.start_video_preview(id,&image,&poster);}});
                let weak=Rc::downgrade(self);motion.connect_leave(move |_|{if let Some(page)=weak.upgrade(){if page.hovered_video.get()==Some(id){page.stop_video_preview();}}});button.add_controller(motion);
                let weak=Rc::downgrade(self);picture.connect_unmap(move |_|{if let Some(page)=weak.upgrade(){if page.hovered_video.get()==Some(id){page.stop_video_preview();}}});
            } else {spinner.stop();spinner.set_visible(false);button.set_icon_name("image-missing-symbolic");}
        } else if asset.item.mime == "application/x-tgsticker" {
            let library=self.library.clone();drop(verified);
            {let library=library.clone();let asset=asset.clone();crate::picker_zoom::set_hq(&button,Rc::new(move|picture,ready,cancel|{
                play_lottie_full_quality(picture,ready,cancel,{let library=library.clone();let asset=asset.clone();move||library.reopen_preview(&asset)});
            }));}
            install_lottie_reopenable(&picture,&spinner,&self.scroll,move||library.reopen_preview(&asset));
        } else if asset.item.mime.starts_with("image/") {
            drop(verified);let library=self.library.clone();let preview_asset=asset.clone();
            {let library=library.clone();let asset=asset.clone();crate::picker_zoom::set_hq(&button,Rc::new(move|picture,ready,_cancel|{
                let (library,asset)=(library.clone(),asset.clone());
                // The picture is made for this preview and dropped when it closes, which ends the loop.
                crate::image_loader::play_input_with(picture,HQ_EDGE,|_|true,move|picture,texture,_|{picture.set_paintable(Some(&texture));ready();},|_,_|{},true,move||library.reopen_preview(&asset));
            }));}
            // Still frames are cached as small PNGs, so reopening the picker does not decode
            // every sticker again. Animated artwork is never cached and keeps playing.
            let cache_root=crate::preview_cache::account_root(self.library.account());
            let cache_key=crate::preview_cache::key("still",192,&asset.item.file);
            let cached=poster.and_then(|preview|
                gtk::gdk::Texture::from_bytes(&glib::Bytes::from_owned(preview.bytes)).ok());
            if let Some(texture)=cached {
                picture.set_paintable(Some(&texture));
                spinner.stop();
                spinner.set_visible(false);
            } else {
                let spinner = spinner.downgrade();
                let scroll = self.scroll.downgrade();
                crate::image_loader::play_input_with(
                    &picture,
                    192,
                    move |picture| {
                        scroll.upgrade().is_some_and(|scroll| {
                            picture.compute_bounds(&scroll).is_some_and(|bounds| {
                                bounds.y() + bounds.height() >= 0.
                                    && bounds.y() <= scroll.height() as f32
                            })
                        })
                    },
                    move |picture, texture, animated| {
                        picture.set_paintable(Some(&texture));
                        if let Some(spinner) = spinner.upgrade() {
                            spinner.stop();
                            spinner.set_visible(false);
                        }
                        if !animated && let Some(root) = &cache_root {
                            let root=root.clone();let key=cache_key.clone();let texture=texture.clone();
                            gio::spawn_blocking(move || crate::preview_cache::store(&root,&key,&texture.save_to_png_bytes()));
                        }
                    },
                    show_preview_error,
                    true,
                    move||library.reopen_preview(&preview_asset),
                );
            }
        } else {
            spinner.stop();
            spinner.set_visible(false);
            button.set_icon_name("media-playback-start-symbolic");
        }
    }
}

impl Drop for PackLibraryPage {
    fn drop(&mut self) {
        self.library.cancel();
    }
}

/// Preferences → Behavior: keep the media pane open after a sticker is sent.
pub(crate) const STICKERS_KEEP_OPEN: &str = "stickers_keep_open";

/// Holding Shift while clicking a sticker always keeps the pane open, whatever the setting.
fn stickers_stay_open(setting: &str, state: gtk::gdk::ModifierType) -> bool {
    setting != "false" || state.contains(gtk::gdk::ModifierType::SHIFT_MASK)
}

impl Ui {
    /// Runs inside the click that sent the sticker, so the keyboard still reports its modifiers.
    fn after_sticker_sent(self: &Rc<Self>) {
        let setting = self.store.pref(STICKERS_KEEP_OPEN, "true");
        let held = gtk::gdk::Display::default()
            .and_then(|display| display.default_seat())
            .and_then(|seat| seat.keyboard())
            .map(|keyboard| keyboard.modifier_state())
            .unwrap_or_else(gtk::gdk::ModifierType::empty);
        if !stickers_stay_open(&setting, held) {
            self.utility.set_show_sidebar(false);
        }
    }

    /// Re-imports connected Telegram packs whose last check is older than six hours
    /// (`Library::due_updates`). Failures are recorded on the pack by `import_telegram`.
    pub(crate) fn update_due_packs(self: &Rc<Self>) {
        static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let owner = self.state.borrow().account.clone();
        if owner.is_empty() || RUNNING.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let generation = self.generation.get();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let mut updated = false;
            if let Ok(library) = Library::open(&owner).await
                && let Ok(due) = library.due_updates().await
                && !due.is_empty()
                && library.telegram_enabled().await.unwrap_or(false)
            {
                for id in due {
                    let current = weak
                        .upgrade()
                        .is_some_and(|ui| ui.generation.get() == generation && ui.state.borrow().account == owner);
                    if !current {
                        break;
                    }
                    let source = library
                        .snapshot()
                        .await
                        .ok()
                        .and_then(|s| s.packs.into_iter().find(|p| p.id == id))
                        .map(|p| p.source);
                    if let Some(source) = source
                        && library.import_telegram(source, Some(id), Job::new()).await.is_ok()
                    {
                        updated = true;
                    }
                }
            }
            RUNNING.store(false, std::sync::atomic::Ordering::Release);
            if updated && let Some(ui) = weak.upgrade() {
                for page in ui.pack_pages.borrow().clone() {
                    page.refresh();
                }
            }
        });
    }

    pub(crate) fn refresh_favorite_views(self: &Rc<Self>) {
        for page in self.pack_pages.borrow().clone() {
            if page.kind == Kind::Stickers {
                page.rebuild_rows();
            }
        }
        crate::emoji_picker_ui::refresh_emoji_surfaces(self);
        let page = self.gif_page.borrow().clone();
        if let Some(page) = page {
            page.refresh_saved_order();
        }
    }

    fn pack_library_action(
        self: &Rc<Self>,
        page: &Rc<PackLibraryPage>,
        library: Library,
        kind: Kind,
        action: PackLibraryAction,
        selected: Option<i64>,
    ) {
        let owner = self.state.borrow().account.clone();
        let generation = self.generation.get();
        match action {
            PackLibraryAction::ImportXmsp => {
                let chooser = gtk::FileDialog::builder()
                    .title("Import Sticker or Emoji Pack")
                    .modal(true)
                    .build();
                let filter = gtk::FileFilter::new();
                filter.add_pattern("*.pack");
                filter.add_pattern("*.nzsp");
                filter.add_pattern("*.xmsp");
                let filters = gio::ListStore::new::<gtk::FileFilter>();
                filters.append(&filter);
                chooser.set_filters(Some(&filters));
                let window = self.window.clone();
                let weak = Rc::downgrade(self);
                let page = Rc::downgrade(page);
                glib::spawn_future_local(async move {
                    let Ok(file) = chooser.open_future(Some(&window)).await else {
                        return;
                    };
                    let Some(path) = file.path() else {
                        return;
                    };
                    let Some(ui) = weak.upgrade().filter(|ui| {
                        ui.generation.get() == generation && ui.state.borrow().account == owner
                    }) else {
                        return;
                    };
                    let Some(page) = page.upgrade() else {
                        return;
                    };
                    let job = Job::new();
                    page.track_job(job.clone());
                    match library.import_xmsp(path, job).await {
                        Ok(_) => page.refresh(),
                        Err(error) => ui.notice(&error.to_string()),
                    }
                });
            }
            PackLibraryAction::ImportTelegram => {
                let link = adw::EntryRow::builder().title("Telegram pack link").build();
                let token = adw::PasswordEntryRow::builder()
                    .title("Bot token (only if replacing)")
                    .build();
                let group = adw::PreferencesGroup::builder().description("Imports contact Telegram's official Bot API directly. The token is stored in the system keyring and is never sent to your XMPP server.").build();
                group.add(&link);
                group.add(&token);
                let dialog = adw::AlertDialog::builder()
                    .heading("Import Telegram Pack")
                    .extra_child(&group)
                    .build();
                dialog.add_responses(&[("cancel", "Cancel"), ("import", "Import")]);
                dialog.set_default_response(Some("cancel"));
                dialog.set_close_response("cancel");
                let weak = Rc::downgrade(self);
                let page = Rc::downgrade(page);
                dialog.connect_response(Some("import"), move |_, _| {
                    let Some(ui) = weak.upgrade().filter(|ui| {
                        ui.generation.get() == generation && ui.state.borrow().account == owner
                    }) else {
                        return;
                    };
                    let Some(page) = page.upgrade() else {
                        return;
                    };
                    let library = library.clone();
                    let address = link.text().to_string();
                    let secret = zeroize::Zeroizing::new(token.text().to_string());
                    glib::spawn_future_local(async move {
                        if !secret.is_empty()
                            && let Err(error) = library.set_telegram_token(secret).await
                        {
                            ui.notice(&error.to_string());
                            return;
                        }
                        let job = Job::new();
                        page.track_job(job.clone());
                        match library.import_telegram(address, None, job).await {
                            Ok(_) => page.refresh(),
                            Err(error) => ui.notice(&error.to_string()),
                        }
                    });
                });
                dialog.present(Some(&self.window));
            }
            PackLibraryAction::Create => {
                let name = adw::EntryRow::builder().title("Pack name").build();
                let dialog = adw::AlertDialog::builder()
                    .heading(match kind {
                        Kind::Stickers => "Create Sticker Pack",
                        Kind::Emoji => "Create Custom Emoji Pack",
                    })
                    .extra_child(&name)
                    .build();
                dialog.add_responses(&[("cancel", "Cancel"), ("choose", "Choose Artwork")]);
                dialog.set_default_response(Some("cancel"));
                dialog.set_close_response("cancel");
                let weak = Rc::downgrade(self);
                let page = Rc::downgrade(page);
                dialog.connect_response(Some("choose"), move |_, _| {
                    let pack_name = name.text().trim().to_string();
                    if pack_name.is_empty() {
                        return;
                    }
                    let Some(ui) = weak.upgrade().filter(|ui| {
                        ui.generation.get() == generation && ui.state.borrow().account == owner
                    }) else {
                        return;
                    };
                    let chooser = gtk::FileDialog::builder()
                        .title("Choose Pack Artwork")
                        .modal(true)
                        .build();
                    let window = ui.window.clone();
                    let library = library.clone();
                    let page = page.clone();
                    glib::spawn_future_local(async move {
                        let Ok(files) = chooser.open_multiple_future(Some(&window)).await else {
                            return;
                        };
                        let inputs = files
                            .iter::<gio::File>()
                            .flatten()
                            .filter_map(|file| {
                                let path = file.path()?;
                                let name = path.file_stem()?.to_string_lossy().to_string();
                                Some(crate::packs::Input {
                                    path,
                                    name,
                                    emoji: "🙂".into(),
                                })
                            })
                            .collect::<Vec<_>>();
                        let Some(page) = page.upgrade() else {
                            return;
                        };
                        let job = Job::new();
                        page.track_job(job.clone());
                        match library.create(pack_name, kind, inputs, job).await {
                            Ok(_) => page.refresh(),
                            Err(error) => page.status.set_label(&error.to_string()),
                        }
                    });
                });
                dialog.present(Some(&self.window));
            }
            PackLibraryAction::Manage => crate::pack_editor::manage(self, page, library, kind),
            PackLibraryAction::Edit => {
                let Some(pack) = selected.filter(|id| *id >= 0) else {
                    self.notice("Select a pack first");
                    return;
                };
                crate::pack_editor::open(self,page,library,pack);
            }
        }
    }

    pub(crate) fn rebuild_gif_library(self: &Rc<Self>) {
        if !self.media_initialized.get() {
            self.make_media();
            return;
        }
        if let Some(library) = self.gif_library.borrow_mut().take() {
            library.cancel();
        }
        self.gif_page.borrow_mut().take();
        let owner = self.state.borrow().account.clone();
        let generation = self.generation.get();
        self.replace_media_page(
            "gifs",
            &adw::StatusPage::builder()
                .title(if owner.is_empty() {
                    "Sign in to use GIFs"
                } else {
                    "Loading saved GIFs…"
                })
                .description("Saved GIFs remain available offline.")
                .build(),
        );
        if owner.is_empty() {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = crate::gifs::Library::open(&owner).await;
            let Some(ui) = weak.upgrade().filter(|ui| {
                ui.generation.get() == generation && ui.state.borrow().account == owner
            }) else {
                if let Ok(library) = result {
                    library.cancel();
                }
                return;
            };
            let library = match result {
                Ok(library) => library,
                Err(error) => {
                    ui.replace_media_page(
                        "gifs",
                        &adw::StatusPage::builder()
                            .title("GIF library unavailable")
                            .description(&error.to_string())
                            .build(),
                    );
                    return;
                }
            };
            let weak = Rc::downgrade(&ui);
            let send_owner = owner.clone();
            let (link_weak, link_owner) = (weak.clone(), owner.clone());
            let page = GifLibraryPage::new(
                library.clone(),
                &ui.window,
                Rc::downgrade(&ui),
                move |path| {
                    if let Some(ui) = weak.upgrade().filter(|ui| {
                        ui.generation.get() == generation && ui.state.borrow().account == send_owner
                    }) {
                        ui.send_library_file(&path, false);
                    }
                },
                move |link| {
                    if let Some(ui) = link_weak.upgrade().filter(|ui| {
                        ui.generation.get() == generation && ui.state.borrow().account == link_owner
                    }) {
                        ui.insert_into_composer(&link);
                    }
                },
            );
            page.bind_search(&ui.media_search);
            ui.replace_media_page("gifs", &page.root);
            ui.gif_library.replace(Some(library));
            ui.gif_page.replace(Some(page));
            if let Some(toggle) = ui.media_toggles.borrow().get("gifs") {
                toggle.set_enabled(true);
            }
        });
    }

    pub(crate) fn rebuild_pack_library(self: &Rc<Self>) {
        if !self.media_initialized.get() {
            self.make_media();
            return;
        }
        if let Some(library) = self.pack_library.borrow_mut().take() {
            library.cancel();
        }
        self.pack_pages.borrow_mut().clear();
        let owner = self.state.borrow().account.clone();
        let generation = self.generation.get();
        self.replace_media_page(
            "stickers",
            &adw::StatusPage::builder()
                .title(if owner.is_empty() {
                    "Sign in to use packs"
                } else {
                    "Loading packs…"
                })
                .description("Stickers and custom emoji stay private to this account.")
                .build(),
        );
        if owner.is_empty() {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = Library::open(&owner).await;
            let Some(ui) = weak.upgrade().filter(|ui| {
                ui.generation.get() == generation && ui.state.borrow().account == owner
            }) else {
                if let Ok(library) = result {
                    library.cancel();
                }
                return;
            };
            let library = match result {
                Ok(library) => library,
                Err(error) => {
                    ui.replace_media_page(
                        "stickers",
                        &adw::StatusPage::builder()
                            .title("Packs unavailable")
                            .description(&error.to_string())
                            .build(),
                    );
                    return;
                }
            };
            let make_page = |kind, selector_hosts, on_view: Box<dyn Fn(i64)>| {
                let select_ui = Rc::downgrade(&ui);
                let select_library = library.clone();
                let select_owner = owner.clone();
                let manage_ui = Rc::downgrade(&ui);
                let manage_library = library.clone();
                PackLibraryPage::new(
                    library.clone(),
                    kind,
                    Rc::downgrade(&ui),
                    selector_hosts,
                    move |selection| {
                        let Some(ui) = select_ui.upgrade().filter(|ui| {
                            ui.generation.get() == generation
                                && ui.state.borrow().account == select_owner
                        }) else {
                            return;
                        };
                        match selection {
                            PackSelection::Sticker(asset) => {
                                if ui.send_pack_sticker(&asset) {
                                    ui.after_sticker_sent();
                                }
                            }
                            PackSelection::CustomEmoji { item_id, fallback } => {
                                let weak = Rc::downgrade(&ui);
                                let library = select_library.clone();
                                let owner = select_owner.clone();
                                let peer = ui.state.borrow().current().jid.clone();
                                glib::spawn_future_local(async move {
                                    let Ok(asset) = library.inline_asset(item_id).await else {
                                        return;
                                    };
                                    if let Some(ui) = weak.upgrade().filter(|ui| {
                                        ui.generation.get() == generation
                                            && ui.state.borrow().account == owner
                                            && ui.state.borrow().current().jid == peer
                                    }) {
                                        ui.insert_custom_emoji(asset, &fallback);
                                    }
                                });
                            }
                        }
                    },
                    on_view,
                    move |page, action, selected| {
                        if let Some(ui) = manage_ui.upgrade() {
                            ui.pack_library_action(
                                page,
                                manage_library.clone(),
                                kind,
                                action,
                                selected,
                            );
                        }
                    },
                )
            };
            let stickers = make_page(Kind::Stickers, None, Box::new(|_| {}));
            let emoji_ui = Rc::downgrade(&ui);
            let emoji = make_page(
                Kind::Emoji,
                crate::emoji_picker_ui::emoji_pack_hosts(&ui),
                Box::new(move |id| {
                    if let Some(ui) = emoji_ui.upgrade() {
                        crate::emoji_picker_ui::sync_emoji_section(&ui, id);
                        if id >= 0 {
                            crate::emoji_picker_ui::show_custom_emoji_pack(&ui);
                        }
                    }
                }),
            );
            stickers.root.set_margin_start(0);
            stickers.root.set_margin_end(0);
            stickers.root.set_margin_bottom(10);
            let sticker_search = Rc::downgrade(&stickers);
            ui.media_search.connect_search_changed(move |search| {
                if let Some(page) = sticker_search
                    .upgrade()
                    .filter(|page| page.root.is_mapped())
                {
                    page.search(search.text().as_str());
                }
            });
            ui.replace_media_page("stickers", &stickers.root);
            crate::emoji_picker_ui::attach_custom_emoji_page(&ui, &emoji);
            ui.pack_library.replace(Some(library));
            ui.pack_pages.replace(vec![stickers, emoji]);
            ui.open_pending_pack_files();
        });
    }

    fn replace_media_page(&self, name: &str, page: &impl IsA<gtk::Widget>) {
        if let Some(previous) = self.media_stack.child_by_name(name) {
            self.media_stack.remove(&previous);
        }
        self.media_stack.add_named(page, Some(name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn stickers_close_after_sending_only_when_the_setting_is_off_and_shift_is_not_held() {
        use gtk::gdk::ModifierType as Mod;
        assert!(stickers_stay_open("true", Mod::empty()), "default keeps the tab open");
        assert!(stickers_stay_open("", Mod::empty()), "an unset or odd value keeps the tab open");
        assert!(!stickers_stay_open("false", Mod::empty()));
        assert!(!stickers_stay_open("false", Mod::CONTROL_MASK | Mod::ALT_MASK), "only Shift overrides");
        assert!(stickers_stay_open("false", Mod::SHIFT_MASK), "Shift keeps it open");
        assert!(stickers_stay_open("false", Mod::SHIFT_MASK | Mod::CONTROL_MASK));
        assert!(stickers_stay_open("true", Mod::SHIFT_MASK));
    }

    #[test]
    fn the_saved_lists_are_only_redrawn_when_they_change() {
        let item = |id: &str| crate::gifs::GifItem { id: id.into(), ..Default::default() };
        let mut snapshot = crate::gifs::Snapshot {
            favorites: vec![item("a")],
            recents: vec![item("b")],
        };
        let before = fingerprint(&snapshot);
        assert_eq!(before, fingerprint(&snapshot.clone()));
        snapshot.favorites[0].category = Some("Reactions".into());
        assert_ne!(before, fingerprint(&snapshot), "a category change redraws");
        let moved = crate::gifs::Snapshot { favorites: vec![item("b")], recents: vec![item("a")] };
        assert_ne!(fingerprint(&moved), before, "list membership matters");
    }

    #[test]
    #[ignore = "requires an isolated native display (tools/headless-gtk-test.sh)"]
    fn provider_search_replaces_the_landing_cards_with_the_results_grid() {
        let app = adw::Application::builder()
            .application_id("com.negzero.MonogramDesktop.GifResultsFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let window = adw::ApplicationWindow::new(&app);
        let library = glib::MainContext::default()
            .block_on(crate::gifs::Library::open("gif-results@fixture.invalid"))
            .unwrap();
        let page = GifLibraryPage::new(
            library,
            &window,
            std::rc::Weak::new(),
            |_| {},
            |_| {},
        );
        page.landing.set_visible(true);
        page.favorite_preview.set_visible(false);
        page.back.set_visible(true);
        page.query.replace("cat".into());
        page.load(false);
        assert!(!page.landing.is_visible(), "cards are hidden while results show");
        assert!(page.favorite_preview.is_visible(), "the grid is shown");
        assert!(!page.back.is_visible() && !page.filters.is_visible());
    }

    fn result(url: Option<&str>) -> crate::gifs::GifItem {
        crate::gifs::GifItem {
            id: "x".into(),
            original: crate::gifs::GifAsset { url: url.map(str::to_owned), ..Default::default() },
            ..Default::default()
        }
    }

    #[test]
    fn a_provider_gif_is_shared_as_its_gif_file_without_tracking_parameters() {
        let link = |url: &str| gif_link(&result(Some(url)));
        assert_eq!(link("https://media.giphy.com/media/abc/giphy.gif").as_deref(), Some("https://media.giphy.com/media/abc/giphy.gif"));
        assert_eq!(
            link("https://media1.giphy.com/media/abc/giphy.gif?cid=1234&ep=v1_gifs_search&rid=giphy.gif&ct=g").as_deref(),
            Some("https://media1.giphy.com/media/abc/giphy.gif"),
            "the query string is dropped"
        );
        assert_eq!(link("https://static.klipy.com/h.GIF").as_deref(), Some("https://static.klipy.com/h.GIF"), "extension case does not matter");
        assert_eq!(link("https://media.gifbox.me/g.gif").as_deref(), Some("https://media.gifbox.me/g.gif"));
    }

    #[test]
    fn what_cannot_be_a_safe_gif_link_stays_a_file() {
        let link = |url: Option<&str>| gif_link(&result(url));
        assert_eq!(link(None), None, "an imported file has no address");
        assert_eq!(link(Some("https://local-gifs.invalid/abc.gif")), None, "a local descriptor is not a link");
        assert_eq!(link(Some("https://evil.example/a.gif")), None, "only the providers' hosts");
        assert_eq!(link(Some("https://upload.chat.example.org/share/4f2a/cat.gif")), None, "a chat server's upload CDN stays a stored file");
        assert_eq!(link(Some("http://media.giphy.com/a.gif")), None, "no plain http");
        assert_eq!(link(Some("https://media.giphy.com/a.mp4")), None, "not a GIF file");
        assert_eq!(link(Some("https://media.giphy.com/a.gif#frag")), None, "fragments are refused by the provider check");
        assert_eq!(link(Some("https://media.giphy.com/a.gif?api_key=SECRET")), None, "a credential never travels");
        assert_eq!(link(Some("https://user:pw@media.giphy.com/a.gif")), None);
        assert_eq!(link(Some("https://media.giphy.com:8443/a.gif")), None);
        assert_eq!(link(Some("")), None);
        assert_eq!(link(Some("not a url")), None);
    }

    #[test]
    fn typing_a_query_leaves_the_landing_cards_and_clearing_returns_to_them() {
        for mode in [GifMode::Landing, GifMode::Favorites, GifMode::Recents] {
            assert_eq!(mode.effective(""), Some(mode));
            assert_eq!(mode.effective("cat"), None, "a query searches instead of listing");
        }
    }

    #[test]
    fn category_filters_split_favorites_into_placeholder_categories_and_tags() {
        let item = |category: Option<&str>, tags: &[&str]| crate::gifs::GifItem {
            category: category.map(str::to_owned),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            ..Default::default()
        };
        let plain = item(None, &["cat"]);
        let sorted = item(Some("Reactions"), &[]);
        assert!(GifFilter::allows(&None, &plain) && GifFilter::allows(&None, &sorted));
        let uncategorized = Some(GifFilter::Uncategorized);
        assert!(GifFilter::allows(&uncategorized, &plain));
        assert!(!GifFilter::allows(&uncategorized, &sorted));
        let reactions = Some(GifFilter::Category("Reactions".into()));
        assert!(GifFilter::allows(&reactions, &sorted) && !GifFilter::allows(&reactions, &plain));
        let cat = Some(GifFilter::Tag("cat".into()));
        assert!(GifFilter::allows(&cat, &plain) && !GifFilter::allows(&cat, &sorted));
    }

    fn until(timeout: Duration, predicate: impl Fn() -> bool) -> bool {
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            if predicate() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    #[ignore = "requires private KWin Wayland and Secret Service"]
    fn secondary_click_opens_menu_and_alt_click_favorites_without_sending() {
        fn find<T:IsA<gtk::Widget>+glib::object::IsClass+Clone+'static>(root:&gtk::Widget,predicate:&impl Fn(&T)->bool)->Option<T>{if let Ok(widget)=root.clone().downcast::<T>(){if predicate(&widget){return Some(widget);}}let mut child=root.first_child();while let Some(widget)=child{child=widget.next_sibling();if let Some(found)=find(&widget,predicate){return Some(found);}}None}
        fn click(window:&gtk::Window,button:&gtk::Button,number:&str,alt:bool){
            let out=crate::native_input::command().args(["search","--onlyvisible","--pid",&std::process::id().to_string(),"--name","Monogram Menu Fixture"]).output().unwrap();let id=String::from_utf8(out.stdout).unwrap().lines().next().unwrap().to_owned();let rect=button.compute_bounds(window).unwrap();let x=(rect.x()+rect.width()/2.)as i32;let y=(rect.y()+rect.height()/2.)as i32;let number=number.to_string();let task=std::thread::spawn(move||{let mut command=crate::native_input::command();command.args(["mousemove","--window",&id,&x.to_string(),&y.to_string()]);if alt{command.args(["keydown","Alt_L"]);}command.args(["click",&number]);if alt{command.args(["keyup","Alt_L"]);}assert!(command.status().unwrap().success());});assert!(until(Duration::from_secs(3),||task.is_finished()));task.join().unwrap();
        }
        gtk::init().unwrap();let context=glib::MainContext::default();let path=std::env::temp_dir().join(format!("menu-fixture-{}.png",uuid::Uuid::new_v4()));let bytes=base64::Engine::decode(&base64::engine::general_purpose::STANDARD,"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII=").unwrap();std::fs::write(&path,bytes).unwrap();
        let library=context.block_on(Library::open("menu@fixture.invalid")).unwrap();let pack=context.block_on(library.create("Menu pack".into(),Kind::Stickers,vec![crate::packs::Input{path:path.clone(),name:"Menu fixture".into(),emoji:"🙂".into()}],Job::new())).unwrap();let _=std::fs::remove_file(path);
        let selected=Rc::new(Cell::new(0));let count=selected.clone();let page=PackLibraryPage::new(library,Kind::Stickers,std::rc::Weak::new(),None,move |_|count.set(count.get()+1),|_|{},|_,_,_|{});let window=gtk::Window::builder().title("Monogram Menu Fixture").child(&page.root).default_width(420).default_height(600).build();window.present();page.refresh();
        let tile=||find::<gtk::Button>(&window.clone().upcast(),&|b|b.tooltip_text().as_deref()==Some("Menu fixture"));assert!(until(Duration::from_secs(6),||tile().is_some_and(|tile|tile.is_mapped()&&tile.width()>0&&tile.height()>0)&&page.preview_active.get()==0));
        click(&window,&tile().unwrap(),"3",false);assert!(until(Duration::from_secs(3),||find::<gtk::Popover>(&window.clone().upcast(),&|p|p.is_mapped()).is_some()));assert!(find::<gtk::Popover>(&window.clone().upcast(),&|p|p.is_mapped()).unwrap().has_css_class("message-menu"),"nested popover backdrop returned");assert!(page.favorites.borrow().is_empty());assert_eq!(selected.get(),0);
        find::<gtk::Popover>(&window.clone().upcast(),&|p|p.is_mapped()).unwrap().popdown();assert!(until(Duration::from_secs(3),||find::<gtk::Popover>(&window.clone().upcast(),&|p|p.is_mapped()).is_none()));click(&window,&tile().unwrap(),"1",true);assert!(until(Duration::from_secs(4),||page.favorites.borrow().contains(&pack.items[0].id)));assert_eq!(selected.get(),0);
        assert!(until(Duration::from_secs(4),||tile().is_some_and(|tile|tile.is_mapped()&&tile.width()>0&&tile.height()>0)&&page.preview_active.get()==0));click(&window,&tile().unwrap(),"3",false);assert!(until(Duration::from_secs(3),||find::<gtk::Button>(&window.clone().upcast(),&|b|b.label().as_deref()==Some("Remove from Favorites")).is_some()));assert!(page.favorites.borrow().contains(&pack.items[0].id));find::<gtk::Button>(&window.clone().upcast(),&|b|b.label().as_deref()==Some("Remove from Favorites")).unwrap().emit_clicked();assert!(until(Duration::from_secs(4),||!page.favorites.borrow().contains(&pack.items[0].id)));assert_eq!(selected.get(),0);window.close();
    }

    #[test]
    #[ignore = "requires isolated native display and Secret Service"]
    fn large_image_pack_does_not_retain_offscreen_file_descriptors() {
        gtk::init().unwrap();let context=glib::MainContext::default();
        let bytes=base64::Engine::decode(&base64::engine::general_purpose::STANDARD,"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII=").unwrap();
        let path=std::env::temp_dir().join(format!("picker-image-{}.png",uuid::Uuid::new_v4()));std::fs::write(&path,bytes).unwrap();
        let library=context.block_on(Library::open("image-grid@fixture.invalid")).unwrap();
        let inputs=(0..700).map(|i|crate::packs::Input{path:path.clone(),name:format!("Image {i}"),emoji:"🙂".into()}).collect();
        context.block_on(library.create("Images".into(),Kind::Stickers,inputs,Job::new())).unwrap();let _=std::fs::remove_file(path);
        let page=PackLibraryPage::new(library,Kind::Stickers,std::rc::Weak::new(),None,|_|{},|_|{},|_,_,_|{});
        let window=gtk::Window::builder().child(&page.root).default_width(420).default_height(600).build();
        let descriptors=||std::fs::read_dir("/proc/self/fd").unwrap().count();let baseline=descriptors();let peak=Rc::new(Cell::new(baseline));let(p,last,gap)=(peak.clone(),Rc::new(Cell::new(std::time::Instant::now())),Rc::new(Cell::new(Duration::ZERO)));let g=gap.clone();
        let heartbeat=glib::timeout_add_local(Duration::from_millis(16),move||{p.set(p.get().max(descriptors()));g.set(g.get().max(last.replace(std::time::Instant::now()).elapsed()));glib::ControlFlow::Continue});
        window.present();page.refresh();assert!(until(Duration::from_secs(12),||page.model.n_items()>100&&page.preview_active.get()==0));
        for _ in 0..3 {let a=page.scroll.vadjustment();a.set_value((a.upper()-a.page_size()).max(0.));let _=until(Duration::from_millis(350),||false);a.set_value(0.);let _=until(Duration::from_millis(350),||false);}
        window.close();let _=until(Duration::from_millis(200),||false);heartbeat.remove();
        assert!(peak.get()<baseline+128,"Offscreen images pinned files: base {baseline}, peak {}",peak.get());
        assert!(gap.get()<Duration::from_millis(400),"Image pack blocked GTK for {:?}",gap.get());
        println!("Image grid700, scroll6: descriptor baseline {baseline}, peak {}, UI gap {:?}",peak.get(),gap.get());
    }

    #[test]
    #[ignore = "requires isolated native display, Secret Service and media plugins"]
    fn video_sticker_grid_bounds_descriptors_and_keeps_input_responsive() {
        gtk::init().unwrap();let context=glib::MainContext::default();
        let path=std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/picker-video.webm");
        let library=context.block_on(Library::open("video-grid@fixture.invalid")).unwrap();
        let inputs=(0..48).map(|i|crate::packs::Input{path:path.clone(),name:format!("Video {i}"),emoji:"🙂".into()}).collect();
        let pack=context.block_on(library.create("Videos".into(),Kind::Stickers,inputs,Job::new())).unwrap();
        let page=PackLibraryPage::new(library,Kind::Stickers,std::rc::Weak::new(),None,|_|{},|_|{},|_,_,_|{});
        let image=gtk::Picture::new();image.set_size_request(24,24);page.root.append(&image);
        let window=gtk::Window::builder().child(&page.root).default_width(420).default_height(600).build();
        let descriptors=||std::fs::read_dir("/proc/self/fd").unwrap().count();let baseline=descriptors();let peak=Rc::new(Cell::new(baseline));let gap=Rc::new(Cell::new(Duration::ZERO));let last=Rc::new(Cell::new(std::time::Instant::now()));
        let(p,g,l)=(peak.clone(),gap.clone(),last.clone());let heartbeat=glib::timeout_add_local(Duration::from_millis(16),move||{p.set(p.get().max(descriptors()));g.set(g.get().max(l.replace(std::time::Instant::now()).elapsed()));glib::ControlFlow::Continue});
        window.present();page.refresh();
        assert!(until(Duration::from_secs(12),||page.model.n_items()>0&&page.preview_active.get()==0&&page.preview_queue.borrow().len()<48));
        let icon=page.section_buttons.borrow()[&pack.id].child().unwrap().downcast::<gtk::Overlay>().unwrap().child().unwrap().next_sibling().unwrap().downcast::<gtk::Picture>().unwrap();
        assert!(until(Duration::from_secs(4),||icon.paintable().is_some()),"animated pack icon loads its playback stream");
        assert!(icon.paintable().unwrap().is::<gtk::MediaStream>(),"video pack icon is live rather than a first-frame texture");
        assert!(page.video_preview.borrow().is_none(),"A tile must not keep a full video player alive");
        let poster=gtk::gdk::MemoryTexture::new(1,1,gtk::gdk::MemoryFormat::R8g8b8a8,&glib::Bytes::from_owned(vec![0u8;4]),4).upcast::<gtk::gdk::Texture>();
        for _ in 0..8 {page.start_video_preview(pack.items[0].id,&image,&poster);assert!(until(Duration::from_secs(4),||page.video_preview.borrow().is_some()));page.stop_video_preview();let _=until(Duration::from_millis(100),||false);}
        window.close();let _=until(Duration::from_millis(200),||false);heartbeat.remove();
        assert!(peak.get()<baseline+192,"Unbounded video descriptors: base {baseline}, peak {}",peak.get());
        assert!(gap.get()<Duration::from_millis(400),"Video picker froze for {:?}",gap.get());
        println!("Video grid48, hover8: descriptor baseline {baseline}, peak {}, max UI gap {:?}",peak.get(),gap.get());
    }

    #[test]
    #[ignore = "requires a native display, bubblewrap"]
    fn offscreen_tgs_drops_and_lazily_reopens_its_decoder() {
        gtk::init().unwrap();
        let path = std::path::PathBuf::from(
            std::env::var("MONOGRAM_TGS_FIXTURE").expect("real TGS fixture path"),
        );
        let bytes = std::fs::read(&path).unwrap();
        let mut attachment =
            crate::file_share::Attachment::bare("https://fixture.invalid/sticker.tgs").unwrap();
        attachment.size = Some(bytes.len() as u64);
        attachment
            .hashes
            .insert("sha-256".into(), openssl::sha::sha256(&bytes).to_vec());
        let verified = crate::downloads::verified_input(
            &path,
            &attachment,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let picture = gtk::Picture::new();
        picture.set_size_request(120, 120);
        content.append(&picture);
        let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        spacer.set_size_request(120, 800);
        content.append(&spacer);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&content)
            .min_content_height(140)
            .max_content_height(140)
            .build();
        let window = gtk::Window::builder()
            .child(&scroll)
            .default_width(180)
            .default_height(140)
            .build();
        let changes = Arc::new(AtomicUsize::new(0));
        let changed = changes.clone();
        picture.connect_notify_local(Some("paintable"), move |_, _| {
            changed.fetch_add(1, Ordering::Relaxed);
        });
        let spinner = gtk::Spinner::new();
        install_lottie(&picture, &spinner, &scroll, verified);
        window.present();
        assert!(until(Duration::from_secs(8), || changes
            .load(Ordering::Relaxed)
            >= 3));
        let adjustment = scroll.vadjustment();
        adjustment.set_value(adjustment.upper() - adjustment.page_size());
        let _ = until(Duration::from_millis(500), || false);
        let stopped = changes.load(Ordering::Relaxed);
        let _ = until(Duration::from_millis(250), || false);
        assert!(changes.load(Ordering::Relaxed) <= stopped + 1);
        adjustment.set_value(0.);
        assert!(until(Duration::from_secs(8), || {
            changes.load(Ordering::Relaxed) >= stopped + 3
        }));
        window.close();
    }
}

#[cfg(test)]
mod gif_native_tests {
    use super::*;
    use std::time::Instant;

    fn wait(mut ready: impl FnMut() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            for _ in 0..50 {
                if !context.pending() {
                    break;
                }
                context.iteration(false);
            }
            if ready() {
                return;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        assert!(ready(), "native GIF page did not settle");
    }
    fn children(widget: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
        let mut result = Vec::new();
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            result.push(current);
        }
        result
    }
    #[test]
    #[ignore = "requires an isolated native display, data roots and Secret Service"]
    fn gif_page_virtualizes_and_handles_keyless_paging() {
        let app = adw::Application::builder()
            .application_id("com.negzero.MonogramDesktop.GifFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let css = gtk::CssProvider::new();
        css.load_from_path(crate::widgets::asset("style.css"));
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let window = adw::ApplicationWindow::builder()
            .application(&app)
            .default_width(400)
            .default_height(700)
            .build();
        let context = glib::MainContext::default();
        let library = context
            .block_on(crate::gifs::Library::open("gif-native@fixture.invalid"))
            .unwrap();
        let page = GifLibraryPage::new(library.clone(), &window, std::rc::Weak::new(), |_| {
            panic!("fixture must not send")
        }, |_| panic!("fixture must not insert a link"));
        window.set_content(Some(&page.root));
        window.present();
        wait(|| page.add_key.is_visible());
        assert!(!page.configured.get());
        page.add_key.emit_clicked();
        wait(|| window.visible_dialog().is_some());
        assert_eq!(
            window
                .visible_dialog()
                .unwrap()
                .downcast::<adw::Dialog>()
                .unwrap()
                .title()
                .as_str(),
            "GIF Search"
        );
        window.visible_dialog().unwrap().close();
        assert!(!children(&page.root).iter().any(|child| {
            child.downcast_ref::<gtk::Button>().is_some_and(|button| {
                button.icon_name().as_deref() == Some("emblem-system-symbolic")
            })
        }));
        let path = std::path::PathBuf::from(std::env::var_os("XDG_CACHE_HOME").unwrap())
            .join("gif-fixture.gif");
        std::fs::write(&path,b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0\x3b").unwrap();
        let source = context
            .block_on(library.import_local(path, "Fixture GIF".into(), crate::gifs::Request::new()))
            .unwrap();
        let items = (0..2000)
            .map(|index| {
                let mut item = source.clone();
                if index > 0 {
                    item.id = format!("fixture-{index}");
                }
                item.title = format!("Tile {index}");
                item.preview.width = [40, 100, 160, 240, 400][index % 5];
                item.preview.height = 100;
                item
            })
            .collect();
        let start = Instant::now();
        page.render(items, false);
        wait(|| children(&page.grid).len() >= 4);
        assert!(
            start.elapsed() < Duration::from_millis(400),
            "first GIF controls took {:?}",
            start.elapsed()
        );
        let count = children(&page.grid).len();
        assert!(count < 100, "created {count} controls for 2000 items");
        wait(|| children(&page.grid).len() >= 8);
        for child in children(&page.grid) {
            assert!(child.width() >= 64 && child.height() >= 64);
            let overlay = child.downcast::<gtk::Overlay>().unwrap();
            assert!(
                children(&overlay)
                    .iter()
                    .any(|child| child.has_css_class("gif-favorite"))
            );
        }
        let first = children(&page.grid)
            .into_iter()
            .find_map(|child| {
                let overlay = child.downcast::<gtk::Overlay>().ok()?;
                let button = overlay.child()?.downcast::<gtk::Button>().ok()?;
                (button.tooltip_text().as_deref() == Some("Tile 0")).then(|| {
                    children(&overlay)
                        .into_iter()
                        .find_map(|child| child.downcast::<gtk::ToggleButton>().ok())
                        .unwrap()
                })
            })
            .unwrap();
        first.set_active(true);
        wait(|| first.is_sensitive());
        assert!(
            context
                .block_on(library.snapshot())
                .unwrap()
                .favorites
                .iter()
                .any(|item| item.id == source.id)
        );
        if let Some(path) = std::env::var_os("MONOGRAM_GIF_CAPTURE") {
            let snapshot = gtk::Snapshot::new();
            let paintable = gtk::WidgetPaintable::new(Some(&window));
            paintable.snapshot(&snapshot, window.width() as f64, window.height() as f64);
            let renderer = window.renderer().unwrap();
            renderer
                .render_texture(&snapshot.to_node().unwrap(), None)
                .save_to_png(path)
                .unwrap();
        }
        let start = Instant::now();
        page.scroll.vadjustment().set_value(12000.);
        wait(|| {
            children(&page.grid)
                .iter()
                .filter_map(|child| child.compute_bounds(&page.grid))
                .all(|bounds| bounds.y() > 10000.)
        });
        assert!(
            start.elapsed() < Duration::from_millis(400),
            "scroll feedback took {:?}",
            start.elapsed()
        );
        assert!(children(&page.grid).len() < 100);
        let previous = page.items.borrow().len();
        page.render(vec![source.clone()], true);
        assert_eq!(page.items.borrow().len(), previous, "duplicate append");
        // A pending provider page at the edge must start automatically, then stop
        // after a keyless error rather than repeatedly retrying while at the edge.
        page.offset.replace(Some("25".into()));
        page.scroll
            .vadjustment()
            .set_value(page.scroll.vadjustment().upper());
        page.maybe_load_more();
        assert!(page.request.borrow().is_some());
        wait(|| page.failed.get());
        assert!(page.add_key.is_visible());
        let serial = page.request_serial.get();
        page.maybe_load_more();
        assert_eq!(page.request_serial.get(), serial);
        page.offset.replace(None);
        page.failed.set(false);
        page.maybe_load_more();
        assert_eq!(
            page.request_serial.get(),
            serial,
            "exhausted grid requested again"
        );
        context
            .block_on(library.save_key(
                crate::gif_providers::Provider::Giphy,
                zeroize::Zeroizing::new("fixture-key-only".into()),
            ))
            .unwrap();
        for (offset, next) in [(0, Some("25")), (25, Some("50")), (50, None)] {
            let items = (0..2)
                .map(|index| {
                    let mut item = source.clone();
                    item.id = format!("page-{offset}-{index}");
                    item
                })
                .collect();
            context.block_on(library.fixture_cached_page(
                "fixture-key-only",
                "paging",
                (offset > 0).then(|| offset.to_string()),
                crate::gifs::Page {
                    items,
                    next: next.map(str::to_owned),
                    ..Default::default()
                },
            ));
        }
        page.query.replace("paging".into());
        page.load(false);
        wait(|| {
            page.items.borrow().len() == 6
                && page.offset.borrow().is_none()
                && page.request.borrow().is_none()
        });
        assert!(!page.failed.get());
        for (query, id) in [("old-query", "stale"), ("new-query", "fresh")] {
            let mut item = source.clone();
            item.id = id.into();
            context.block_on(library.fixture_cached_page(
                "fixture-key-only",
                query,
                None,
                crate::gifs::Page {
                    items: vec![item],
                    next: None,
                    ..Default::default()
                },
            ));
        }
        page.query.replace("old-query".into());
        page.load(false);
        page.query.replace("new-query".into());
        page.load(false);
        wait(|| page.request.borrow().is_none());
        assert_eq!(
            page.items
                .borrow()
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["fresh"]
        );
        println!(
            "GIF PAGING PASS three cached provider pages append automatically, then exhaust; stale query result rejected"
        );
        window.close();
        println!(
            "GIF NATIVE PASS keyless Add key, no gear, 2000-item viewport controls, overlay favorite persistence, <400ms first/scroll feedback, duplicate append and automatic paging/error/exhaustion guards"
        );
    }
    fn descendants(widget: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
        let mut found = Vec::new();
        let mut pending = vec![widget.clone().upcast::<gtk::Widget>()];
        while let Some(widget) = pending.pop() {
            pending.extend(children(&widget));
            found.push(widget);
        }
        found
    }
    fn drag_controls(root: &gtk::Widget) -> Vec<gtk::Widget> {
        let mut controls: Vec<_> = descendants(root)
            .into_iter()
            .filter(|widget| {
                widget.is_mapped()
                    && (0..widget.observe_controllers().n_items()).any(|i| {
                        widget
                            .observe_controllers()
                            .item(i)
                            .is_some_and(|controller| controller.is::<gtk::DragSource>())
                    })
            })
            .collect();
        controls.sort_by_key(|widget| {
            let bounds = widget.compute_bounds(root).unwrap();
            (bounds.y().round() as i32, bounds.x().round() as i32)
        });
        controls
    }
    fn capture_favorites(window: &adw::ApplicationWindow, name: &str) {
        if let Some(prefix) = std::env::var_os("MONOGRAM_FAVORITE_CAPTURE") {
            let snapshot = gtk::Snapshot::new();
            gtk::WidgetPaintable::new(Some(window)).snapshot(
                &snapshot,
                window.width() as f64,
                window.height() as f64,
            );
            if let Some(node) = snapshot.to_node() {
                window
                    .renderer()
                    .unwrap()
                    .render_texture(&node, None)
                    .save_to_png(format!("{}-{name}.png", prefix.to_string_lossy()))
                    .unwrap();
            }
        }
    }
    fn gif_rects(page: &GifLibraryPage) -> std::collections::HashMap<String, gtk::graphene::Rect> {
        let origin = page
            .grid
            .compute_point(&page.favorite_preview, &gtk::graphene::Point::new(0., 0.))
            .unwrap();
        let owner = page.library.account();
        let items = page.items.borrow();
        page.grid
            .visible_rects()
            .into_iter()
            .filter_map(|rect| {
                let item = items.get(rect.index)?;
                Some((
                    favorite_order::gif_key(owner, &item.id),
                    gtk::graphene::Rect::new(
                        origin.x() + rect.x as f32,
                        origin.y() + rect.y as f32,
                        rect.width as f32,
                        rect.height as f32,
                    ),
                ))
            })
            .collect()
    }
    fn gif_media_identity(page: &GifLibraryPage) -> (Vec<usize>, Vec<usize>, usize) {
        let widgets = descendants(&page.grid);
        let mut pictures: Vec<_> = widgets
            .iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::Picture>())
            .map(|picture| picture.as_ptr() as usize)
            .collect();
        let mut paintables: Vec<_> = widgets
            .iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::Picture>())
            .filter_map(gtk::Picture::paintable)
            .map(|paintable| paintable.as_ptr() as usize)
            .collect();
        pictures.sort_unstable();
        paintables.sort_unstable();
        let loading = widgets
            .iter()
            .filter(|widget| widget.has_css_class("loading"))
            .count();
        (pictures, paintables, loading)
    }
    fn physical_drag(
        window: &adw::ApplicationWindow,
        source: &gtk::Widget,
        target: &gtk::Widget,
        name: &str,
        cancel: bool,
    ) -> (
        std::thread::JoinHandle<()>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        let window_id = crate::native_input::command()
            .args([
                "search",
                "--onlyvisible",
                "--pid",
                &std::process::id().to_string(),
                "--name",
                "Monogram",
            ])
            .output()
            .unwrap();
        assert!(window_id.status.success());
        let window_id = String::from_utf8(window_id.stdout)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_owned();
        let center = |widget: &gtk::Widget| {
            let (x, y) = crate::native_input::point(widget, widget.width() as f32 / 2., widget.height() as f32 / 2.);
            (
                x.round() as i32,
                y.round() as i32,
            )
        };
        let (sx, sy) = center(source);
        let held = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, ty) = center(target);
        if std::env::var_os("MONOGRAM_FAVORITE_CAPTURE").is_some() {
            let window = window.clone();
            let ready = held.clone();
            let name = format!("{name}-held");
            glib::timeout_add_local(Duration::from_millis(10), move || {
                if !ready.load(std::sync::atomic::Ordering::Acquire) {
                    return glib::ControlFlow::Continue;
                }
                capture_favorites(&window, &name);
                glib::ControlFlow::Break
            });
        }
        let dragging = held.clone();
        let worker = std::thread::spawn(move || {
            let command = |args: &[String]| {
                assert!(
                    crate::native_input::command()
                        .args(args)
                        .status()
                        .unwrap()
                        .success()
                )
            };
            let motion = |x: i32, y: i32| {
                command(&[
                    "mousemove".into(),
                    "--sync".into(),
                    "--window".into(),
                    window_id.clone(),
                    x.to_string(),
                    y.to_string(),
                ])
            };
            motion(sx, sy);
            command(&["mousedown".into(), "1".into()]);
            std::thread::sleep(Duration::from_millis(100));
            for step in 1..=8 {
                motion(sx + (tx - sx) * step / 8, sy + (ty - sy) * step / 8);
                std::thread::sleep(Duration::from_millis(35));
            }
            std::thread::sleep(Duration::from_millis(100));
            dragging.store(true, std::sync::atomic::Ordering::Release);
            std::thread::sleep(Duration::from_millis(180));
            if cancel {
                command(&["key".into(), "Escape".into()]);
            }
            command(&["mouseup".into(), "1".into()]);
        });
        (worker, held)
    }
    fn physical_key(window: &adw::ApplicationWindow, widget: &gtk::Widget, key: &str) {
        assert!(widget.grab_focus());
        let window_id = crate::native_input::command()
            .args([
                "search",
                "--onlyvisible",
                "--pid",
                &std::process::id().to_string(),
                "--name",
                "Monogram",
            ])
            .output()
            .unwrap();
        let window_id = String::from_utf8(window_id.stdout)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_owned();
        let key = key.to_owned();
        let worker = std::thread::spawn(move || {
            assert!(
                crate::native_input::command()
                    .args(["key", "--window", &window_id, &key])
                    .status()
                    .unwrap()
                    .success()
            );
        });
        wait(|| worker.is_finished());
        worker.join().unwrap();
    }
    #[test]
    #[ignore = "requires private KWin Wayland, data roots and Secret Service"]
    fn favorite_drag_reorders_real_emoji_sticker_and_gif_views() {
        const OWNER: &str = "favorite-drag@fixture.invalid";
        let app = adw::Application::builder()
            .application_id("com.negzero.MonogramDesktop.FavoriteFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let css = gtk::CssProvider::new();
        css.load_from_path(crate::widgets::asset("style.css"));
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let ui = Ui::new(&app, false);
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        ui.store
            .save_account(&crate::model::Account {
                jid: OWNER.into(),
                host: String::new(),
                port: 5222,
                direct_tls: false,
            })
            .unwrap();
        let mut state = crate::model::State::live(OWNER, vec![]);
        state.active = state.chat_for("recipient@fixture.invalid").id.clone();
        ui.activate_state(state);
        ui.show_main();
        ui.store.set_emoji_favorite("❤️", true).unwrap();
        ui.store.set_emoji_favorite("😅", true).unwrap();
        ui.window.set_default_size(1400, 900);
        ui.window.present();
        ui.toggle_media();
        wait(|| {
            ui.pack_pages.borrow().len() == 2
                && ui.gif_page.borrow().is_some()
                && ui.favorite_orders.borrow().len() == 3
        });
        let context = glib::MainContext::default();
        let library = ui.pack_library.borrow().as_ref().unwrap().clone();
        context.block_on(async {
            for (kind, count) in [(Kind::Emoji, 1), (Kind::Stickers, 3)] {
                let inputs = (0..count)
                    .map(|index| crate::packs::Input {
                        path: crate::widgets::asset("icons/mobile-emoji/msg_emoji_cat.png"),
                        name: format!("Favorite {index}"),
                        emoji: "🐱".into(),
                    })
                    .collect();
                let pack = library
                    .create("Favorite drag".into(), kind, inputs, Job::new())
                    .await
                    .unwrap();
                for item in pack.items {
                    library
                        .mutate(crate::packs::Mutation::Favorite {
                            item: item.id,
                            value: true,
                        })
                        .await
                        .unwrap();
                }
            }
        });
        for page in ui.pack_pages.borrow().iter() {
            page.refresh();
        }
        let emoji = ui
            .pack_pages
            .borrow()
            .iter()
            .find(|page| page.kind == Kind::Emoji)
            .unwrap()
            .clone();
        let stickers = ui
            .pack_pages
            .borrow()
            .iter()
            .find(|page| page.kind == Kind::Stickers)
            .unwrap()
            .clone();
        wait(|| {
            emoji.favorite_keys.borrow().len() == 3 && stickers.favorite_keys.borrow().len() == 3
        });
        let mut expected = std::collections::HashMap::new();
        for (name, page, category) in [
            ("emoji", emoji.clone(), FavoriteKind::Emoji),
            ("stickers", stickers.clone(), FavoriteKind::Stickers),
        ] {
            ui.media_stack.set_visible_child_name(name);
            wait(|| {
                !ui.media_stack.is_transition_running()
                    && drag_controls(&page.root.clone().upcast()).len() == 3
            });
            let mut keys = page.favorite_keys.borrow().clone();
            let source = keys.remove(0);
            keys.push(source);
            let widgets = drag_controls(&page.root.clone().upcast());
            let (pointer, held) = physical_drag(&ui.window, &widgets[0], &widgets[2], name, false);
            wait(|| held.load(std::sync::atomic::Ordering::Acquire));
            let (distance, shifted, no_overlap) = page.favorite_preview.held_metrics().unwrap();
            assert!(distance > 20., "dragged {name} did not follow the pointer");
            assert!(
                shifted >= 2,
                "{name} neighbors did not shift before release"
            );
            assert!(no_overlap, "{name} shifted neighbors overlap");
            println!(
                "FAVORITE HELD {name}: source_delta={distance:.1}px shifted={shifted} no_overlap={no_overlap}"
            );
            wait(|| *page.favorite_keys.borrow() == keys && !ui.favorite_reorder_pending.get());
            pointer.join().unwrap();
            assert!(ui.composer_text().is_empty());
            assert!(ui.state.borrow().current().messages.is_empty());
            capture_favorites(&ui.window, name);
            expected.insert(category, keys);
            if name == "emoji" {
                let before = page.favorite_keys.borrow().clone();
                let widgets = drag_controls(&page.root.clone().upcast());
                let (cancelled, held) =
                    physical_drag(&ui.window, &widgets[0], &widgets[1], "emoji-cancel", true);
                wait(|| held.load(std::sync::atomic::Ordering::Acquire));
                wait(|| cancelled.is_finished());
                cancelled.join().unwrap();
                wait(|| !ui.favorite_reorder_pending.get());
                assert_eq!(
                    *page.favorite_keys.borrow(),
                    before,
                    "cancel saved a favorite move"
                );
                println!("FAVORITE CANCEL PASS Escape restored preview without saving");
                let mut keyboard = before.clone();
                keyboard.swap(0, 1);
                let controls = drag_controls(&page.root.clone().upcast());
                physical_key(&ui.window, &controls[0], "alt+Right");
                wait(|| {
                    *page.favorite_keys.borrow() == keyboard && !ui.favorite_reorder_pending.get()
                });
                let controls = drag_controls(&page.root.clone().upcast());
                physical_key(&ui.window, &controls[1], "alt+Left");
                wait(|| {
                    *page.favorite_keys.borrow() == before && !ui.favorite_reorder_pending.get()
                });
                println!("FAVORITE KEYBOARD PASS Alt+Right/Left reorder and restore");
            }
            println!(
                "FAVORITE DRAG PASS {name}: real pointer drag reorders production view without sending"
            );
        }
        let gif_library = ui.gif_library.borrow().as_ref().unwrap().clone();
        context.block_on(async {
            for index in 0..3 {
                let path = std::path::PathBuf::from(std::env::var_os("XDG_CACHE_HOME").unwrap())
                    .join(format!("favorite-{index}.gif"));
                let size = ["96x48", "48x96", "80x56"][index];
                assert!(
                    std::process::Command::new("convert")
                        .args(["-size", size, "xc:#4488aa", path.to_str().unwrap()])
                        .status()
                        .unwrap()
                        .success()
                );
                let item = gif_library
                    .import_local(
                        path,
                        format!("Favorite GIF {index}"),
                        crate::gifs::Request::new(),
                    )
                    .await
                    .unwrap();
                gif_library
                    .set_favorite(item, true, crate::gifs::Request::new())
                    .await
                    .unwrap();
            }
        });
        let gifs = ui.gif_page.borrow().as_ref().unwrap().clone();
        gifs.mode.set(GifMode::Favorites);
        gifs.show_saved();
        ui.media_stack.set_visible_child_name("gifs");
        wait(|| {
            !ui.media_stack.is_transition_running()
                && gifs.items.borrow().len() == 3
                && drag_controls(&gifs.root.clone().upcast()).len() == 3
                && gif_media_identity(&gifs).0.len() == 3
                && gif_media_identity(&gifs).2 == 0
        });
        capture_favorites(&ui.window, "gifs-before");
        let media_before = gif_media_identity(&gifs);
        let mut ids: Vec<_> = gifs
            .items
            .borrow()
            .iter()
            .map(|item| item.id.clone())
            .collect();
        let source = ids.remove(0);
        ids.push(source);
        let widgets = drag_controls(&gifs.root.clone().upcast());
        let (pointer, held) = physical_drag(&ui.window, &widgets[0], &widgets[2], "gifs", false);
        wait(|| held.load(std::sync::atomic::Ordering::Acquire));
        let (distance, shifted, no_overlap) = gifs.favorite_preview.held_metrics().unwrap();
        let held_neighbors = gifs.favorite_preview.held_neighbors().unwrap();
        assert!(distance > 20., "dragged GIF did not follow the pointer");
        assert!(shifted >= 2, "GIF neighbors did not shift before release");
        assert!(no_overlap, "varied GIF neighbors overlap");
        println!(
            "FAVORITE HELD gifs: source_delta={distance:.1}px shifted={shifted} no_overlap={no_overlap}"
        );
        wait(|| {
            gifs.items
                .borrow()
                .iter()
                .map(|item| item.id.clone())
                .collect::<Vec<_>>()
                == ids
                && !ui.favorite_reorder_pending.get()
        });
        pointer.join().unwrap();
        wait(|| {
            let settled = gif_rects(&gifs);
            held_neighbors.iter().all(|(key, held)| {
                settled.get(key).is_some_and(|final_rect| {
                    (held.x() - final_rect.x()).abs() <= 1.
                        && (held.y() - final_rect.y()).abs() <= 1.
                        && (held.width() - final_rect.width()).abs() <= 1.
                        && (held.height() - final_rect.height()).abs() <= 1.
                })
            })
        });
        let media_after = gif_media_identity(&gifs);
        assert_eq!(media_after.0, media_before.0, "GIF picture widgets rebuilt");
        assert_eq!(media_after.1, media_before.1, "GIF paintables restarted");
        assert_eq!(
            media_after.2, 0,
            "GIF reorder restarted loading placeholders"
        );
        assert!(ui.attachments.borrow().is_empty());
        assert!(ui.composer_text().is_empty());
        assert!(ui.state.borrow().current().messages.is_empty());
        capture_favorites(&ui.window, "gifs");
        println!(
            "FAVORITE GIF LAYOUT PASS held neighbors match settled Galeria rects within 1px; mounted pictures/paintables retained and no loading restarted"
        );
        let saved = context.block_on(gif_library.snapshot()).unwrap();
        assert_eq!(saved.favorites.len(), 3);
        assert!(saved.recents.is_empty());
        ui.load_favorite_orders();
        wait(|| ui.favorite_orders.borrow().len() == 3);
        assert_eq!(
            *emoji.favorite_keys.borrow(),
            expected[&FavoriteKind::Emoji]
        );
        assert_eq!(
            *stickers.favorite_keys.borrow(),
            expected[&FavoriteKind::Stickers]
        );
        assert_eq!(
            gifs.items
                .borrow()
                .iter()
                .map(|item| item.id.clone())
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(ui.store.emoji_preferences().unwrap().favorites.len(), 2);
        let snapshot = context.block_on(library.snapshot()).unwrap();
        assert_eq!(snapshot.favorites.len(), 4);
        assert!(snapshot.recent.is_empty());
        ui.media_stack.set_visible_child_name("emoji");
        wait(|| {
            !ui.media_stack.is_transition_running()
                && drag_controls(&emoji.root.clone().upcast()).len() == 3
        });
        let before = emoji.favorite_keys.borrow().clone();
        let widgets = drag_controls(&emoji.root.clone().upcast());
        let (fenced, held) =
            physical_drag(&ui.window, &widgets[0], &widgets[1], "account-fence", false);
        wait(|| held.load(std::sync::atomic::Ordering::Acquire));
        ui.generation.set(ui.generation.get().wrapping_add(1));
        ui.state.borrow_mut().account = "changed@fixture.invalid".into();
        wait(|| fenced.is_finished());
        fenced.join().unwrap();
        assert_eq!(
            *emoji.favorite_keys.borrow(),
            before,
            "account change saved a stale drag"
        );
        assert!(!ui.favorite_reorder_pending.get());
        println!("FAVORITE FENCE PASS account/generation change rejected held drop");
        ui.window.close();
        println!(
            "FAVORITE DRAG PASS GIFs and actual database reload: membership and recents unchanged, no attachment staged"
        );
    }
}

#[cfg(test)]
mod lottie_queue_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn settle(milliseconds: u64) {
        let context = glib::MainContext::default();
        let until = std::time::Instant::now() + Duration::from_millis(milliseconds);
        while std::time::Instant::now() < until {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// A window with `count` 4 px pictures in a grid, all inside the visible area.
    fn grid(count: usize) -> (gtk::Window, gtk::ScrolledWindow, Vec<gtk::Picture>, gtk::Spinner) {
        gtk::init().expect("display");
        let grid = gtk::Grid::new();
        let mut pictures = Vec::new();
        for index in 0..count {
            let picture = gtk::Picture::new();
            picture.set_size_request(4, 4);
            grid.attach(&picture, (index % 10) as i32, (index / 10) as i32, 1, 1);
            pictures.push(picture);
        }
        let scroll = gtk::ScrolledWindow::builder().child(&grid).build();
        let window = gtk::Window::builder().default_width(300).default_height(300).child(&scroll).build();
        window.present();
        settle(300);
        (window, scroll, pictures, gtk::Spinner::new())
    }

    fn counting_source(calls: &Arc<AtomicUsize>) -> LottieSource {
        let calls = calls.clone();
        Arc::new(move || {
            calls.fetch_add(1, Ordering::SeqCst);
            Err("a test source that opens nothing")
        })
    }

    /// Take every decoder slot so later starts have to queue, as they do while a pack scrolls.
    fn hold_all_slots() -> Vec<tokio::sync::OwnedSemaphorePermit> {
        let held = Rc::new(RefCell::new(Vec::new()));
        for _ in 0..4 {
            let held = held.clone();
            glib::spawn_future_local(async move {
                held.borrow_mut().push(lottie_permit().await);
            });
        }
        settle(100);
        assert_eq!(held.borrow().len(), 4, "all four slots are taken");
        Rc::try_unwrap(held).ok().unwrap().into_inner()
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn tiles_that_scrolled_away_while_queued_are_skipped_so_the_ones_in_view_are_not_held_up() {
        let (_window, scroll, pictures, spinner) = grid(50);
        let calls = Arc::new(AtomicUsize::new(0));
        let slots = hold_all_slots();
        let serials: Vec<Rc<Cell<u64>>> = pictures.iter().map(|_| Rc::new(Cell::new(0))).collect();
        for (picture, serial) in pictures.iter().zip(&serials) {
            start_lottie(picture, &spinner, &scroll, counting_source(&calls), serial.clone());
        }
        // A quick jump to the end: all but the last tile are unmapped again, which is what bumps
        // the serial, while their decodes are still waiting for a slot.
        for serial in &serials[..49] {
            serial.set(serial.get().wrapping_add(1));
        }
        drop(slots);
        settle(800);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "only the tile still on screen opened its sticker, not all 50");
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn a_tile_that_is_still_wanted_is_not_skipped_and_starts_as_soon_as_a_slot_frees() {
        let (_window, scroll, pictures, spinner) = grid(8);
        let calls = Arc::new(AtomicUsize::new(0));
        let slots = hold_all_slots();
        let serials: Vec<Rc<Cell<u64>>> = pictures.iter().map(|_| Rc::new(Cell::new(0))).collect();
        for (picture, serial) in pictures.iter().zip(&serials) {
            start_lottie(picture, &spinner, &scroll, counting_source(&calls), serial.clone());
        }
        settle(100);
        assert_eq!(calls.load(Ordering::SeqCst), 0, "nothing opens while every slot is busy");
        drop(slots);
        settle(800);
        assert_eq!(calls.load(Ordering::SeqCst), 8, "every tile that stayed in view got its turn");
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn a_tile_that_was_destroyed_while_waiting_does_not_open_anything() {
        let (window, scroll, pictures, spinner) = grid(4);
        let calls = Arc::new(AtomicUsize::new(0));
        let slots = hold_all_slots();
        let serial = Rc::new(Cell::new(0));
        start_lottie(&pictures[0], &spinner, &scroll, counting_source(&calls), serial);
        // Take the whole tree down: the window lets go of the scroller, and nothing else holds it.
        window.set_child(gtk::Widget::NONE);
        drop(pictures);
        drop(scroll);
        settle(100);
        drop(slots);
        settle(500);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[gtk::test]
    #[ignore = "requires a native display"]
    fn a_tile_beyond_the_edge_waits_for_view_instead_of_taking_a_slot_ahead_of_visible_ones() {
        gtk::init().expect("display");
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let mut pictures = Vec::new();
        for _ in 0..40 {
            let picture = gtk::Picture::new();
            picture.set_size_request(60, 60);
            column.append(&picture);
            pictures.push(picture);
        }
        let scroll = gtk::ScrolledWindow::builder().child(&column).build();
        let window = gtk::Window::builder().default_width(200).default_height(200).child(&scroll).build();
        window.present();
        settle(300);
        let spinner = gtk::Spinner::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let far = Rc::new(Cell::new(0));
        start_lottie(&pictures[39], &spinner, &scroll, counting_source(&calls), far);
        settle(600);
        assert_eq!(calls.load(Ordering::SeqCst), 0, "the 40th tile is far below the view and opens nothing yet");
        let near = Rc::new(Cell::new(0));
        start_lottie(&pictures[0], &spinner, &scroll, counting_source(&calls), near);
        settle(600);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the tile in view opens at once");
    }
}
