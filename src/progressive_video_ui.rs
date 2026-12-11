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
use crate::widgets::AspectImage;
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
    let mut size = (0usize, 0usize);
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
                size = (header.width as usize, header.height as usize);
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
                let Some(frame) = padded_i420(frame, size.0, size.1) else { return };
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

/// A tightly packed I420 frame (as the records carry it) in GStreamer's default I420 layout,
/// whose rows are padded to 4 bytes: without it a width that is not a multiple of 8 is read
/// with the wrong stride and the pipeline stops. None when `frame` is not `width` x `height`.
fn padded_i420(frame: Vec<u8>, width: usize, height: usize) -> Option<Vec<u8>> {
    let (chroma_width, chroma_height) = (width.div_ceil(2), height.div_ceil(2));
    if frame.len() != width * height + 2 * chroma_width * chroma_height {
        return None;
    }
    let (stride, chroma_stride) = (width.next_multiple_of(4), chroma_width.next_multiple_of(4));
    if (stride, chroma_stride) == (width, chroma_width) {
        return Some(frame);
    }
    let mut padded = vec![0; stride * height + 2 * chroma_stride * chroma_height];
    let rows = |source: &[u8], target: &mut [u8], row: usize, target_row: usize, count: usize| {
        for (from, to) in source.chunks_exact(row).zip(target.chunks_exact_mut(target_row)).take(count) {
            to[..row].copy_from_slice(from);
        }
    };
    let (luma, chroma) = frame.split_at(width * height);
    let (u, v) = chroma.split_at(chroma_width * chroma_height);
    let (padded_luma, padded_chroma) = padded.split_at_mut(stride * height);
    let (padded_u, padded_v) = padded_chroma.split_at_mut(chroma_stride * chroma_height);
    rows(luma, padded_luma, width, stride, height);
    rows(u, padded_u, chroma_width, chroma_stride, chroma_height);
    rows(v, padded_v, chroma_width, chroma_stride, chroma_height);
    Some(padded)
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
        let root = gtk::Box::new(gtk::Orientation::Vertical, 2);
        root.add_css_class("osd");
        root.add_css_class("toolbar");
        root.set_valign(gtk::Align::End);
        root.set_margin_start(12);
        root.set_margin_end(12);
        root.set_margin_bottom(12);
        root.append(&row);
        root.update_property(&[gtk::accessible::Property::Label("Video playback")]);
        Self { root, play, scale, time, spinner, mute }
    }
}

/// Plays a `.part` file while it grows. Dropping it stops the helper and the pipeline.
pub struct ProgressivePlayer {
    part: PathBuf,
    container: Container,
    source: Box<dyn Fn() -> Feed>,
    /// Where the frames are drawn: the viewer's picture or a chat bubble's image.
    target: RefCell<Target>,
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
        Self::new_in(part, container, source, Target::Picture(picture.clone()), audio_sink)
    }

    /// [`ProgressivePlayer::new`], drawing into `target`.
    pub(crate) fn new_in(
        part: PathBuf,
        container: Container,
        source: impl Fn() -> Feed + 'static,
        target: Target,
        audio_sink: &'static str,
    ) -> Rc<Self> {
        let player = Rc::new(Self {
            session: RefCell::new(Some(Session::start(&part, container, 0))),
            part,
            container,
            source: Box::new(source),
            target: RefCell::new(target),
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
    fn playable_ms(&self) -> u64 {
        self.playable_ms.get()
    }
    fn duration_ms(&self) -> u64 {
        self.duration_ms.get()
    }
    /// Play was asked for (and the end not reached).
    fn wants_play(&self) -> bool {
        self.want_play.get()
    }
    /// Waiting for data, or for the first frame.
    fn waiting(&self) -> bool {
        self.buffering.get() && (self.want_play.get() || self.seek_target.get().is_some()) || self.header().is_none()
    }
    /// Everything that was there was played to the end.
    fn at_end(&self) -> bool {
        self.session.borrow().as_ref().is_some_and(|session| session.eos)
    }
    /// The download is complete and everything was played.
    fn finished(&self) -> bool {
        self.complete.get() && self.session.borrow().as_ref().is_some_and(|session| session.eos)
    }
    fn pause(&self) {
        self.want_play.set(false);
        self.apply_state();
        self.refresh();
    }
    fn resume(&self) {
        self.want_play.set(true);
        self.apply_state();
        self.refresh();
    }
    /// What a verified player needs to go on from here.
    fn carry(&self) -> Carry {
        Carry { position_ms: self.position_ms(), paused: !self.want_play.get(), volume: self.volume.get(), muted: self.muted.get() }
    }
    /// The helper's session, to tell whether it was restarted.
    #[cfg(test)]
    fn session_id(&self) -> Option<usize> {
        self.session.borrow().as_ref().map(|session| Arc::as_ptr(&session.pushed) as usize)
    }

    /// Draw into `target` from now on, leaving a still of the current frame where it was.
    fn show_in(&self, target: Target) {
        let paintable = self.paintable();
        if let Some(paintable) = &paintable {
            let old = self.target.borrow();
            if old.get().as_ref() == Some(paintable) {
                old.set(Some(&paintable.current_image()));
            }
            target.set(Some(paintable));
        }
        self.target.replace(target);
    }

    /// Stop for good: the helper is aborted and the pipeline taken down now, even while
    /// something still holds the player.
    fn halt(&self) {
        if let Some(tick) = self.tick.borrow_mut().take() {
            tick.remove();
        }
        if self.fallback.get().is_none() {
            self.fallback.set(Some(Fallback::Status));
        }
        if let Some(paintable) = self.paintable() {
            let target = self.target.borrow();
            if target.get().as_ref() == Some(&paintable) {
                target.set(Some(&paintable.current_image()));
            }
        }
        self.session.take();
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
            self.target.borrow().set(Some(&poster.current_image()));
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
                                self.target.borrow().set(Some(&output.paintable));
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
        controls.spinner.set_visible(self.waiting());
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
            let target = self.target.borrow();
            if target.get().as_ref() == Some(&paintable) {
                target.set(Some(&paintable.current_image()));
            }
        }
        self.session.take();
    }
}

// ---- where it is shown ----

/// Where a player draws its frames.
#[derive(Clone)]
pub(crate) enum Target {
    /// The media viewer's picture.
    Picture(gtk::Picture),
    /// A chat bubble's image (round videos keep the image's own round mask).
    Image(AspectImage),
}
impl Target {
    fn set(&self, paintable: Option<&gdk::Paintable>) {
        match self {
            Self::Picture(picture) => picture.set_paintable(paintable),
            Self::Image(image) => image.set_paintable(paintable.cloned()),
        }
    }
    fn get(&self) -> Option<gdk::Paintable> {
        match self {
            Self::Picture(picture) => picture.paintable(),
            Self::Image(image) => image.paintable(),
        }
    }
}

/// Where the app's one progressive player is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Viewer,
    Bubble,
}

/// The few controls drawn over a bubble that plays inline: tap to pause or resume, a spinner
/// while buffering, and a thin progress line (played and playable).
struct InlineControls {
    root: gtk::Overlay,
    tap: gtk::Box,
    play: gtk::Button,
    spinner: adw::Spinner,
    /// Sound on or off, for a video with sound.
    mute: gtk::ToggleButton,
    line: gtk::DrawingArea,
    /// Played and playable, as fractions of the duration.
    progress: Rc<Cell<(f64, f64)>>,
}

