//! Plays a chat video in the media viewer while it is still downloading.
//!
//! The file is decoded by the confined `monogram-video-preview` helper (`video_preview_run`); this
//! process only receives raw I420 frames and S16LE samples, which it hands to a pipeline with
//! fixed caps: `appsrc ! videoconvert ! gtk4paintablesink` and, with sound,
//! `appsrc ! audioconvert ! audioresample ! volume ! <audio sink>`.
//!
//! One reader thread owns the `VideoPreview` and blocks in `next()`, pushing frames and samples
//! straight into the `appsrc`s (`block=true`, so a full queue holds the helper). The rest goes to
//! the main thread through a channel that a 100 ms tick drains; the same tick announces newly
//! downloaded byte ranges with the `Control` half. When the download is `Ready` (authenticated),
//! the viewer's verified player takes over at the same position and the helper is stopped.
//!
//! See `docs/superpowers/specs/2026-12-10-progressive-video-design.md`.
use crate::downloads::{Status, TailState};
use crate::file_share::Attachment;
use crate::ui::Ui;
use crate::video_preview_run::{self as run, Container, Control, VideoPreview};
use crate::video_records::{Header, Record};
use adw::prelude::*;
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gtk::{gdk, glib};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(100);
/// Each `appsrc` holds at most this much; when full, the reader stops reading the helper.
const MAX_QUEUE_BYTES: u64 = 64 * 1024 * 1024;
const LOW_WATER_NS: u64 = 500_000_000;
const HIGH_WATER_NS: u64 = 2_000_000_000;
const SEEK_DEBOUNCE: Duration = Duration::from_millis(150);
const RESTART_LIMIT: usize = 5;
const RESTART_WINDOW: Duration = Duration::from_secs(10);
/// No header this long while bytes keep arriving: the helper cannot play this file.
const HEADER_TIMEOUT: Duration = Duration::from_secs(30);
/// Waiting this long for bytes that were already announced.
const WAITING_TIMEOUT: Duration = Duration::from_secs(30);
/// Output this far behind the clock...
const BEHIND: Duration = Duration::from_secs(3);
/// ...for this long: decoding is too slow for this machine.
const BEHIND_FOR: Duration = Duration::from_secs(10);
/// How long the handover waits for the verified player before giving up on a smooth one.
const HANDOVER_LIMIT: Duration = Duration::from_secs(8);
const PCM_BYTES_PER_SECOND: u64 = 48_000 * 4;
const NONE: u64 = u64::MAX;

/// What the download has, as seen by the player.
pub enum Feed {
    /// Still downloading: these plaintext ranges are in the `.part`.
    Ranges(Vec<(u64, u64)>),
    /// Downloaded and authenticated.
    Complete,
    /// Failed, cancelled, or the account changed.
    Gone,
}

/// Why progressive playback stopped; the viewer then shows the download as it does today.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// The layout needs a tail that is not available.
    AfterDownload,
    /// Decoding cannot keep up.
    TooHeavy,
    /// Anything else: the download's own status is shown.
    Status,
}
impl Fallback {
    pub fn text(self) -> Option<&'static str> {
        match self {
            Self::AfterDownload => Some("Plays when the download finishes"),
            Self::TooHeavy => Some("Too heavy to play while downloading"),
            Self::Status => None,
        }
    }
}

/// The state the verified player inherits.
#[derive(Clone, Copy, Debug)]
pub struct Carry {
    pub position_ms: u64,
    pub paused: bool,
    pub volume: f64,
    pub muted: bool,
}
impl Carry {
    /// Give `media` the volume, mute and paused state, and the position if it is not there yet.
    pub fn apply(&self, media: &gtk::MediaStream) {
        media.set_volume(self.volume);
        media.set_muted(self.muted);
        let at = (media.timestamp().max(0) / 1000) as u64;
        if at.abs_diff(self.position_ms) > 500 && media.is_prepared() && !media.is_seeking() {
            media.seek(self.position_ms as i64 * 1000);
        }
        if self.paused {
            media.pause();
        } else {
            media.play();
        }
    }
}

pub enum Step {
    Pending,
    Ready(Carry),
}

enum Event {
    Started(Control),
    Header(Header),
    Playable(u64),
    Waiting(u64),
    Ended(Result<(), run::Error>),
}

struct Sinks {
    video: gst_app::AppSrc,
    audio: Option<gst_app::AppSrc>,
}

/// The end of what was pushed, in nanoseconds of pipeline time; `NONE` before anything.
struct Pushed {
    video: AtomicU64,
    audio: AtomicU64,
}

struct Output {
    pipeline: gst::Pipeline,
    sinks: Sinks,
    paintable: gdk::Paintable,
    volume: Option<gst::Element>,
    /// The state last asked for.
    playing: bool,
}

/// One run of the helper, from `start_ms`.
struct Session {
    start_ms: u64,
    control: Option<Control>,
    events: mpsc::Receiver<Event>,
    reply: Option<mpsc::Sender<Option<Sinks>>>,
    output: Option<Output>,
    pushed: Arc<Pushed>,
    sent: Vec<(u64, u64)>,
    done_sent: bool,
    header: Option<Header>,
    /// Time spent without a header while bytes were arriving.
    header_wait: Duration,
    last_bytes: Instant,
    waiting: Option<(u64, Instant, (u64, u64))>,
    /// The helper finished its output.
    ended: bool,
    eos: bool,
    played: bool,
}

impl Session {
    fn start(part: &Path, container: Container, start_ms: u64) -> Self {
        let (events, receiver) = mpsc::channel();
        let (reply, replies) = mpsc::channel();
        let pushed = Arc::new(Pushed { video: AtomicU64::new(NONE), audio: AtomicU64::new(NONE) });
        let (part, shared) = (part.to_path_buf(), pushed.clone());
        std::thread::spawn(move || {
            let mut preview = match VideoPreview::start(&part, container, start_ms) {
                Ok(preview) => preview,
                Err(error) => {
                    let _ = events.send(Event::Ended(Err(error)));
                    return;
                }
            };
            let Some(control) = preview.control() else {
                let _ = events.send(Event::Ended(Err(run::Error::Spawn)));
                return;
            };
            if events.send(Event::Started(control)).is_ok() {
                read(preview, &events, &replies, start_ms.saturating_mul(1_000_000), &shared);
            }
        });
        Self {
            start_ms,
            control: None,
            events: receiver,
            reply: Some(reply),
            output: None,
            pushed,
            sent: Vec::new(),
            done_sent: false,
            header: None,
            header_wait: Duration::ZERO,
            last_bytes: Instant::now(),
            waiting: None,
            ended: false,
            eos: false,
            played: false,
        }
    }