impl InlineControls {
    fn new(slot: &Weak<RefCell<SlotState>>, id: &str, round: bool) -> Self {
        let tap = gtk::Box::builder()
            .accessible_role(gtk::AccessibleRole::Button)
            .focusable(true)
            .hexpand(true)
            .vexpand(true)
            .build();
        let click = gtk::GestureClick::new();
        {
            let (slot, id) = (slot.clone(), id.to_owned());
            click.connect_released(move |gesture, _, _, _| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                inline_toggle(&slot, &id);
            });
        }
        tap.add_controller(click);
        let keys = gtk::EventControllerKey::new();
        {
            let (slot, id) = (slot.clone(), id.to_owned());
            keys.connect_key_pressed(move |_, key, _, _| match key {
                gdk::Key::space | gdk::Key::Return | gdk::Key::KP_Enter => {
                    inline_toggle(&slot, &id);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            });
        }
        tap.add_controller(keys);
        let play = gtk::Button::from_icon_name("media-playback-start-symbolic");
        play.add_css_class("osd");
        play.add_css_class("circular");
        play.set_tooltip_text(Some("Play"));
        accessible(&play, "Play");
        play.set_halign(gtk::Align::Center);
        play.set_valign(gtk::Align::Center);
        play.set_visible(false);
        {
            let (slot, id) = (slot.clone(), id.to_owned());
            play.connect_clicked(move |_| inline_toggle(&slot, &id));
        }
        let mute = gtk::ToggleButton::new();
        mute.set_icon_name("audio-volume-muted-symbolic");
        mute.add_css_class("osd");
        mute.add_css_class("circular");
        mute.set_tooltip_text(Some("Unmute"));
        accessible(&mute, "Unmute");
        mute.set_halign(gtk::Align::End);
        mute.set_valign(gtk::Align::End);
        mute.set_margin_end(8);
        mute.set_margin_bottom(14);
        mute.set_visible(false);
        {
            let (slot, id) = (slot.clone(), id.to_owned());
            mute.connect_toggled(move |button| {
                let Some(slot) = slot.upgrade() else { return };
                // `refresh` sets the button while the slot is borrowed; that echoes the player.
                let Ok(state) = slot.try_borrow() else { return };
                let player = state.inline(&id).map(|current| current.player.clone());
                drop(state);
                if let Some(player) = player.filter(|player| player.muted.get() != button.is_active()) {
                    player.set_muted(button.is_active());
                }
            });
        }
        let spinner = adw::Spinner::new();
        spinner.set_size_request(32, 32);
        spinner.set_halign(gtk::Align::Center);
        spinner.set_valign(gtk::Align::Center);
        spinner.set_tooltip_text(Some("Buffering"));
        accessible(spinner.upcast_ref::<gtk::Widget>(), "Buffering");
        let progress = Rc::new(Cell::new((0., 0.)));
        let line = gtk::DrawingArea::builder().accessible_role(gtk::AccessibleRole::ProgressBar).can_target(false).build();
        accessible(&line, "Playback progress");
        line.set_visible(false);
        {
            let progress = progress.clone();
            line.set_draw_func(move |_, ctx, width, height| draw_progress(ctx, width, height, progress.get(), round));
        }
        if round {
            // Around the edge, as the round video's own progress ring.
            line.set_hexpand(true);
            line.set_vexpand(true);
        } else {
            line.set_valign(gtk::Align::End);
            line.set_height_request(3);
            line.set_margin_start(8);
            line.set_margin_end(8);
            line.set_margin_bottom(6);
        }
        let root = gtk::Overlay::builder().child(&tap).build();
        root.add_overlay(&line);
        root.add_overlay(&spinner);
        root.add_overlay(&play);
        root.add_overlay(&mute);
        root.update_property(&[gtk::accessible::Property::Label("Video playback")]);
        let controls = Self { root, tap, play, spinner, mute, line, progress };
        controls.starting();
        controls
    }

    /// Before the player exists.
    fn starting(&self) {
        self.tap.set_tooltip_text(Some("Loading video"));
        accessible(&self.tap, "Loading video");
        self.spinner.set_visible(true);
        self.play.set_visible(false);
        self.mute.set_visible(false);
        self.line.set_visible(false);
    }

    fn refresh(&self, player: &ProgressivePlayer) {
        let playing = player.wants_play();
        let label = if playing { "Pause" } else { "Play" };
        self.tap.set_tooltip_text(Some(label));
        accessible(&self.tap, label);
        let waiting = player.waiting();
        self.spinner.set_visible(waiting);
        self.play.set_visible(!playing && !waiting);
        self.mute.set_visible(player.header().is_some_and(|header| header.has_audio));
        let muted = player.muted.get();
        if self.mute.is_active() != muted {
            self.mute.set_active(muted);
        }
        let (icon, label) = if muted { ("audio-volume-muted-symbolic", "Unmute") } else { ("audio-volume-high-symbolic", "Mute") };
        self.mute.set_icon_name(icon);
        self.mute.set_tooltip_text(Some(label));
        accessible(&self.mute, label);
        let duration = player.duration_ms();
        self.line.set_visible(duration > 0);
        if duration > 0 {
            let played = player.position_ms().min(duration) as f64 / duration as f64;
            let playable = player.playable_ms().min(duration) as f64 / duration as f64;
            self.progress.set((played, playable.max(played)));
            self.line.update_property(&[
                gtk::accessible::Property::ValueMax(duration as f64 / 1000.),
                gtk::accessible::Property::ValueNow(player.position_ms() as f64 / 1000.),
            ]);
            self.line.queue_draw();
        }
    }
}

fn draw_progress(ctx: &gtk::cairo::Context, width: i32, height: i32, (played, playable): (f64, f64), round: bool) {
    let (width, height) = (f64::from(width), f64::from(height));
    if round {
        let (x, y) = (width / 2., height / 2.);
        let radius = x.min(y) - 3.;
        if radius <= 0. {
            return;
        }
        let start = -std::f64::consts::FRAC_PI_2;
        ctx.set_line_width(3.);
        ctx.set_line_cap(gtk::cairo::LineCap::Round);
        for (amount, alpha) in [(playable, 0.35), (played, 0.82)] {
            if amount > 0. {
                ctx.set_source_rgba(1., 1., 1., alpha);
                ctx.arc(x, y, radius, start, start + amount * std::f64::consts::TAU);
                let _ = ctx.stroke();
            }
        }
        return;
    }
    ctx.set_source_rgba(1., 1., 1., 0.2);
    ctx.rectangle(0., 0., width, height);
    let _ = ctx.fill();
    for (amount, alpha) in [(playable, 0.45), (played, 0.9)] {
        ctx.set_source_rgba(1., 1., 1., alpha);
        ctx.rectangle(0., 0., width * amount, height);
        let _ = ctx.fill();
    }
}

/// A chat bubble that plays (or played) a video inline.
struct Bubble {
    image: glib::WeakRef<AspectImage>,
    overlay: glib::WeakRef<gtk::Overlay>,
    controls: InlineControls,
    /// What the image showed before, put back when playback stops.
    poster: Option<gdk::Paintable>,
}

impl Bubble {
    fn new(slot: &Weak<RefCell<SlotState>>, id: &str, image: &AspectImage, overlay: &gtk::Overlay, round: bool) -> Self {
        Self { image: image.downgrade(), overlay: overlay.downgrade(), controls: InlineControls::new(slot, id, round), poster: image.paintable() }
    }
    fn image(&self) -> Option<AspectImage> {
        self.image.upgrade()
    }
    fn mount(&self) {
        if let Some(overlay) = self.overlay.upgrade() {
            if self.controls.root.parent().is_none() {
                overlay.add_overlay(&self.controls.root);
            }
        }
    }
    fn unmount(&self) {
        if let Some(overlay) = self.overlay.upgrade().filter(|overlay| self.controls.root.parent().as_ref() == Some(overlay.upcast_ref())) {
            overlay.remove_overlay(&self.controls.root);
        }
    }
    /// Playback stopped: the bubble looks as it did before.
    fn restore(&self) {
        self.unmount();
        if let Some(image) = self.image() {
            image.set_paintable(self.poster.clone());
        }
    }
}

/// The app's one progressive player.
struct Current {
    id: String,
    account: String,
    key: String,
    player: Rc<ProgressivePlayer>,
    place: Place,
    /// The bubble it plays in, or that it came from while the viewer shows it.
    bubble: Option<Bubble>,
}

/// Play was pressed in a bubble; waiting for the first bytes and the tail decision.
struct Starting {
    id: String,
    account: String,
    file: Attachment,
    bubble: Bubble,
    /// Started without sound (automatic playback); the mute button turns it on.
    muted: bool,
}

/// The bubble's verified player taking over from the progressive one.
struct Handing {
    id: String,
    player: Rc<ProgressivePlayer>,
    media: gtk::MediaStream,
    bubble: Bubble,
    done: Option<Box<dyn FnOnce()>>,
}