    fn pushed(&self) -> (u64, u64) {
        (self.pushed.video.load(Ordering::SeqCst), self.pushed.audio.load(Ordering::SeqCst))
    }

    /// Pipeline time played, in nanoseconds.
    fn played_ns(&self) -> u64 {
        self.output
            .as_ref()
            .and_then(|output| output.pipeline.query_position::<gst::ClockTime>())
            .map_or(0, |position| position.nseconds())
    }

    /// How much is pushed beyond the playing position.
    fn queued_ns(&self) -> u64 {
        let (video, audio) = self.pushed();
        let has_audio = self.header.is_some_and(|header| header.has_audio);
        let end = if has_audio { video.min(audio) } else { video };
        if end == NONE {
            return 0;
        }
        end.saturating_sub(self.played_ns())
    }

    fn queue_full(&self) -> bool {
        self.output.as_ref().is_some_and(|output| {
            let full = |source: &gst_app::AppSrc| source.current_level_bytes() >= MAX_QUEUE_BYTES * 9 / 10;
            full(&output.sinks.video) || output.sinks.audio.as_ref().is_some_and(full)
        })
    }

    fn set_playing(&mut self, playing: bool) {
        if let Some(output) = self.output.as_mut().filter(|output| output.playing != playing) {
            output.playing = playing;
            let state = if playing { gst::State::Playing } else { gst::State::Paused };
            let _ = output.pipeline.set_state(state);
            self.played |= playing;
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Stopping the pipeline wakes a reader blocked in `push_buffer`; `abort` (and closing
        // stdin) ends the helper, which wakes a reader blocked in `next()`.
        if let Some(output) = self.output.take() {
            let _ = output.pipeline.set_state(gst::State::Null);
        }
        self.reply.take();
        if let Some(mut control) = self.control.take() {
            control.abort();
        }
    }
}

/// The reader thread: records into the `appsrc`s, everything else to the main thread.
fn read(
    mut preview: VideoPreview,
    events: &mpsc::Sender<Event>,
    replies: &mpsc::Receiver<Option<Sinks>>,
    start_ns: u64,
    pushed: &Pushed,
) {
    let mut sinks: Option<Sinks> = None;
    loop {
        let record = match preview.next() {
            Ok(Some(record)) => record,
            Ok(None) => {
                let result = preview.finish();
                if let Some(sinks) = &sinks {
                    let _ = sinks.video.end_of_stream();
                    if let Some(audio) = &sinks.audio {
                        let _ = audio.end_of_stream();
                    }
                }
                let _ = events.send(Event::Ended(result));
                return;
            }
            // A record that does not fit: dropping the preview kills the helper.
            Err(_) => {
                let _ = events.send(Event::Ended(Err(run::Error::Failed)));
                return;
            }
        };
        match record {
            Record::Header(header) => {
                if events.send(Event::Header(header)).is_err() {
                    return;
                }
                match replies.recv() {
                    Ok(Some(built)) => sinks = Some(built),
                    _ => return,
                }
            }
            Record::Video { pts_ns, frame } => {
                let Some(sinks) = &sinks else { continue };
                let pts = pts_ns.saturating_sub(start_ns);
                if push(&sinks.video, frame, pts, None).is_err() {
                    return;
                }
                pushed.video.store(pts, Ordering::SeqCst);
            }
            Record::Audio { pts_ns, pcm } => {
                let Some(audio) = sinks.as_ref().and_then(|sinks| sinks.audio.as_ref()) else { continue };
                let pts = pts_ns.saturating_sub(start_ns);
                let duration = pcm.len() as u64 * 1_000_000_000 / PCM_BYTES_PER_SECOND;
                if push(audio, pcm, pts, Some(duration)).is_err() {
                    return;
                }
                pushed.audio.store(pts + duration, Ordering::SeqCst);
            }
            Record::Playable { ms } => {
                if events.send(Event::Playable(ms)).is_err() {
                    return;
                }
            }
            Record::Waiting { offset } => {
                if events.send(Event::Waiting(offset)).is_err() {
                    return;
                }
            }
        }
    }
}

fn push(source: &gst_app::AppSrc, bytes: Vec<u8>, pts_ns: u64, duration_ns: Option<u64>) -> Result<(), gst::FlowError> {
    let mut buffer = gst::Buffer::from_mut_slice(bytes);
    {
        let buffer = buffer.get_mut().expect("a new buffer is writable");
        buffer.set_pts(gst::ClockTime::from_nseconds(pts_ns));
        if let Some(duration) = duration_ns {
            buffer.set_duration(gst::ClockTime::from_nseconds(duration));
        }
    }
    source.push_buffer(buffer).map(|_| ())
}

fn appsrc(caps: gst::Caps) -> Option<gst_app::AppSrc> {
    let source = gst::ElementFactory::make("appsrc").build().ok()?.downcast::<gst_app::AppSrc>().ok()?;
    source.set_caps(Some(&caps));
    source.set_format(gst::Format::Time);
    source.set_block(true);
    source.set_max_bytes(MAX_QUEUE_BYTES);
    source.set_property("is-live", false);
    Some(source)
}

/// The pipeline for `header`. Main thread: the sink's paintable belongs to this thread.
fn build_output(header: &Header, audio_sink: &str) -> Option<Output> {
    gst::init().ok()?;
    let video_caps = gst::Caps::builder("video/x-raw")
        .field("format", "I420")
        .field("width", header.width as i32)
        .field("height", header.height as i32)
        .field("framerate", gst::Fraction::new(0, 1))
        .build();
    let video = appsrc(video_caps)?;
    let convert = gst::ElementFactory::make("videoconvert").build().ok()?;
    let sink = gst::ElementFactory::make("gtk4paintablesink").build().ok()?;
    let paintable = sink.property::<gdk::Paintable>("paintable");
    // NULL -> READY makes the sink call back into this thread; do it here, never from a
    // streaming thread (see native/video_player.c).
    sink.set_state(gst::State::Ready).ok()?;
    let pipeline = gst::Pipeline::new();
    let video_elements = [video.upcast_ref::<gst::Element>(), &convert, &sink];
    pipeline.add_many(video_elements).ok()?;
    gst::Element::link_many(video_elements).ok()?;
    let (mut audio, mut volume) = (None, None);
    if header.has_audio {
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("rate", 48_000i32)
            .field("channels", 2i32)
            .field("layout", "interleaved")
            .build();
        let source = appsrc(caps)?;
        let convert = gst::ElementFactory::make("audioconvert").build().ok()?;
        let resample = gst::ElementFactory::make("audioresample").build().ok()?;
        let gain = gst::ElementFactory::make("volume").build().ok()?;
        let output = gst::ElementFactory::make(audio_sink).build().ok()?;
        if audio_sink == "fakesink" {
            output.set_property("sync", true);
        }
        let elements = [source.upcast_ref::<gst::Element>(), &convert, &resample, &gain, &output];
        pipeline.add_many(elements).ok()?;
        gst::Element::link_many(elements).ok()?;
        audio = Some(source);
        volume = Some(gain);
    }
    pipeline.set_state(gst::State::Paused).ok()?;
    Some(Output { pipeline, sinks: Sinks { video, audio }, paintable, volume, playing: false })
}

struct Handover {
    started: Instant,
    seeked: bool,
    carry: Carry,
}

/// The controls shown under the picture until the handover.
struct Controls {
    root: gtk::Box,
    play: gtk::Button,
    scale: gtk::Scale,
    time: gtk::Label,
    spinner: adw::Spinner,
    mute: gtk::ToggleButton,
}

fn accessible(widget: &impl IsA<gtk::Accessible>, label: &str) {
    widget.update_property(&[gtk::accessible::Property::Label(label)]);
}

fn clock(ms: u64) -> String {
    let seconds = ms / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

impl Controls {
    fn new() -> Self {
        let play = gtk::Button::from_icon_name("media-playback-pause-symbolic");
        play.add_css_class("flat");
        play.add_css_class("circular");
        play.set_tooltip_text(Some("Pause"));
        accessible(&play, "Pause");
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0., 1., 1000.);
        scale.set_hexpand(true);
        scale.set_draw_value(false);
        scale.set_show_fill_level(true);
        scale.set_restrict_to_fill_level(true);
        scale.set_fill_level(0.);
        scale.set_visible(false);
        accessible(&scale, "Position");
        let time = gtk::Label::new(Some("0:00"));
        time.add_css_class("numeric");
        time.add_css_class("caption");
        let spinner = adw::Spinner::new();
        spinner.set_tooltip_text(Some("Buffering"));
        accessible(spinner.upcast_ref::<gtk::Widget>(), "Buffering");
        let mute = gtk::ToggleButton::new();
        mute.set_icon_name("audio-volume-high-symbolic");
        mute.add_css_class("flat");
        mute.add_css_class("circular");
        mute.set_tooltip_text(Some("Mute"));
        accessible(&mute, "Mute");
        mute.set_visible(false);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.append(&play);
        row.append(&scale);
        row.append(&time);
        row.append(&spinner);
        row.append(&mute);
        let subtitle = gtk::Label::new(Some("Not verified yet"));
        subtitle.add_css_class("caption");
        subtitle.add_css_class("dimmed");
        subtitle.set_tooltip_text(Some("The download is checked when it finishes"));
        let root = gtk::Box::new(gtk::Orientation::Vertical, 2);
        root.add_css_class("osd");
        root.add_css_class("toolbar");
        root.set_valign(gtk::Align::End);
        root.set_margin_start(12);
        root.set_margin_end(12);
        root.set_margin_bottom(12);
        root.append(&row);
        root.append(&subtitle);
        root.update_property(&[
            gtk::accessible::Property::Label("Video playback"),
            gtk::accessible::Property::Description("Not verified yet"),
        ]);
        Self { root, play, scale, time, spinner, mute }
    }
}

/// Plays a `.part` file while it grows. Dropping it stops the helper and the pipeline.
pub struct ProgressivePlayer {
    part: PathBuf,
    container: Container,
    source: Box<dyn Fn() -> Feed>,
    picture: gtk::Picture,
    audio_sink: &'static str,
    controls: Controls,
    session: RefCell<Option<Session>>,
    /// What the user asked for.
    want_play: Cell<bool>,
    buffering: Cell<bool>,
    /// Held paused while the verified player seeks.
    frozen: Cell<bool>,
    duration_ms: Cell<u64>,
    playable_ms: Cell<u64>,
    /// Shown while no pipeline position is available (starting, seeking).
    position_ms: Cell<u64>,
    volume: Cell<f64>,
    muted: Cell<bool>,
    complete: Cell<bool>,
    fallback: Cell<Option<Fallback>>,
    seek_target: Cell<Option<u64>>,
    seek_generation: Cell<u64>,
    seek_blocked: Cell<bool>,
    restarts: RefCell<VecDeque<Instant>>,
    behind: Cell<Duration>,
    behind_since: Cell<Option<Instant>>,
    last_tick: Cell<Instant>,
    handover: RefCell<Option<Handover>>,
    tick: RefCell<Option<glib::SourceId>>,
}

impl ProgressivePlayer {
    /// Starts playing `part` from the beginning. `source` says what the download has; it is
    /// polled every 100 ms. Frames are drawn in `picture`.
    pub fn new(
        part: PathBuf,
        container: Container,
        source: impl Fn() -> Feed + 'static,
        picture: &gtk::Picture,
        audio_sink: &'static str,
    ) -> Rc<Self> {
        let player = Rc::new(Self {
            session: RefCell::new(Some(Session::start(&part, container, 0))),
            part,
            container,
            source: Box::new(source),
            picture: picture.clone(),
            audio_sink,
            controls: Controls::new(),
            want_play: Cell::new(true),
            buffering: Cell::new(true),
            frozen: Cell::new(false),
            duration_ms: Cell::new(0),
            playable_ms: Cell::new(0),
            position_ms: Cell::new(0),
            volume: Cell::new(1.),
            muted: Cell::new(false),
            complete: Cell::new(false),
            fallback: Cell::new(None),
            seek_target: Cell::new(None),
            seek_generation: Cell::new(0),
            seek_blocked: Cell::new(false),
            restarts: RefCell::new(VecDeque::new()),
            behind: Cell::new(Duration::ZERO),
            behind_since: Cell::new(None),
            last_tick: Cell::new(Instant::now()),
            handover: RefCell::new(None),
            tick: RefCell::new(None),
        });
        player.connect_controls();
        let weak = Rc::downgrade(&player);
        let tick = glib::timeout_add_local(TICK, move || {
            let Some(player) = weak.upgrade() else { return glib::ControlFlow::Break };
            player.tick();
            if player.fallback.get().is_some() {
                player.tick.borrow_mut().take();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        player.tick.replace(Some(tick));
        player.refresh();
        player
    }

    fn connect_controls(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.controls.play.connect_clicked(move |_| {
            if let Some(player) = weak.upgrade() {
                player.toggle();
            }
        });
        let weak = Rc::downgrade(self);
        self.controls.scale.connect_change_value(move |_, _, value| {
            if let Some(player) = weak.upgrade() {
                player.seek(value.max(0.) as u64);
            }
            glib::Propagation::Stop
        });
        let weak = Rc::downgrade(self);
        self.controls.mute.connect_toggled(move |button| {
            if let Some(player) = weak.upgrade() {
                player.set_muted(button.is_active());
            }
        });
    }

    /// The controls widget, to be placed over the picture.
    pub fn controls(&self) -> &gtk::Box {
        &self.controls.root
    }
    pub fn fallback(&self) -> Option<Fallback> {
        self.fallback.get()
    }
    pub fn header(&self) -> Option<Header> {
        self.session.borrow().as_ref().and_then(|session| session.header)
    }
    #[cfg(test)]
    fn playable_ms(&self) -> u64 {
        self.playable_ms.get()
    }
    #[cfg(test)]
    fn duration_ms(&self) -> u64 {
        self.duration_ms.get()
    }

    /// Position in milliseconds into the file.
    pub fn position_ms(&self) -> u64 {
        if self.seek_target.get().is_some() {
            return self.position_ms.get();
        }
        let session = self.session.borrow();
        let position = match session.as_ref() {
            Some(session) if session.output.is_some() => session.start_ms + session.played_ns() / 1_000_000,
            _ => self.position_ms.get(),
        };
        match self.duration_ms.get() {
            0 => position,
            duration => position.min(duration),
        }
    }

    pub fn toggle(self: &Rc<Self>) {
        let ended = self.session.borrow().as_ref().is_some_and(|session| session.eos);
        if ended {
            self.want_play.set(true);
            self.restart(0);
        } else {
            self.want_play.set(!self.want_play.get());
        }
        self.apply_state();
        self.refresh();
    }
    pub fn set_muted(&self, muted: bool) {
        self.muted.set(muted);
        self.apply_volume();
        self.refresh();
    }
    fn apply_volume(&self) {
        if let Some(gain) = self.session.borrow().as_ref().and_then(|session| session.output.as_ref()).and_then(|output| output.volume.as_ref()) {
            gain.set_property("volume", self.volume.get());
            gain.set_property("mute", self.muted.get());
        }
    }

    /// Seek, clamped to what is playable. Restarts the helper after 150 ms without another seek.
    /// Returns where playback will resume.
    pub fn seek(self: &Rc<Self>, ms: u64) -> u64 {
        let mut target = ms.min(self.playable_ms.get());
        if self.duration_ms.get() > 0 {
            target = target.min(self.duration_ms.get());
        }
        self.seek_target.set(Some(target));
        self.position_ms.set(target);
        self.buffering.set(true);
        self.apply_state();
        let generation = self.seek_generation.get() + 1;
        self.seek_generation.set(generation);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(SEEK_DEBOUNCE, move || {
            if let Some(player) = weak.upgrade().filter(|player| player.seek_generation.get() == generation) {
                player.pending_seek();
            }
        });
        self.refresh();
        target
    }

    /// Restart for the pending seek if the restart budget allows; otherwise the tick retries.
    fn pending_seek(self: &Rc<Self>) {
        let Some(target) = self.seek_target.get() else { return };
        let now = Instant::now();
        {
            let mut restarts = self.restarts.borrow_mut();
            while restarts.front().is_some_and(|at| now.duration_since(*at) > RESTART_WINDOW) {
                restarts.pop_front();
            }
            if restarts.len() >= RESTART_LIMIT {
                self.seek_blocked.set(true);
                return;
            }
            restarts.push_back(now);
        }
        self.seek_blocked.set(false);
        self.seek_target.set(None);
        self.restart(target);
    }

    fn restart(&self, start_ms: u64) {
        if self.fallback.get().is_some() {
            return;
        }
        // Keep the last frame on screen while the helper starts again.
        if let Some(poster) = self.paintable() {
            self.picture.set_paintable(Some(&poster.current_image()));
        }
        self.session.take();
        self.position_ms.set(start_ms);
        self.buffering.set(true);
        self.behind.set(Duration::ZERO);
        self.behind_since.set(None);
        self.session.replace(Some(Session::start(&self.part, self.container, start_ms)));
    }

    fn paintable(&self) -> Option<gdk::Paintable> {
        self.session.borrow().as_ref().and_then(|session| session.output.as_ref()).map(|output| output.paintable.clone())
    }

    fn apply_state(&self) {
        let play = self.want_play.get() && !self.buffering.get() && !self.frozen.get() && self.seek_target.get().is_none();
        if let Some(session) = self.session.borrow_mut().as_mut() {
            if !session.eos {
                session.set_playing(play);
            }
        }
    }

    /// Stop for good; the viewer then shows the download as it does today.
    fn fall_back(&self, why: Fallback) {
        if self.fallback.get().is_some() {
            return;
        }
        self.fallback.set(Some(why));
        self.session.take();
    }

    /// Every 100 ms: drain the reader's events, announce new bytes, buffer, and watch for stalls.
    fn tick(self: &Rc<Self>) {
        if self.fallback.get().is_some() {
            return;
        }
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_tick.replace(now));
        let feed = (self.source)();
        if matches!(feed, Feed::Gone) {
            self.fall_back(Fallback::Status);
            return;
        }
        if matches!(feed, Feed::Complete) {
            self.complete.set(true);
        }
        if self.seek_blocked.get() {
            // A seek held back by the restart limit.
            self.pending_seek();
        }
        let mut failure = None;
        let mut header_built = false;
        {
            let mut guard = self.session.borrow_mut();
            let Some(session) = guard.as_mut() else { return };
            while let Ok(event) = session.events.try_recv() {
                match event {
                    Event::Started(control) => session.control = Some(control),
                    Event::Header(header) => {
                        session.header = Some(header);
                        if header.duration_ms > 0 {
                            self.duration_ms.set(header.duration_ms);
                        }
                        match build_output(&header, self.audio_sink) {
                            Some(output) => {
                                let sinks = Sinks { video: output.sinks.video.clone(), audio: output.sinks.audio.clone() };
                                self.picture.set_paintable(Some(&output.paintable));
                                session.output = Some(output);
                                if let Some(reply) = &session.reply {
                                    let _ = reply.send(Some(sinks));
                                }
                                header_built = true;
                            }
                            None => {
                                eprintln!("Monogram progressive video: the playback pipeline could not be built");
                                failure = Some(Fallback::Status);
                            }
                        }
                    }
                    Event::Playable(ms) => self.playable_ms.set(self.playable_ms.get().max(ms)),
                    Event::Waiting(offset) => {
                        session.waiting = Some((offset, now, session.pushed()));
                        if session.queued_ns() < HIGH_WATER_NS {
                            self.buffering.set(true);
                        }
                    }
                    Event::Ended(Ok(())) => session.ended = true,
                    Event::Ended(Err(error)) => {
                        // Only the reason is logged, never a path, URL or key.
                        eprintln!("Monogram progressive video: the helper stopped: {error}");
                        failure = Some(Fallback::Status);
                    }
                }
            }
            // Bytes: announce what is new; `done` once the download is authenticated. The helper
            // may already have exited after the last sample: a broken pipe is not an error.
            if let Some(control) = session.control.as_mut() {
                match &feed {
                    Feed::Ranges(ranges) => {
                        for range in ranges.iter().filter(|range| !session.sent.contains(range)) {
                            let _ = control.have(range.0, range.1);
                            session.last_bytes = now;
                        }
                        session.sent = ranges.clone();
                    }
                    Feed::Complete if !session.done_sent => {
                        let _ = control.done();
                        session.done_sent = true;
                        session.last_bytes = now;
                    }
                    _ => {}
                }
            }
            if session.header.is_none() && failure.is_none() {
                if now.duration_since(session.last_bytes) < Duration::from_secs(1) || session.done_sent {
                    session.header_wait += elapsed;
                }
                if session.header_wait > HEADER_TIMEOUT {
                    eprintln!("Monogram progressive video: no picture after {} s", HEADER_TIMEOUT.as_secs());
                    failure = Some(Fallback::Status);
                }
            }
            if let Some((offset, since, pushed)) = session.waiting {
                if session.pushed() != pushed {
                    session.waiting = None;
                } else if now.duration_since(since) > WAITING_TIMEOUT && session.sent.iter().any(|(start, end)| (*start..*end).contains(&offset)) {
                    eprintln!("Monogram progressive video: the helper waited too long");
                    failure = Some(Fallback::Status);
                }
            }
            if let Some(output) = &session.output {
                if let Some(bus) = output.pipeline.bus() {
                    while let Some(message) = bus.pop_filtered(&[gst::MessageType::Eos, gst::MessageType::Error]) {
                        match message.view() {
                            gst::MessageView::Eos(_) => session.eos = true,
                            gst::MessageView::Error(error) => {
                                eprintln!("Monogram progressive video: playback error: {}", error.error());
                                failure = Some(Fallback::Status);
                            }
                            _ => {}
                        }
                    }
                }
            }
            if session.eos {
                self.want_play.set(false);
                if let Some(output) = session.output.as_mut().filter(|output| output.playing) {
                    output.playing = false;
                    let _ = output.pipeline.set_state(gst::State::Paused);
                }
            }
            // Buffering: pause below 0.5 s, resume at 2 s, a full queue, or the end of the data.
            if session.output.is_some() && !session.eos {
                let queued = session.queued_ns();
                let finished = session.ended || session.done_sent || self.complete.get();
                if !self.buffering.get() && queued < LOW_WATER_NS && !finished {
                    self.buffering.set(true);
                } else if self.buffering.get() && (queued >= HIGH_WATER_NS || session.queue_full() || finished) && self.seek_target.get().is_none() {
                    self.buffering.set(false);
                }
                // Behind the clock with the bytes there: the helper cannot decode fast enough.
                let starved = self.buffering.get() && self.want_play.get() && session.played && session.waiting.is_none() && !finished;
                if starved {
                    self.behind.set(self.behind.get() + elapsed);
                } else if !self.buffering.get() && queued >= HIGH_WATER_NS {
                    self.behind.set(self.behind.get().saturating_sub(elapsed));
                }
                if self.behind.get() > BEHIND {
                    let since = self.behind_since.get().unwrap_or(now);
                    self.behind_since.set(Some(since));
                    if now.duration_since(since) > BEHIND_FOR {
                        failure = Some(Fallback::TooHeavy);
                    }
                } else {
                    self.behind_since.set(None);
                }
            }
        }
        if let Some(why) = failure {
            self.fall_back(why);
            return;
        }
        if header_built {
            self.apply_volume();
        }
        self.apply_state();
        self.refresh();
    }

    fn refresh(&self) {
        let controls = &self.controls;
        let playing = self.want_play.get();
        let (icon, label) = if playing { ("media-playback-pause-symbolic", "Pause") } else { ("media-playback-start-symbolic", "Play") };
        controls.play.set_icon_name(icon);
        controls.play.set_tooltip_text(Some(label));
        accessible(&controls.play, label);
        let duration = self.duration_ms.get();
        let position = self.position_ms();
        controls.scale.set_visible(duration > 0);
        if duration > 0 {
            controls.scale.set_range(0., duration as f64);
            controls.scale.set_fill_level(self.playable_ms.get().min(duration) as f64);
            controls.scale.set_value(position as f64);
            controls.time.set_text(&format!("{} / {}", clock(position), clock(duration)));
        } else {
            controls.time.set_text(&clock(position));
        }
        let waiting = self.buffering.get() && (playing || self.seek_target.get().is_some()) || self.header().is_none();
        controls.spinner.set_visible(waiting);
        let has_audio = self.header().is_some_and(|header| header.has_audio);
        controls.mute.set_visible(has_audio);
        if controls.mute.is_active() != self.muted.get() {
            controls.mute.set_active(self.muted.get());
        }
        let (icon, label) = if self.muted.get() { ("audio-volume-muted-symbolic", "Unmute") } else { ("audio-volume-high-symbolic", "Mute") };
        controls.mute.set_icon_name(icon);
        controls.mute.set_tooltip_text(Some(label));
        accessible(&controls.mute, label);
    }

    /// One step of the handover to the verified player `target`: it is kept silent and paused,
    /// seeked to the current position once prepared, and `Ready` says what it must inherit. The
    /// caller then drops this player.
    pub fn hand_over(&self, target: &gtk::MediaStream) -> Step {
        let now = Instant::now();
        let mut slot = self.handover.borrow_mut();
        let handover = slot.get_or_insert_with(|| {
            target.set_muted(true);
            target.pause();
            Handover {
                started: now,
                seeked: false,
                carry: Carry { position_ms: 0, paused: !self.want_play.get(), volume: self.volume.get(), muted: self.muted.get() },
            }
        });
        let late = now.duration_since(handover.started) > HANDOVER_LIMIT;
        let carry = |handover: &Handover| Carry {
            position_ms: if handover.seeked { handover.carry.position_ms } else { self.position_ms() },
            paused: !self.want_play.get(),
            volume: self.volume.get(),
            muted: self.muted.get(),
        };
        if !target.is_prepared() {
            return if late { Step::Ready(carry(handover)) } else { Step::Pending };
        }
        if !handover.seeked {
            // Hold this player still so both show the same moment.
            let position = self.position_ms();
            self.frozen.set(true);
            drop(slot);
            self.apply_state();
            target.pause();
            target.set_muted(true);
            target.seek(position as i64 * 1000);
            let mut slot = self.handover.borrow_mut();
            let handover = slot.as_mut().expect("started above");
            handover.seeked = true;
            handover.carry.position_ms = position;
            return Step::Pending;
        }
        if target.is_seeking() && !late {
            return Step::Pending;
        }
        Step::Ready(carry(handover))
    }
}

impl Drop for ProgressivePlayer {
    fn drop(&mut self) {
        if let Some(tick) = self.tick.borrow_mut().take() {
            tick.remove();
        }
        if let Some(paintable) = self.paintable() {
            if self.picture.paintable().as_ref() == Some(&paintable) {
                self.picture.set_paintable(Some(&paintable.current_image()));
            }
        }
        self.session.take();
    }
}

// ---- the viewer side ----

/// Progressive playback for one media viewer. Holds at most one player, for the current item.
#[derive(Default)]
pub struct Slot(Rc<RefCell<SlotState>>);

#[derive(Default)]
struct SlotState {
    id: String,
    root: Option<glib::WeakRef<gtk::Overlay>>,
    offer: Option<gtk::Button>,
    /// Play was pressed; waiting for the first bytes and the tail decision.
    starting: bool,
    player: Option<Rc<ProgressivePlayer>>,
    keys: Option<gtk::EventControllerKey>,
    fallback: Option<Fallback>,
    /// When the handover started waiting for the verified player.
    waiting_since: Option<Instant>,
    carry: Option<Carry>,
}

impl SlotState {
    fn root(&self) -> Option<gtk::Overlay> {
        self.root.as_ref().and_then(|root| root.upgrade())
    }
    fn remove_offer(&mut self) {
        if let Some(button) = self.offer.take() {
            if let Some(root) = self.root().filter(|root| button.parent().as_ref() == Some(root.upcast_ref())) {
                root.remove_overlay(&button);
            }
        }
    }
    fn remove_player(&mut self) {
        let root = self.root();
        if let Some(player) = self.player.take() {
            if let Some(root) = root.as_ref().filter(|root| player.controls().parent().as_ref() == Some(root.upcast_ref())) {
                root.remove_overlay(player.controls());
            }
        }
        if let (Some(keys), Some(root)) = (self.keys.take(), root) {
            root.remove_controller(&keys);
        }
        self.waiting_since = None;
    }
    fn reset(&mut self, id: &str) {
        self.remove_offer();
        self.remove_player();
        let root = self.root.take();
        *self = Self { id: id.into(), root, ..Self::default() };
    }
}

fn offerable(status: Option<&Status>) -> bool {
    matches!(status, None | Some(Status::Running { .. } | Status::Deferred { .. }))
}

/// The first bytes of the `.part`, once they are there.
fn head(part: &Path, ranges: &[(u64, u64)]) -> Option<Vec<u8>> {
    use std::os::unix::fs::FileExt;
    let available = ranges.first().filter(|range| range.0 == 0).map(|range| range.1)?;
    if available < 16 {
        return None;
    }
    let mut head = vec![0u8; 16];
    std::fs::File::open(part).ok()?.read_exact_at(&mut head, 0).ok()?;
    Some(head)
}

impl Slot {
    /// From the viewer's 100 ms tick, for the current item: a video that is not in the cache.
    /// Shows "Play while downloading", starts the player once pressed, and falls back to the
    /// download status when it cannot play.
    #[allow(clippy::too_many_arguments)]
    pub fn offer(&self, ui: &Rc<Ui>, account: &str, id: &str, file: &Attachment, root: &gtk::Overlay, picture: &gtk::Picture, status: &gtk::Label) {
        let mut state = self.0.borrow_mut();
        if state.id != id {
            state.reset(id);
        }
        state.root = Some(root.downgrade());
        let download = ui.downloads.borrow().status(account, file);
        let gone = matches!(download, Some(Status::Failed(_) | Status::Cancelled));
        if let Some(player) = state.player.clone() {
            match player.fallback() {
                Some(why) => {
                    state.remove_player();
                    state.fallback = Some(why);
                }
                None if gone => {
                    state.remove_player();
                    state.fallback = Some(Fallback::Status);
                }
                None => {
                    status.set_visible(false);
                    return;
                }
            }
        }
        if let Some(why) = state.fallback {
            state.remove_offer();
            if let Some(text) = why.text() {
                status.set_text(text);
                status.set_visible(true);
            }
            return;
        }
        if state.starting {
            if gone {
                state.starting = false;
                state.fallback = Some(Fallback::Status);
                return;
            }
            let Some(progress) = ui.downloads.borrow().progressive(account, file) else { return };
            match progress.tail {
                TailState::Refused => {
                    state.starting = false;
                    state.fallback = Some(Fallback::AfterDownload);
                    status.set_text(Fallback::AfterDownload.text().unwrap_or_default());
                }
                TailState::Unknown | TailState::Pending => {}
                TailState::NotNeeded | TailState::Fetched => {
                    let Some(head) = head(&progress.part, &progress.ranges) else { return };
                    state.starting = false;
                    let Some(container) = run::container(&head) else {
                        state.fallback = Some(Fallback::Status);
                        return;
                    };
                    let source = {
                        let (weak, account, file) = (Rc::downgrade(ui), account.to_owned(), file.clone());
                        move || download_feed(&weak, &account, &file)
                    };
                    let player = ProgressivePlayer::new(progress.part.clone(), container, source, picture, "autoaudiosink");
                    status.bind_property("opacity", player.controls(), "opacity").sync_create().build();
                    root.add_overlay(player.controls());
                    let keys = gtk::EventControllerKey::new();
                    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
                    let weak = Rc::downgrade(&player);
                    keys.connect_key_pressed(move |_, key, _, _| match (key, weak.upgrade()) {
                        (gdk::Key::space, Some(player)) => {
                            player.toggle();
                            glib::Propagation::Stop
                        }
                        _ => glib::Propagation::Proceed,
                    });
                    root.add_controller(keys.clone());
                    state.keys = Some(keys);
                    state.player = Some(player);
                    status.set_visible(false);
                }
            }
            return;
        }
        if !(file.video_candidate() && offerable(download.as_ref())) {
            state.remove_offer();
            return;
        }
        if state.offer.is_none() {
            let button = gtk::Button::from_icon_name("media-playback-start-symbolic");
            button.add_css_class("osd");
            button.add_css_class("circular");
            button.set_tooltip_text(Some("Play while downloading"));
            accessible(&button, "Play while downloading");
            button.set_halign(gtk::Align::Center);
            button.set_valign(gtk::Align::Center);
            // Below the download status, which is centred too.
            button.set_margin_top(96);
            status.bind_property("opacity", &button, "opacity").sync_create().build();
            let (slot, weak_ui, account, file) = (Rc::downgrade(&self.0), Rc::downgrade(ui), account.to_owned(), file.clone());
            let id = id.to_owned();
            button.connect_clicked(move |_| press(&slot, &weak_ui, &account, &id, &file));
            root.add_overlay(&button);
            state.offer = Some(button);
        }
    }

    /// From the viewer's tick once the file is in the cache. While a player for `id` exists, the
    /// verified player is prepared and positioned, and `true` keeps the viewer from showing it
    /// yet. `false`: go on as usual (and call [`Slot::settle`] after making it active).
    pub fn hand_over(&self, ui: &Rc<Ui>, id: &str, file: &Attachment, path: &Path) -> bool {
        let mut state = self.0.borrow_mut();
        if state.id != id {
            return false;
        }
        state.remove_offer();
        state.starting = false;
        state.fallback = None;
        let Some(player) = state.player.clone() else { return false };
        if player.fallback().is_some() {
            state.remove_player();
            return false;
        }
        let Some(target) = ui.video(file, path) else {
            let since = *state.waiting_since.get_or_insert_with(Instant::now);
            if ui.images.borrow().video_failures.contains_key(&file.key()) || since.elapsed() > Duration::from_secs(20) {
                state.remove_player();
                return false;
            }
            return true;
        };
        if target.media.error().is_some() {
            state.remove_player();
            return false;
        }
        match player.hand_over(&target.media) {
            Step::Pending => true,
            Step::Ready(carry) => {
                state.carry = Some(carry);
                state.remove_player();
                false
            }
        }
    }

    /// Right after the viewer made the verified player active: carry over position, volume, mute
    /// and the paused state, once.
    pub fn settle(&self, id: &str, media: &gtk::MediaStream) {
        let mut state = self.0.borrow_mut();
        if state.id == id {
            if let Some(carry) = state.carry.take() {
                carry.apply(media);
            }
        }
    }

    /// The viewer moved to `id`: anything for another item stops.
    pub fn keep_only(&self, id: &str) {
        let mut state = self.0.borrow_mut();
        if state.id != id {
            state.reset(id);
        }
    }

    /// The viewer is closing.
    pub fn clear(&self) {
        self.0.borrow_mut().reset("");
    }
}

fn download_feed(ui: &Weak<Ui>, account: &str, file: &Attachment) -> Feed {
    let Some(ui) = ui.upgrade().filter(|ui| ui.state.borrow().account == account) else { return Feed::Gone };
    let downloads = ui.downloads.borrow();
    match downloads.status(account, file) {
        Some(Status::Running { .. }) => Feed::Ranges(downloads.progressive(account, file).map(|progress| progress.ranges).unwrap_or_default()),
        Some(Status::Ready(_)) => Feed::Complete,
        _ => Feed::Gone,
    }
}

/// "Play while downloading" was pressed: start the download if needed and ask for the tail.
fn press(slot: &Weak<RefCell<SlotState>>, ui: &Weak<Ui>, account: &str, id: &str, file: &Attachment) {
    let (Some(slot), Some(ui)) = (slot.upgrade(), ui.upgrade()) else { return };
    if slot.borrow().id != id || ui.state.borrow().account != account {
        return;
    }
    let running = matches!(ui.downloads.borrow().status(account, file), Some(Status::Running { .. }));
    if !running {
        let started = ui.downloads.borrow_mut().start(account, file.clone());
        if let Err(reason) = started {
            ui.notice(reason);
            return;
        }
    }
    ui.downloads.borrow().want_tail(account, file);
    let mut state = slot.borrow_mut();
    state.remove_offer();
    state.starting = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap()
    }

    struct Part(PathBuf);
    impl Part {
        fn new(bytes: &[u8]) -> Self {
            let path = std::env::temp_dir().join(format!("progressive-ui-{}.part", uuid::Uuid::new_v4()));
            std::fs::write(&path, bytes).unwrap();
            Self(path)
        }
    }
    impl Drop for Part {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// GTK may only be used from the thread that initialized it, and each test runs on its own
    /// thread: every test body runs on one shared GTK thread instead.
    fn on_gtk_thread(test: fn()) {
        type Job = (fn(), mpsc::Sender<std::thread::Result<()>>);
        static RUNNER: std::sync::OnceLock<std::sync::Mutex<mpsc::Sender<Job>>> = std::sync::OnceLock::new();
        let runner = RUNNER.get_or_init(|| {
            let (jobs, queue) = mpsc::channel::<Job>();
            std::thread::spawn(move || {
                gtk::init().unwrap();
                gst::init().unwrap();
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

    /// Run the main context until `done` or `limit`.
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

    /// A player over a complete, local copy of `bytes`.
    fn complete_player(part: &Part, picture: &gtk::Picture) -> Rc<ProgressivePlayer> {
        ProgressivePlayer::new(part.0.clone(), Container::Mp4, || Feed::Complete, picture, "fakesink")
    }

    #[test]
    #[ignore = "needs a display"]
    fn progressive_ui_frames_reach_the_paintable_before_the_file_is_complete() {
        on_gtk_thread(|| {
            let bytes = fixture("video-with-aac.mp4");
            let part = Part::new(&[]);
            let ranges = Rc::new(RefCell::new(Vec::<(u64, u64)>::new()));
            let complete = Rc::new(Cell::new(false));
            let picture = gtk::Picture::new();
            let player = {
                let (ranges, complete) = (ranges.clone(), complete.clone());
                ProgressivePlayer::new(
                    part.0.clone(),
                    Container::Mp4,
                    move || if complete.get() { Feed::Complete } else { Feed::Ranges(ranges.borrow().clone()) },
                    &picture,
                    "fakesink",
                )
            };
            // The file grows in eight steps, 400 ms apart.
            let step = bytes.len().div_ceil(8);
            let written = Rc::new(Cell::new(0usize));
            {
                let (path, bytes, ranges, written, complete) = (part.0.clone(), bytes.clone(), ranges.clone(), written.clone(), complete.clone());
                glib::timeout_add_local(Duration::from_millis(400), move || {
                    let from = written.get();
                    if from >= bytes.len() {
                        complete.set(true);
                        return glib::ControlFlow::Break;
                    }
                    let to = (from + step).min(bytes.len());
                    // The test may be over, and its file gone.
                    let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&path) else {
                        return glib::ControlFlow::Break;
                    };
                    if file.write_all(&bytes[from..to]).and_then(|()| file.flush()).is_err() {
                        return glib::ControlFlow::Break;
                    }
                    written.set(to);
                    *ranges.borrow_mut() = vec![(0, to as u64)];
                    glib::ControlFlow::Continue
                });
            }
            let mut frame_before_complete = false;
            let shown = wait(Duration::from_secs(30), || {
                let frame = picture.paintable().is_some_and(|paintable| paintable.intrinsic_width() > 0);
                if frame && written.get() < bytes.len() {
                    frame_before_complete = true;
                }
                frame_before_complete || (complete.get() && frame)
            });
            assert_eq!(player.fallback(), None);
            assert!(shown, "a frame was drawn");
            assert!(frame_before_complete, "the first frame came before the file was complete ({} of {} bytes)", written.get(), bytes.len());
            let header = player.header().expect("the header arrived");
            assert_eq!((header.width, header.height, header.has_audio), (160, 120, true));
            drop(player);
        });
    }

    #[test]
    #[ignore = "needs a display"]
    fn progressive_ui_handover_keeps_the_position() {
        on_gtk_thread(|| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/video-with-aac.mp4");
            let ready = std::thread::spawn(crate::video_ui::initialize).join().unwrap();
            assert!(ready, "playback initializes");
            let target = crate::video_ui::Playback::new(crate::downloads::VerifiedFile(std::fs::File::open(&path).unwrap())).expect("the verified player");
            assert!(wait(Duration::from_secs(15), || target.media.is_prepared()), "the verified player is prepared");
            let part = Part::new(&std::fs::read(&path).unwrap());
            let picture = gtk::Picture::new();
            let player = complete_player(&part, &picture);
            player.set_muted(true);
            assert!(wait(Duration::from_secs(20), || player.position_ms() >= 800 || player.fallback().is_some()), "playback advances");
            assert_eq!(player.fallback(), None);
            let mut carried = None;
            assert!(wait(Duration::from_secs(15), || {
                if let Step::Ready(carry) = player.hand_over(&target.media) {
                    carried = Some(carry);
                }
                carried.is_some()
            }));
            let carry = carried.unwrap();
            assert!(carry.muted && !carry.paused, "{carry:?}");
            drop(player);
            carry.apply(&target.media);
            let at = (target.media.timestamp() / 1000) as u64;
            assert!(at.abs_diff(carry.position_ms) <= 500, "verified player at {at} ms, progressive at {} ms", carry.position_ms);
            assert!(target.media.is_muted());
            target.media.pause();
        });
    }

    #[test]
    #[ignore = "needs a display"]
    fn progressive_ui_a_failed_or_aborted_helper_falls_back() {
        on_gtk_thread(|| {
            let picture = gtk::Picture::new();
            // Noise the helper refuses.
            let noise: Vec<u8> = (0..60_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
            let part = Part::new(&noise);
            let player = complete_player(&part, &picture);
            assert!(wait(Duration::from_secs(20), || player.fallback().is_some()), "the failure is noticed");
            assert_eq!(player.fallback(), Some(Fallback::Status));
            drop(player);
            // The download went away while playing: stop, no panic.
            let part = Part::new(&fixture("video-with-aac.mp4"));
            let gone = Rc::new(Cell::new(false));
            let player = {
                let gone = gone.clone();
                ProgressivePlayer::new(part.0.clone(), Container::Mp4, move || if gone.get() { Feed::Gone } else { Feed::Complete }, &picture, "fakesink")
            };
            assert!(wait(Duration::from_secs(20), || player.header().is_some()));
            gone.set(true);
            assert!(wait(Duration::from_secs(2), || player.fallback().is_some()));
            assert_eq!(player.fallback(), Some(Fallback::Status));
            player.toggle();
            player.seek(500);
            wait(Duration::from_millis(400), || false);
            drop(player);
            assert!(Fallback::AfterDownload.text().is_some() && Fallback::TooHeavy.text().is_some());
        });
    }

    #[test]
    #[ignore = "needs a display"]
    fn progressive_ui_seek_beyond_playable_is_clamped() {
        on_gtk_thread(|| {
            let bytes = fixture("video-with-aac.mp4");
            let part = Part::new(&bytes);
            let picture = gtk::Picture::new();
            // Only the first part is announced and the download never completes.
            let available = (bytes.len() / 2) as u64;
            let player = ProgressivePlayer::new(part.0.clone(), Container::Mp4, move || Feed::Ranges(vec![(0, available)]), &picture, "fakesink");
            assert!(wait(Duration::from_secs(20), || player.playable_ms() > 0 || player.fallback().is_some()), "something is playable");
            assert_eq!(player.fallback(), None);
            // Let the helper report as far as it can.
            wait(Duration::from_secs(2), || false);
            let playable = player.playable_ms();
            assert!(playable < player.duration_ms(), "playable {playable} of {}", player.duration_ms());
            let target = player.seek(60_000);
            assert_eq!(target, playable, "the seek lands on the playable edge");
            assert!(player.position_ms() <= playable);
            // The restart happens and frames come back without a fallback.
            assert!(wait(Duration::from_secs(10), || player.header().is_some() && player.position_ms() + 300 >= target.min(player.playable_ms())));
            assert_eq!(player.fallback(), None);
            assert!(player.position_ms() <= player.playable_ms().max(target));
        });
    }
}