/// What the media viewer has of its own.
#[derive(Default)]
struct ViewerState {
    /// Which viewer this belongs to (see [`Slot::viewer`]).
    token: u64,
    id: String,
    root: Option<glib::WeakRef<gtk::Overlay>>,
    offer: Option<gtk::Button>,
    /// Play was pressed; waiting for the first bytes and the tail decision.
    starting: bool,
    /// The bubble a starting video came from, when the viewer was opened on it.
    origin: Option<Bubble>,
    keys: Option<gtk::EventControllerKey>,
    binding: Option<glib::Binding>,
    fallback: Option<Fallback>,
    /// When the handover started waiting for the verified player.
    waiting_since: Option<Instant>,
    carry: Option<Carry>,
}

impl ViewerState {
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
    /// Show `player`'s controls over the viewer.
    fn mount(&mut self, player: &Rc<ProgressivePlayer>, root: &gtk::Overlay, status: &gtk::Label) {
        self.binding = Some(status.bind_property("opacity", player.controls(), "opacity").sync_create().build());
        root.add_overlay(player.controls());
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(player);
        keys.connect_key_pressed(move |_, key, _, _| match (key, weak.upgrade()) {
            (gdk::Key::space, Some(player)) => {
                player.toggle();
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
        root.add_controller(keys.clone());
        self.keys = Some(keys);
    }
    fn unmount(&mut self, player: &ProgressivePlayer) {
        let root = self.root();
        if let Some(root) = root.as_ref().filter(|root| player.controls().parent().as_ref() == Some(root.upcast_ref())) {
            root.remove_overlay(player.controls());
        }
        if let (Some(keys), Some(root)) = (self.keys.take(), root) {
            root.remove_controller(&keys);
        }
        if let Some(binding) = self.binding.take() {
            binding.unbind();
        }
        self.waiting_since = None;
    }
}

/// See `SlotState::deferred`.
struct Deferred {
    id: String,
    account: String,
    key: String,
}

#[derive(Default)]
struct SlotState {
    viewer: ViewerState,
    current: Option<Current>,
    starting: Option<Starting>,
    handing: Option<Handing>,
    ui: Weak<Ui>,
    tick: Option<glib::SourceId>,
    tokens: u64,
    /// The inline video a new viewer (its token) paused when it was created; it goes on if
    /// the viewer opens on that video.
    opening_pause: Option<(u64, String)>,
    /// The bubble (message id) whose video was asked to play but can only start once its download
    /// is verified: the host refused the tail, or the download finished before playback started.
    deferred: Option<Deferred>,
}

impl SlotState {
    fn viewer_player(&self) -> Option<Rc<ProgressivePlayer>> {
        self.current.as_ref().filter(|current| current.place == Place::Viewer && current.id == self.viewer.id).map(|current| current.player.clone())
    }
    fn inline(&self, id: &str) -> Option<&Current> {
        self.current.as_ref().filter(|current| current.place == Place::Bubble && current.id == id)
    }

    /// Pause the video playing in its bubble, if any, unless it is `id`. One video at a time:
    /// nothing plays inline behind a viewer that shows another item.
    fn pause_inline_except(&mut self, id: Option<&str>) {
        if let Some(current) = self.current.as_ref().filter(|current| current.place == Place::Bubble && Some(current.id.as_str()) != id) {
            if current.player.wants_play() {
                current.player.pause();
            }
            if let Some(bubble) = &current.bubble {
                bubble.controls.refresh(&current.player);
            }
        }
    }
    /// The viewer `token` shows `id`: a video in its bubble that is not `id` pauses; the one the
    /// viewer paused when it was created goes on when the viewer opened on it.
    fn viewer_on(&mut self, token: u64, id: &str) {
        if let Some((by, paused)) = self.opening_pause.take() {
            if by == token && paused == id {
                if let Some(current) = self.inline(id) {
                    current.player.resume();
                }
            }
        }
        self.pause_inline_except(Some(id));
    }

    fn stop_current(&mut self) {
        let Some(current) = self.current.take() else { return };
        if current.place == Place::Viewer {
            self.viewer.unmount(&current.player);
        }
        current.player.halt();
        drop(current.player);
        if let Some(bubble) = current.bubble {
            bubble.restore();
        }
    }
    fn cancel_starting(&mut self) {
        if let Some(starting) = self.starting.take() {
            starting.bubble.restore();
        }
    }
    fn abort_handing(&mut self) {
        let Some(mut handing) = self.handing.take() else { return };
        handing.player.halt();
        handing.bubble.unmount();
        handing.media.set_muted(true);
        handing.media.set_loop(true);
        if let Some(image) = handing.bubble.image() {
            image.set_paintable(Some(handing.media.clone().upcast()));
        }
        if let Some(done) = handing.done.take() {
            // Never from inside the slot: `done` may call back into it.
            glib::idle_add_local_once(done);
        }
    }
    /// Before anything starts playing: whatever played stops, wherever it was.
    fn stop_all(&mut self) {
        self.deferred = None;
        self.stop_current();
        self.cancel_starting();
        self.abort_handing();
        self.viewer.starting = false;
        if let Some(origin) = self.viewer.origin.take() {
            origin.restore();
        }
    }

    /// The viewer lets go of its player: back to its bubble when that is still there,
    /// otherwise it stops.
    fn release_viewer_player(&mut self) {
        let Some(player) = self.current.as_ref().filter(|current| current.place == Place::Viewer).map(|current| current.player.clone()) else { return };
        self.viewer.unmount(&player);
        let current = self.current.as_mut().expect("checked above");
        let back = current.bubble.as_ref().filter(|_| player.fallback().is_none()).and_then(|bubble| Some((bubble, bubble.image()?)));
        match back {
            Some((bubble, image)) => {
                player.show_in(Target::Image(image));
                bubble.mount();
                bubble.controls.refresh(&player);
                current.place = Place::Bubble;
            }
            None => self.stop_current(),
        }
    }
    /// The viewer stops its player for good (failure or handover).
    fn drop_viewer_player(&mut self) {
        if self.current.as_ref().is_some_and(|current| current.place == Place::Viewer) {
            self.stop_current();
        }
        self.viewer.waiting_since = None;
    }
    fn reset_viewer(&mut self, id: &str) {
        self.viewer.remove_offer();
        self.release_viewer_player();
        if let Some(origin) = self.viewer.origin.take() {
            origin.restore();
        }
        let (root, token) = (self.viewer.root.take(), self.viewer.token);
        self.viewer = ViewerState { id: id.into(), root, token, ..ViewerState::default() };
    }

    /// The viewer shows `id`: a player for it in a bubble moves here, same helper, same position.
    fn adopt_from_bubble(&mut self, id: &str, root: &gtk::Overlay, picture: &gtk::Picture, status: &gtk::Label) {
        if let Some(player) = self.inline(id).map(|current| current.player.clone()) {
            let current = self.current.as_mut().expect("checked above");
            if let Some(bubble) = &current.bubble {
                bubble.unmount();
            }
            current.place = Place::Viewer;
            player.show_in(Target::Picture(picture.clone()));
            self.viewer.mount(&player, root, status);
            self.viewer.remove_offer();
            self.viewer.starting = false;
            self.viewer.fallback = None;
            status.set_visible(false);
            player.refresh();
        } else if self.starting.as_ref().is_some_and(|starting| starting.id == id) {
            let starting = self.starting.take().expect("checked above");
            starting.bubble.unmount();
            self.viewer.remove_offer();
            self.viewer.starting = true;
            self.viewer.fallback = None;
            self.viewer.origin = Some(starting.bubble);
        }
    }

    /// One step of the bubble's handover to its verified player.
    fn step_handing(&mut self) {
        let Some(handing) = self.handing.as_ref() else { return };
        let Some(image) = handing.bubble.image() else {
            self.abort_handing();
            return;
        };
        if handing.media.error().is_some() || handing.player.fallback().is_some() {
            self.abort_handing();
            return;
        }
        let Step::Ready(carry) = handing.player.hand_over(&handing.media) else { return };
        let mut handing = self.handing.take().expect("checked above");
        let ended = handing.player.at_end();
        image.set_paintable(Some(handing.media.clone().upcast()));
        handing.bubble.unmount();
        handing.player.halt();
        drop(handing.player);
        if ended {
            // A short video played to its end before the download was checked.
            to_preview(&handing.media);
            if let Some(done) = handing.done.take() {
                done();
            }
            return;
        }
        carry.apply(&handing.media);
        // Sound on until the end, then the usual muted, looping preview.
        handing.media.set_loop(false);
        back_to_preview_at_end(&handing.media, handing.done.take());
    }

    fn needs_tick(&self) -> bool {
        self.starting.is_some() || self.handing.is_some() || self.current.as_ref().is_some_and(|current| current.place == Place::Bubble)
    }
}

/// The usual muted, looping preview, from the start.
fn to_preview(media: &gtk::MediaStream) {
    media.set_muted(true);
    media.set_loop(true);
    media.seek(0);
    media.play();
}

/// When `media` ends (or now, if it already has): muted and looping again, and `done` is called.
fn back_to_preview_at_end(media: &gtk::MediaStream, done: Option<Box<dyn FnOnce()>>) {
    if media.is_ended() {
        to_preview(media);
        if let Some(done) = done {
            done();
        }
        return;
    }
    let done = RefCell::new(done);
    let handler = Rc::new(RefCell::new(None::<glib::SignalHandlerId>));
    let held = handler.clone();
    let signal = media.connect_ended_notify(move |media| {
        if !media.is_ended() {
            return;
        }
        let done = done.borrow_mut().take();
        to_preview(media);
        if let Some(signal) = held.borrow_mut().take() {
            media.disconnect(signal);
        }
        if let Some(done) = done {
            done();
        }
    });
    handler.replace(Some(signal));
}

fn inline_toggle(slot: &Weak<RefCell<SlotState>>, id: &str) {
    let Some(slot) = slot.upgrade() else { return };
    let Some(player) = slot.borrow().inline(id).map(|current| current.player.clone()) else { return };
    player.toggle();
    if let Some(bubble) = slot.borrow().inline(id).and_then(|current| current.bubble.as_ref()) {
        bubble.controls.refresh(&player);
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

enum Readiness {
    Wait,
    Fail(Fallback),
    Go(PathBuf, Container),
}

/// Whether a started download can be played yet: the first bytes are there and, for a
/// moov-at-end file, the tail was fetched.
fn readiness(ui: &Ui, account: &str, file: &Attachment) -> Readiness {
    let Some(progress) = ui.downloads.borrow().progressive(account, file) else { return Readiness::Wait };
    match progress.tail {
        TailState::Refused => Readiness::Fail(Fallback::AfterDownload),
        TailState::Unknown | TailState::Pending => Readiness::Wait,
        TailState::NotNeeded | TailState::Fetched => {
            let Some(head) = head(&progress.part, &progress.ranges) else { return Readiness::Wait };
            match run::container(&head) {
                Some(container) => Readiness::Go(progress.part, container),
                None => Readiness::Fail(Fallback::Status),
            }
        }
    }
}

fn feed(ui: &Rc<Ui>, account: &str, file: &Attachment) -> impl Fn() -> Feed + 'static {
    let (weak, account, file) = (Rc::downgrade(ui), account.to_owned(), file.clone());
    move || download_feed(&weak, &account, &file)
}

/// Starts the download if it is not running, and asks for the tail. `false` when it cannot.
fn start_download(ui: &Ui, account: &str, file: &Attachment) -> bool {
    let running = matches!(ui.downloads.borrow().status(account, file), Some(Status::Running { .. }));
    if !running {
        let started = ui.downloads.borrow_mut().start(account, file.clone());
        if let Err(reason) = started {
            ui.notice(reason);
            return false;
        }
    }
    ui.downloads.borrow().want_tail(account, file);
    true
}

/// Progressive playback for the whole app (`Ui::progressive`): at most one player, shown in the
/// media viewer or inline in a chat bubble. Starting playback anywhere stops the previous one.
#[derive(Clone, Default)]
pub struct Slot(Rc<RefCell<SlotState>>);

/// The media viewer's handle on the app's [`Slot`].
pub struct Viewer {
    slot: Slot,
    token: u64,
}

impl Slot {
    /// A handle for a new media viewer. Only the latest viewer's state is kept. A video playing
    /// inline pauses now, and goes on (moving into the viewer) only if the viewer opens on it.
    pub fn viewer(&self) -> Viewer {
        let mut state = self.0.borrow_mut();
        state.tokens += 1;
        let token = state.tokens;
        // Paused right away; it goes on if this viewer opens on it (see `SlotState::viewer_on`).
        state.opening_pause = state
            .current
            .as_ref()
            .filter(|current| current.place == Place::Bubble && current.player.wants_play())
            .map(|current| (token, current.id.clone()));
        state.pause_inline_except(None);
        Viewer { slot: self.clone(), token }
    }

    fn ensure_tick(&self) {
        let mut state = self.0.borrow_mut();
        if state.tick.is_some() || !state.needs_tick() {
            return;
        }
        let weak = Rc::downgrade(&self.0);
        state.tick = Some(glib::timeout_add_local(TICK, move || {
            let Some(state) = weak.upgrade() else { return glib::ControlFlow::Break };
            if Slot(state.clone()).inline_tick() {
                glib::ControlFlow::Continue
            } else {
                state.borrow_mut().tick = None;
                glib::ControlFlow::Break
            }
        }));
    }

    /// Every 100 ms while something plays inline: start a waiting player, refresh the bubble's
    /// controls, stop on failure, account change or a bubble that is gone, step a handover.
    fn inline_tick(&self) -> bool {
        let ui = self.0.borrow().ui.upgrade();
        let mut notice = None;
        {
            let mut guard = self.0.borrow_mut();
            let state = &mut *guard;
            if let Some(starting) = state.starting.as_ref() {
                let image = starting.bubble.image();
                let next = match (&ui, image) {
                    (_, None) => Some(Readiness::Fail(Fallback::Status)),
                    (None, Some(_)) => None,
                    (Some(ui), Some(_)) if ui.state.borrow().account != starting.account => Some(Readiness::Fail(Fallback::Status)),
                    (Some(ui), Some(_)) => match ui.downloads.borrow().status(&starting.account, &starting.file) {
                        Some(Status::Failed(_) | Status::Cancelled | Status::Ready(_)) => Some(Readiness::Fail(Fallback::Status)),
                        _ => None,
                    }
                    .or_else(|| Some(readiness(ui, &starting.account, &starting.file))),
                };
                match next {
                    None | Some(Readiness::Wait) => {}
                    Some(Readiness::Fail(why)) => {
                        notice = why.text();
                        if why == Fallback::AfterDownload {
                            state.deferred = state.starting.as_ref().map(|starting| Deferred { id: starting.id.clone(), account: starting.account.clone(), key: starting.file.key() });
                        }
                        state.cancel_starting();
                    }
                    Some(Readiness::Go(part, container)) => {
                        let starting = state.starting.take().expect("checked above");
                        let ui = ui.as_ref().expect("matched above");
                        let image = starting.bubble.image().expect("matched above");
                        let source = feed(ui, &starting.account, &starting.file);
                        let player = ProgressivePlayer::new_in(part, container, source, Target::Image(image), "autoaudiosink");
                        player.set_muted(starting.muted);
                        if state.viewer.root().is_some() && state.viewer.id != starting.id {
                            player.pause();
                        }
                        starting.bubble.controls.refresh(&player);
                        state.stop_current();
                        state.abort_handing();
                        state.current = Some(Current {
                            key: starting.file.key(),
                            id: starting.id,
                            account: starting.account,
                            player,
                            place: Place::Bubble,
                            bubble: Some(starting.bubble),
                        });
                    }
                }
            }
            if let Some(current) = state.current.as_ref().filter(|current| current.place == Place::Bubble) {
                let gone = current.bubble.as_ref().and_then(Bubble::image).is_none();
                let switched = ui.as_ref().is_some_and(|ui| ui.state.borrow().account != current.account);
                let fallback = current.player.fallback();
                if gone || switched || fallback.is_some() || current.player.finished() {
                    let downloading = ui.as_ref().is_some_and(|ui| ui.downloads.borrow().running(&current.account, &current.key));
                    if fallback.is_some() && !gone && !switched && downloading {
                        // It cannot play while downloading (a format the helper does not take,
                        // too heavy, a missing tail): it plays once the download is checked.
                        state.deferred = Some(Deferred { id: current.id.clone(), account: current.account.clone(), key: current.key.clone() });
                        notice = notice.or(Fallback::AfterDownload.text());
                    } else {
                        notice = notice.or(fallback.and_then(Fallback::text));
                    }
                    state.stop_current();
                } else if let Some(bubble) = &current.bubble {
                    bubble.controls.refresh(&current.player);
                }
            }
            state.step_handing();
        }
        if let (Some(ui), Some(text)) = (&ui, notice) {
            ui.notice(text);
        }
        self.0.borrow().needs_tick()
    }

    /// The ▶ in a chat bubble was pressed. Stops whatever played, starts the download if needed,
    /// asks for the tail, and starts playing once it can (the viewer's rules), with sound, the
    /// frames drawn in `image`. `muted`: it starts without sound (the bubble's mute button turns it on). Pause, a spinner and a progress line are added
    /// over `overlay` (the bubble's stage) and removed when playback stops. `round`: a round video;
    /// the image keeps its own round mask. Nothing happens when `id` already plays inline.
    #[allow(clippy::too_many_arguments)]
    pub fn play_inline(&self, ui: &Rc<Ui>, account: &str, id: &str, file: &Attachment, image: &AspectImage, overlay: &gtk::Overlay, round: bool, muted: bool) {
        if self.is_inline(id) || ui.state.borrow().account != account {
            return;
        }
        {
            let mut state = self.0.borrow_mut();
            state.ui = Rc::downgrade(ui);
            state.stop_all();
        }
        if !start_download(ui, account, file) {
            return;
        }
        let bubble = Bubble::new(&Rc::downgrade(&self.0), id, image, overlay, round);
        bubble.mount();
        self.0.borrow_mut().starting = Some(Starting { id: id.to_owned(), account: account.to_owned(), file: file.clone(), bubble, muted });
        self.ensure_tick();
    }

    /// Some video plays, or is about to, in the viewer or in a bubble.
    pub fn busy(&self) -> bool {
        let state = self.0.borrow();
        state.current.is_some() || state.starting.is_some() || state.handing.is_some()
    }

    /// Whether `id` plays (or is starting, or is handing over) in its bubble.
    pub fn is_inline(&self, id: &str) -> bool {
        let state = self.0.borrow();
        state.inline(id).is_some() || state.starting.as_ref().is_some_and(|starting| starting.id == id) || state.handing.as_ref().is_some_and(|handing| handing.id == id)
    }

    /// The downloads of `account` are being deleted: any playback of them stops, wherever it is.
    pub fn stop_account(&self, account: &str) {
        let mut state = self.0.borrow_mut();
        state.deferred = None;
        if state.current.as_ref().is_some_and(|current| current.account == account) {
            state.stop_current();
        }
        if state.starting.as_ref().is_some_and(|starting| starting.account == account) {
            state.cancel_starting();
        }
        state.abort_handing();
    }

    /// The download of `file` is being cancelled (the bubble's ✕): its playback stops, wherever
    /// it is.
    pub fn stop_for(&self, account: &str, file: &Attachment) {
        let key = file.key();
        let mut state = self.0.borrow_mut();
        if state.current.as_ref().is_some_and(|current| current.account == account && current.key == key) {
            state.stop_current();
        }
        if state.starting.as_ref().is_some_and(|starting| starting.account == account && starting.file.key() == key) {
            state.cancel_starting();
        }
        if state.deferred.as_ref().is_some_and(|deferred| deferred.account == account && deferred.key == key) {
            state.deferred = None;
        }
    }

    /// The bubble of `id` scrolled out of view (`false`): inline playback pauses. Coming back into
    /// view (`true`) does not resume it.
    pub fn visible(&self, id: &str, visible: bool) {
        if visible {
            return;
        }
        let state = self.0.borrow();
        if let Some(current) = state.inline(id) {
            current.player.pause();
            if let Some(bubble) = &current.bubble {
                bubble.controls.refresh(&current.player);
            }
        }
    }

    /// The download of `id` is `Ready` and the bubble built its verified player (`media`, from
    /// `InlinePlayback`). `true` when `id` was playing inline: the slot then keeps `media` silent
    /// and paused while it seeks it to where the progressive player is, shows it in the bubble's
    /// image with the same volume, mute (sound on) and paused state, loop off, and stops the
    /// progressive player. When `media` ends it is muted, set to loop and played from the start
    /// again, and `done` is called. Until then the caller keeps its tile from muting or pausing
    /// it (set `inline_interactive`, cleared in `done`) and leaves the image's paintable alone.
    /// `false`: nothing played inline; go on as usual.
    pub fn take_inline_handover(&self, id: &str, media: &gtk::MediaStream, done: impl FnOnce() + 'static) -> bool {
        {
            let mut guard = self.0.borrow_mut();
            let state = &mut *guard;
            let asked = state.starting.as_ref().is_some_and(|starting| starting.id == id) || state.deferred.as_ref().is_some_and(|deferred| deferred.id == id);
            if asked {
                // Asked to play, and it could not start before the download finished: it plays
                // now, from the start, with sound.
                state.stop_all();
                let ui = state.ui.upgrade();
                drop(guard);
                if let Some(ui) = ui {
                    for (_, other) in &ui.images.borrow().videos {
                        if &other.media != media && !other.media.is_muted() {
                            other.media.pause();
                            other.media.set_muted(true);
                            other.media.set_loop(true);
                            other.inline_interactive.set(false);
                        }
                    }
                }
                media.set_loop(false);
                media.set_muted(false);
                media.seek(0);
                media.play();
                back_to_preview_at_end(media, Some(Box::new(done)));
                return true;
            }
            if state.handing.as_ref().is_some_and(|handing| handing.id == id) {
                return true;
            }
            if state.inline(id).is_none() {
                return false;
            }
            let current = state.current.take().expect("checked above");
            let bubble = current.bubble.expect("a bubble plays inline");
            state.abort_handing();
            state.handing = Some(Handing { id: current.id, player: current.player, media: media.clone(), bubble, done: Some(Box::new(done)) });
            state.step_handing();
        }
        self.ensure_tick();
        true
    }

    /// Play `player` inline in a bubble, as `play_inline` does once it can start.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn adopt_inline(&self, id: &str, account: &str, key: &str, player: Rc<ProgressivePlayer>, image: &AspectImage, overlay: &gtk::Overlay, round: bool) {
        {
            let mut state = self.0.borrow_mut();
            state.stop_all();
            let bubble = Bubble::new(&Rc::downgrade(&self.0), id, image, overlay, round);
            player.show_in(Target::Image(image.clone()));
            bubble.mount();
            bubble.controls.refresh(&player);
            state.current = Some(Current { id: id.into(), account: account.into(), key: key.into(), player, place: Place::Bubble, bubble: Some(bubble) });
        }
        self.ensure_tick();
    }
    #[cfg(test)]
    fn place(&self) -> Option<Place> {
        self.0.borrow().current.as_ref().map(|current| current.place)
    }
    #[cfg(test)]
    pub(crate) fn player(&self) -> Option<Rc<ProgressivePlayer>> {
        self.0.borrow().current.as_ref().map(|current| current.player.clone())
    }
}

impl Viewer {
    /// The slot's state, claimed for this viewer: what an earlier viewer left is let go first.
    fn state(&self) -> std::cell::RefMut<'_, SlotState> {
        let mut state = self.slot.0.borrow_mut();
        if state.viewer.token != self.token {
            state.reset_viewer("");
            state.viewer.root = None;
            state.viewer.token = self.token;
        }
        state
    }

    /// From the viewer's 100 ms tick, for the current item: a video that is not in the cache.
    /// Shows "Play while downloading", starts the player once pressed, and falls back to the
    /// download status when it cannot play. A video playing in its bubble moves here.
    #[allow(clippy::too_many_arguments)]
    pub fn offer(&self, ui: &Rc<Ui>, account: &str, id: &str, file: &Attachment, root: &gtk::Overlay, picture: &gtk::Picture, status: &gtk::Label) {
        let mut guard = self.state();
        let state = &mut *guard;
        if state.viewer.id != id {
            state.reset_viewer(id);
        }
        state.viewer.root = Some(root.downgrade());
        state.ui = Rc::downgrade(ui);
        state.viewer_on(self.token, id);
        state.adopt_from_bubble(id, root, picture, status);
        let download = ui.downloads.borrow().status(account, file);
        let gone = matches!(download, Some(Status::Failed(_) | Status::Cancelled));
        if let Some(player) = state.viewer_player() {
            match player.fallback() {
                Some(why) => {
                    state.drop_viewer_player();
                    state.viewer.fallback = Some(why);
                }
                None if gone => {
                    state.drop_viewer_player();
                    state.viewer.fallback = Some(Fallback::Status);
                }
                None => {
                    status.set_visible(false);
                    return;
                }
            }
        }
        if let Some(why) = state.viewer.fallback {
            state.viewer.remove_offer();
            if let Some(text) = why.text() {
                status.set_text(text);
                status.set_visible(true);
            }
            return;
        }
        if state.viewer.starting {
            let next = if gone { Readiness::Fail(Fallback::Status) } else { readiness(ui, account, file) };
            match next {
                Readiness::Wait => {}
                Readiness::Fail(why) => {
                    state.viewer.starting = false;
                    state.viewer.fallback = Some(why);
                    if let Some(origin) = state.viewer.origin.take() {
                        origin.restore();
                    }
                    if let Some(text) = why.text() {
                        status.set_text(text);
                    }
                }
                Readiness::Go(part, container) => {
                    state.viewer.starting = false;
                    let player = ProgressivePlayer::new(part, container, feed(ui, account, file), picture, "autoaudiosink");
                    state.stop_current();
                    state.abort_handing();
                    state.viewer.mount(&player, root, status);
                    let bubble = state.viewer.origin.take();
                    state.current = Some(Current { id: id.to_owned(), account: account.to_owned(), key: file.key(), player, place: Place::Viewer, bubble });
                    status.set_visible(false);
                }
            }
            return;
        }
        if !(file.video_candidate() && offerable(download.as_ref())) {
            state.viewer.remove_offer();
            return;
        }
        if state.viewer.offer.is_none() {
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
            let (slot, weak_ui, account, file, token) = (Rc::downgrade(&self.slot.0), Rc::downgrade(ui), account.to_owned(), file.clone(), self.token);
            let id = id.to_owned();
            button.connect_clicked(move |_| press(&slot, token, &weak_ui, &account, &id, &file));
            root.add_overlay(&button);
            state.viewer.offer = Some(button);
        }
    }

    /// From the viewer's tick once the file is in the cache. While a player for `id` exists, the
    /// verified player is prepared and positioned, and `true` keeps the viewer from showing it
    /// yet. `false`: go on as usual (and call [`Viewer::settle`] after making it active).
    pub fn hand_over(&self, ui: &Rc<Ui>, id: &str, file: &Attachment, path: &Path) -> bool {
        let mut guard = self.state();
        let state = &mut *guard;
        if state.viewer.id != id {
            return false;
        }
        state.viewer_on(self.token, id);
        state.viewer.remove_offer();
        state.viewer.starting = false;
        state.viewer.fallback = None;
        if let Some(origin) = state.viewer.origin.take() {
            origin.restore();
        }
        // Playing in its bubble while the viewer shows it: the viewer's verified player goes on
        // from there, and the bubble's stops.
        if let Some(player) = state.inline(id).map(|current| current.player.clone()) {
            state.viewer.carry = Some(player.carry());
            state.stop_current();
        }
        if state.handing.as_ref().is_some_and(|handing| handing.id == id) {
            state.viewer.carry = state.handing.as_ref().map(|handing| handing.player.carry());
            state.abort_handing();
        }
        if state.starting.as_ref().is_some_and(|starting| starting.id == id) {
            state.cancel_starting();
        }
        let Some(player) = state.viewer_player() else { return false };
        if player.fallback().is_some() {
            state.drop_viewer_player();
            return false;
        }
        let Some(target) = ui.video(file, path) else {
            let since = *state.viewer.waiting_since.get_or_insert_with(Instant::now);
            if ui.images.borrow().video_failures.contains_key(&file.key()) || since.elapsed() > Duration::from_secs(20) {
                state.drop_viewer_player();
                return false;
            }
            return true;
        };
        if target.media.error().is_some() {
            state.drop_viewer_player();
            return false;
        }
        match player.hand_over(&target.media) {
            Step::Pending => true,
            Step::Ready(carry) => {
                state.viewer.carry = Some(carry);
                state.drop_viewer_player();
                false
            }
        }
    }

    /// Right after the viewer made the verified player active: carry over position, volume, mute
    /// and the paused state, once.
    pub fn settle(&self, id: &str, media: &gtk::MediaStream) {
        let mut state = self.state();
        if state.viewer.id == id {
            if let Some(carry) = state.viewer.carry.take() {
                carry.apply(media);
            }
        }
    }

    /// The viewer moved to `id`: anything for another item stops, or goes back to its bubble.
    pub fn keep_only(&self, id: &str) {
        {
            let mut state = self.state();
            if state.viewer.id != id {
                state.reset_viewer(id);
            }
            state.viewer_on(self.token, id);
        }
        self.slot.ensure_tick();
    }

    /// The viewer is closing: its player goes back to the bubble it came from while that is
    /// still there, otherwise it stops. A video it paused in a bubble stays paused.
    pub fn clear(&self) {
        {
            let mut state = self.slot.0.borrow_mut();
            if state.viewer.token != self.token {
                return;
            }
            state.reset_viewer("");
            state.viewer.root = None;
        }
        self.slot.ensure_tick();
    }

    /// Show `id` as `offer` does, without a download.
    #[cfg(test)]
    fn show(&self, id: &str, root: &gtk::Overlay, picture: &gtk::Picture, status: &gtk::Label) {
        let mut state = self.state();
        if state.viewer.id != id {
            state.reset_viewer(id);
        }
        state.viewer.root = Some(root.downgrade());
        state.viewer_on(self.token, id);
        state.adopt_from_bubble(id, root, picture, status);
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

/// "Play while downloading" was pressed: stop whatever played, start the download if needed and
/// ask for the tail.
fn press(slot: &Weak<RefCell<SlotState>>, token: u64, ui: &Weak<Ui>, account: &str, id: &str, file: &Attachment) {
    let (Some(slot), Some(ui)) = (slot.upgrade(), ui.upgrade()) else { return };
    if slot.borrow().viewer.id != id || slot.borrow().viewer.token != token || ui.state.borrow().account != account {
        return;
    }
    if !start_download(&ui, account, file) {
        return;
    }
    let mut state = slot.borrow_mut();
    state.stop_all();
    state.viewer.remove_offer();
    state.viewer.starting = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Converts one padded I420 frame with the caps the app uses to `format`; returns the output
    /// and its row stride.
    fn convert_padded(frame: Vec<u8>, width: usize, height: usize, format: &str) -> (Vec<u8>, usize) {
        let padded = padded_i420(frame, width, height).unwrap();
        let caps = gst::Caps::builder("video/x-raw").field("format", "I420").field("width", width as i32).field("height", height as i32).field("framerate", gst::Fraction::new(0, 1)).build();
        let source = gst_app::AppSrc::builder().caps(&caps).format(gst::Format::Time).build();
        let convert = gst::ElementFactory::make("videoconvert").build().unwrap();
        convert.set_property_from_str("dither", "none");
        let filter = gst::ElementFactory::make("capsfilter").property("caps", gst::Caps::builder("video/x-raw").field("format", format).build()).build().unwrap();
        let sink = gst_app::AppSink::builder().sync(false).build();
        let pipeline = gst::Pipeline::new();
        let elements = [source.upcast_ref::<gst::Element>(), &convert, &filter, sink.upcast_ref()];
        pipeline.add_many(elements).unwrap();
        gst::Element::link_many(elements).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let mut buffer = gst::Buffer::from_mut_slice(padded);
        buffer.get_mut().unwrap().set_pts(gst::ClockTime::ZERO);
        source.push_buffer(buffer).unwrap();
        let sample = sink.try_pull_sample(gst::ClockTime::from_seconds(5)).unwrap_or_else(|| panic!("{width}x{height}: no frame came out"));
        let bytes = sample.buffer().unwrap().map_readable().unwrap().as_slice().to_vec();
        pipeline.set_state(gst::State::Null).unwrap();
        let stride = bytes.len() / height;
        (bytes, stride)
    }

    /// The padded frame goes through `videoconvert` unchanged: the luma exactly (to GRAY8), and
    /// each chroma row stays one colour across the width (a wrong stride shears rows into each
    /// other).
    #[test]
    fn padded_i420_goes_through_videoconvert() {
        gst::init().unwrap();
        for (width, height) in [(1138usize, 640usize), (90, 64), (34, 20), (584, 584), (1270, 714)] {
            let (cw, ch) = (width / 2, height / 2);
            // Limited range, as I420 video is.
            let luma: Vec<u8> = (0..height).flat_map(|row| (0..width).map(move |column| (16 + (row * 31 + column * 7) % 220) as u8)).collect();
            let chroma = |value: fn(usize) -> u8| (0..ch).flat_map(move |row| std::iter::repeat_n(value(row), cw)).collect::<Vec<u8>>();
            let mut frame = luma.clone();
            frame.extend(chroma(|_| 128));
            frame.extend(chroma(|_| 128));
            let (gray, stride) = convert_padded(frame, width, height, "GRAY8");
            // Depending on the size videoconvert takes the luma as it is or stretches 16..235 to
            // 0..255, with some rounding. A sheared frame is off by tens on average either way; a
            // right one by a few at most.
            let (mut same, mut stretched) = (0., 0.);
            for row in 0..height {
                for column in 0..width {
                    let (input, got) = (f64::from(luma[row * width + column]), f64::from(gray[row * stride + column]));
                    same += (got - input).abs();
                    stretched += (got - (input - 16.) * 255. / 219.).abs();
                }
            }
            let error = same.min(stretched) / (width * height) as f64;
            assert!(error < 4., "{width}x{height} luma is off by {error:.1} on average");
            let mut frame = vec![128u8; width * height];
            frame.extend(chroma(|row| (40 + row * 37 % 180) as u8));
            frame.extend(chroma(|row| (200 - row * 23 % 150) as u8));
            let (rgba, stride) = convert_padded(frame, width, height, "RGBA");
            for row in 0..height {
                let first = &rgba[row * stride..][..4];
                for column in 0..width {
                    assert_eq!(&rgba[row * stride + column * 4..][..4], first, "{width}x{height} chroma at {column},{row}");
                }
            }
        }
        assert!(padded_i420(vec![0; 5], 2, 2).is_none(), "a frame of the wrong size");
    }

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

    fn attachment(name: &str) -> Attachment {
        Attachment {
            wire_url: format!("https://upload.example.invalid/{name}.mp4"),
            name: format!("{name}.mp4"),
            mime: "video/mp4".into(),
            size: None,
            width: None,
            height: None,
            hashes: Default::default(),
            manual: false,
            sticker: false,
            voice: false,
        }
    }

    /// A bubble's image and stage, and a player over the fixture already playing in it.
    fn playing_inline(slot: &Slot, id: &str, part: &Part) -> (AspectImage, gtk::Overlay, Rc<ProgressivePlayer>) {
        let image = AspectImage::thumbnail(320, false);
        let overlay = gtk::Overlay::new();
        let player = ProgressivePlayer::new_in(part.0.clone(), Container::Mp4, || Feed::Complete, Target::Image(image.clone()), "fakesink");
        slot.adopt_inline(id, "me@example.org", &attachment(id).key(), player.clone(), &image, &overlay, false);
        assert!(wait(Duration::from_secs(20), || player.position_ms() >= 300 || player.fallback().is_some()), "inline playback advances");
        assert_eq!(player.fallback(), None);
        (image, overlay, player)
    }

    /// Not a check: plays `MONOGRAM_SAMPLE_VIDEO` (container from its extension) inline in a real
    /// window while the file grows, then writes what the window shows and the sink's own frame as
    /// PNGs to `MONOGRAM_SAMPLE_OUT`.
    #[test]
    #[ignore = "needs a display and a sample video"]
    fn progressive_ui_sample_screenshot() {
        on_gtk_thread(|| {
            let Ok(source) = std::env::var("MONOGRAM_SAMPLE_VIDEO") else {
                eprintln!("skipped: set MONOGRAM_SAMPLE_VIDEO and MONOGRAM_SAMPLE_OUT");
                return;
            };
            let source = PathBuf::from(source);
            let out = PathBuf::from(std::env::var("MONOGRAM_SAMPLE_OUT").unwrap());
            let container = if source.extension().is_some_and(|e| e == "webm" || e == "mkv") { Container::Matroska } else { Container::Mp4 };
            let bytes = std::fs::read(&source).unwrap();
            let part = Part::new(&[]);
            let ranges = Rc::new(RefCell::new(Vec::<(u64, u64)>::new()));
            let complete = Rc::new(Cell::new(false));
            let image = AspectImage::thumbnail(320, false);
            let overlay = gtk::Overlay::new();
            overlay.set_child(Some(&image));
            let window = gtk::Window::new();
            window.set_default_size(400, 400);
            window.set_child(Some(&overlay));
            window.present();
            let player = {
                let (ranges, complete) = (ranges.clone(), complete.clone());
                ProgressivePlayer::new_in(
                    part.0.clone(),
                    container,
                    move || if complete.get() { Feed::Complete } else { Feed::Ranges(ranges.borrow().clone()) },
                    Target::Image(image.clone()),
                    "fakesink",
                )
            };
            let slot = Slot::default();
            slot.adopt_inline("clip", "me@example.org", &attachment("clip").key(), player.clone(), &image, &overlay, false);
            // The file grows by a twentieth every 300 ms.
            let step = bytes.len().div_ceil(20);
            let written = Rc::new(Cell::new(0usize));
            {
                let (path, bytes, ranges, written, complete) = (part.0.clone(), bytes.clone(), ranges.clone(), written.clone(), complete.clone());
                glib::timeout_add_local(Duration::from_millis(300), move || {
                    let from = written.get();
                    if from >= bytes.len() {
                        complete.set(true);
                        return glib::ControlFlow::Break;
                    }
                    let to = (from + step).min(bytes.len());
                    let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&path) else { return glib::ControlFlow::Break };
                    if file.write_all(&bytes[from..to]).and_then(|()| file.flush()).is_err() {
                        return glib::ControlFlow::Break;
                    }
                    written.set(to);
                    *ranges.borrow_mut() = vec![(0, to as u64)];
                    glib::ControlFlow::Continue
                });
            }
            let played = wait(Duration::from_secs(60), || player.position_ms() >= 2500 || player.fallback().is_some());
            eprintln!(
                "sample: played={played} position={} ms fallback={:?} header={:?} written={} of {}",
                player.position_ms(),
                player.fallback(),
                player.header().map(|h| (h.width, h.height, h.has_audio)),
                written.get(),
                bytes.len()
            );
            wait(Duration::from_millis(300), || false);
            let renderer = window.native().unwrap().renderer().unwrap();
            let save = |paintable: &gdk::Paintable, width: f64, height: f64, name: &str| {
                let snapshot = gtk::Snapshot::new();
                paintable.snapshot(&snapshot, width, height);
                match snapshot.to_node() {
                    Some(node) => {
                        renderer.render_texture(&node, None).save_to_png(out.join(name)).unwrap();
                        eprintln!("sample: wrote {name}");
                    }
                    None => eprintln!("sample: {name} is empty"),
                }
            };
            let shown = gtk::WidgetPaintable::new(Some(&window));
            save(shown.upcast_ref(), f64::from(window.width()), f64::from(window.height()), "window.png");
            match image.paintable() {
                Some(frame) => {
                    eprintln!("sample: image paintable {} {}x{}", frame.type_().name(), frame.intrinsic_width(), frame.intrinsic_height());
                    save(&frame.current_image(), f64::from(frame.intrinsic_width().max(1)), f64::from(frame.intrinsic_height().max(1)), "frame.png");
                }
                None => eprintln!("sample: the image has no paintable"),
            }
            drop(slot);
            window.close();
        });
    }

    #[test]
    #[ignore = "needs a display"]
    fn progressive_ui_starting_a_second_player_stops_the_first() {
        on_gtk_thread(|| {
            let part = Part::new(&fixture("video-with-aac.mp4"));
            let slot = Slot::default();
            let (image, overlay, first) = playing_inline(&slot, "first", &part);
            assert!(first.session_id().is_some());
            assert!(slot.is_inline("first"));
            assert!(overlay.observe_children().n_items() > 0, "the inline controls are shown");
            let (_image, _overlay, second) = playing_inline(&slot, "second", &part);
            assert!(first.session_id().is_none(), "the first helper was aborted");
            assert!(first.fallback().is_some());
            assert!(!slot.is_inline("first") && slot.is_inline("second"));
            assert!(Rc::ptr_eq(&slot.player().unwrap(), &second));
            assert_eq!(overlay.observe_children().n_items(), 0, "the first bubble's controls are gone");
            assert!(image.paintable().is_none(), "the first bubble shows what it showed before");
            drop(slot);
        });
    }

    #[test]
    #[ignore = "needs a display"]
    fn progressive_ui_inline_moves_to_the_viewer_and_back() {
        on_gtk_thread(|| {
            let part = Part::new(&fixture("video-with-aac.mp4"));
            let slot = Slot::default();
            let (image, _overlay, player) = playing_inline(&slot, "clip", &part);
            let session = player.session_id();
            let before = player.position_ms();
            let viewer = slot.viewer();
            let (root, picture, status) = (gtk::Overlay::new(), gtk::Picture::new(), gtk::Label::new(None));
            viewer.show("clip", &root, &picture, &status);
            assert_eq!(slot.place(), Some(Place::Viewer));
            assert!(Rc::ptr_eq(&slot.player().unwrap(), &player), "the same player");
            assert_eq!(player.session_id(), session, "the helper was not restarted");
            assert!(player.position_ms().abs_diff(before) <= 500, "{} ms, was {before} ms", player.position_ms());
            assert!(player.controls().parent().is_some_and(|parent| parent == root), "the viewer's controls are shown");
            assert!(!slot.is_inline("clip"));
            wait(Duration::from_millis(300), || false);
            assert_eq!(player.session_id(), session);
            assert!(picture.paintable().is_some(), "frames go to the viewer");
            // Closing the viewer: back to the bubble, still the same player.
            viewer.clear();
            assert_eq!(slot.place(), Some(Place::Bubble));
            assert!(Rc::ptr_eq(&slot.player().unwrap(), &player));
            assert_eq!(player.session_id(), session);
            assert!(player.controls().parent().is_none());
            assert!(slot.is_inline("clip"));
            // Again, but the bubble is gone when the viewer closes: it stops.
            let viewer = slot.viewer();
            viewer.show("clip", &root, &picture, &status);
            assert_eq!(slot.place(), Some(Place::Viewer));
            drop(image);
            viewer.clear();
            assert!(slot.player().is_none(), "stopped");
            assert!(player.session_id().is_none(), "the helper was aborted");
        });
    }

    #[test]
    #[ignore = "needs a display"]
    fn progressive_ui_cancel_stops_inline_playback() {
        on_gtk_thread(|| {
            let part = Part::new(&fixture("video-with-aac.mp4"));
            let slot = Slot::default();
            let (_image, overlay, player) = playing_inline(&slot, "clip", &part);
            // Another file, or another account, is left alone.
            slot.stop_for("me@example.org", &attachment("other"));
            slot.stop_for("someone@example.org", &attachment("clip"));
            assert!(slot.is_inline("clip"));
            slot.stop_for("me@example.org", &attachment("clip"));
            assert!(!slot.is_inline("clip") && slot.player().is_none());
            assert!(player.session_id().is_none(), "the helper was aborted");
            assert_eq!(overlay.observe_children().n_items(), 0);
        });
    }

    #[test]
    #[ignore = "needs a display"]
    fn progressive_ui_inline_handover_keeps_position_and_sound() {
        on_gtk_thread(|| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/video-with-aac.mp4");
            let ready = std::thread::spawn(crate::video_ui::initialize).join().unwrap();
            assert!(ready, "playback initializes");
            let target = crate::video_ui::Playback::new(crate::downloads::VerifiedFile(std::fs::File::open(&path).unwrap())).expect("the verified player");
            assert!(wait(Duration::from_secs(15), || target.media.is_prepared()), "the verified player is prepared");
            let part = Part::new(&std::fs::read(&path).unwrap());
            let slot = Slot::default();
            let (image, overlay, player) = playing_inline(&slot, "clip", &part);
            assert!(wait(Duration::from_secs(20), || player.position_ms() >= 800), "playback advances");
            assert!(!player.carry().muted, "inline playback has sound");
            let done = Rc::new(Cell::new(false));
            let flag = done.clone();
            assert!(slot.take_inline_handover("clip", &target.media, move || flag.set(true)));
            // Held still from here while the verified player seeks.
            let at = player.position_ms();
            assert!(wait(Duration::from_secs(15), || !slot.is_inline("clip")), "the handover finishes");
            let now = (target.media.timestamp() / 1000) as u64;
            assert!(now.abs_diff(at) <= 500, "verified player at {now} ms, progressive at {at} ms");
            assert!(!target.media.is_muted(), "the sound stays on");
            assert!(!target.media.is_loop(), "plays to the end");
            assert!(target.media.is_playing());
            assert_eq!(image.paintable(), Some(target.media.clone().upcast()), "the bubble shows the verified player");
            assert!(player.session_id().is_none(), "the helper was stopped");
            assert_eq!(overlay.observe_children().n_items(), 0, "the inline controls are gone");
            assert!(!slot.take_inline_handover("clip", &target.media, || {}), "only once");
            // After the end: the usual muted, looping preview.
            target.media.seek(target.media.duration().saturating_sub(300_000).max(0));
            assert!(wait(Duration::from_secs(10), || done.get()), "the end is noticed");
            assert!(target.media.is_muted() && target.media.is_loop());
            target.media.pause();
        });
    }

    #[test]
    #[ignore = "needs a display"]
    fn progressive_ui_out_of_view_pauses_and_stays_paused() {
        on_gtk_thread(|| {
            let part = Part::new(&fixture("video-with-aac.mp4"));
            let slot = Slot::default();
            let (_image, _overlay, player) = playing_inline(&slot, "clip", &part);
            slot.visible("other", false);
            assert!(player.wants_play(), "another bubble does not matter");
            slot.visible("clip", false);
            assert!(!player.wants_play(), "paused");
            let at = player.position_ms();
            slot.visible("clip", true);
            wait(Duration::from_millis(600), || false);
            assert!(!player.wants_play(), "coming back into view does not resume");
            assert!(player.position_ms().abs_diff(at) <= 150, "stays at {at} ms: {}", player.position_ms());
            // A tap resumes it.
            let slot_state = Rc::downgrade(&slot.0);
            inline_toggle(&slot_state, "clip");
            assert!(player.wants_play());
        });
    }

    #[test]
    #[ignore = "needs a display"]
    fn progressive_ui_viewer_on_another_item_pauses_inline() {
        on_gtk_thread(|| {
            let part = Part::new(&fixture("video-with-aac.mp4"));
            let slot = Slot::default();
            let (_image, _overlay, player) = playing_inline(&slot, "clip", &part);
            let play_shown = |slot: &Slot| slot.0.borrow().current.as_ref().and_then(|current| current.bubble.as_ref()).is_some_and(|bubble| bubble.controls.play.is_visible());
            // Creating a viewer pauses it at once.
            let viewer = slot.viewer();
            assert!(!player.wants_play(), "paused when the viewer is created");
            viewer.keep_only("other");
            assert!(!player.wants_play() && slot.place() == Some(Place::Bubble));
            let (root, picture, status) = (gtk::Overlay::new(), gtk::Picture::new(), gtk::Label::new(None));
            viewer.show("other", &root, &picture, &status);
            wait(Duration::from_millis(300), || false);
            assert!(!player.wants_play(), "stays paused while the viewer shows another item");
            // Closing the viewer does not resume it; the centre Play button shows.
            viewer.clear();
            wait(Duration::from_millis(300), || false);
            assert!(!player.wants_play());
            assert_eq!(slot.place(), Some(Place::Bubble));
            assert!(play_shown(&slot), "the Play button is shown");
            // A viewer opening on the same video: it goes on, in the viewer.
            inline_toggle(&Rc::downgrade(&slot.0), "clip");
            assert!(player.wants_play());
            let viewer = slot.viewer();
            assert!(!player.wants_play());
            viewer.keep_only("clip");
            viewer.show("clip", &root, &picture, &status);
            assert!(player.wants_play(), "resumed");
            assert_eq!(slot.place(), Some(Place::Viewer));
            // Swiping to another item: back to the bubble, paused.
            viewer.keep_only("other");
            assert_eq!(slot.place(), Some(Place::Bubble));
            assert!(!player.wants_play(), "paused behind a viewer on another item");
            assert!(play_shown(&slot));
            viewer.clear();
            assert!(!player.wants_play());
        });
    }
}
