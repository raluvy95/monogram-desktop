// SPDX-License-Identifier: GPL-3.0-or-later
//! Private video preview helper: decodes a video that may still be downloading into raw I420
//! frames and raw PCM. Launched only inside bubblewrap by the main process, which never demuxes or
//! decodes video itself.
//!
//! Layout inside the sandbox: the source is `/in/source`, a read-only bind of the growing `.part`
//! file. There is no network, no other file and no device. The helper receives no URL, key or IV.
//!
//!   `play <mp4|matroska> <start_ms>` decodes from `start_ms` and writes `video_records` to stdout
//!   `selftest`                       proves the seccomp filter (see `helper_hardening`)
//!   `build`                          prints which build this is
//!
//! Control on stdin while playing, one line each: `have <start> <end>` (a plaintext byte range is
//! now in the file), `done` (the file is complete), `abort` (stop now). End of stdin also stops.
//! A read the demuxer makes in a range that has not arrived blocks until a `have` covers it.
//!
//! The pipeline is explicit (no `decodebin`, no pipeline strings): `qtdemux` or `matroskademux`,
//! the first video track (H.264, HEVC, VP8, VP9, AV1) and the first audio track (AAC, Opus,
//! Vorbis); other tracks are ignored. Video is rotated by its orientation tag, scaled to fit
//! 1920x1080 (1080x1920 for portrait), rounded to even dimensions and converted to I420. Audio is
//! S16LE, 48 kHz, stereo, in chunks of at most 100 ms. Timestamps are stream time.
//!
//! Exit codes: 2 hardening failed, 3 bad arguments or control line, 5 pipeline failure or stall,
//! 6 source larger than 4096x4096, 7 unsupported stream or codec, 8 a needed GStreamer plugin is
//! not installed.
#[path = "../helper_hardening.rs"]
mod helper_hardening;
#[path = "../video_records.rs"]
mod video_records;

use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use std::{
    fs::File,
    io::{BufRead, Read, Write},
    os::unix::fs::FileExt,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use video_records::{Header, Record};

const SOURCE: &str = "/in/source";
const RATE: i32 = 48_000;
/// Bytes per 100 ms of S16LE stereo at 48 kHz.
const MAX_CHUNK: usize = video_records::MAX_PCM as usize;
/// Largest source frame accepted, before scaling.
const MAX_SOURCE: i32 = 4096;
/// The box frames are fitted into: landscape, or the same turned for portrait.
const BOX_LONG: f64 = 1920.0;
const BOX_SHORT: f64 = 1080.0;
/// The largest single read served to the demuxer.
const MAX_READ: u64 = 64 * 1024 * 1024;
/// The size of matroskademux's look-ahead reads.
const LOOKAHEAD: u64 = 64 * 1024;
/// Compressed data buffered per track between the demuxer and its decoder.
const QUEUE_BYTES: u32 = 32 * 1024 * 1024;
/// No progress for this long while neither waiting for bytes nor for the reader is a stall.
const STALL: Duration = Duration::from_secs(15);
/// A Playable record is sent each time decoding gets this much further.
const PLAYABLE_STEP_MS: u64 = 250;
/// CPU budget. Waiting for bytes or for the reader costs none.
const CPU_SECONDS: u64 = 3600;

const FAILED: i32 = 5;
const LIMIT: i32 = 6;
const UNSUPPORTED: i32 = 7;
const MISSING: i32 = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Container {
    Mp4,
    Matroska,
}

fn exit_now(code: i32) -> ! {
    let _ = std::io::stdout().flush();
    unsafe { libc::_exit(code) }
}

fn started() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}
fn now_ms() -> u64 {
    started().elapsed().as_millis() as u64
}

/// What the watchdog needs to tell a stall from waiting.
#[derive(Default)]
struct Activity {
    last: AtomicU64,
    /// The source is blocked until more bytes arrive.
    waiting: AtomicBool,
    /// A thread is blocked writing to stdout (the reader is not reading).
    writing: AtomicUsize,
}
impl Activity {
    fn progress(&self) {
        self.last.store(now_ms(), Ordering::SeqCst);
    }
}

/// Why playback cannot go on, set from streaming threads.
#[derive(Default)]
struct Flags {
    rejected: AtomicBool,
    missing: AtomicBool,
    too_large: AtomicBool,
}
impl Flags {
    fn code(&self) -> Option<i32> {
        if self.too_large.load(Ordering::SeqCst) {
            Some(LIMIT)
        } else if self.missing.load(Ordering::SeqCst) {
            Some(MISSING)
        } else if self.rejected.load(Ordering::SeqCst) {
            Some(UNSUPPORTED)
        } else {
            None
        }
    }
}

/// Records on stdout. Playable and Waiting records before the header are dropped, since the reader
/// refuses them.
struct Out {
    inner: Mutex<OutState>,
    activity: Arc<Activity>,
}
struct OutState {
    header_sent: bool,
    playable_ms: u64,
}
impl Out {
    /// Write one record; false if it was dropped.
    fn emit(&self, record: &Record) -> bool {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match record {
            Record::Header(_) => state.header_sent = true,
            Record::Playable { ms } => {
                if !state.header_sent || *ms <= state.playable_ms {
                    return false;
                }
                state.playable_ms = *ms;
            }
            Record::Waiting { .. } if !state.header_sent => return false,
            _ => {}
        }
        self.write(&video_records::encode(record));
        true
    }
    fn write(&self, bytes: &[u8]) {
        self.activity.writing.fetch_add(1, Ordering::SeqCst);
        let mut out = std::io::stdout().lock();
        let written = out.write_all(bytes).and_then(|()| out.flush());
        self.activity.writing.fetch_sub(1, Ordering::SeqCst);
        if written.is_err() {
            // The reader went away: playback stopped. Not an error.
            exit_now(0);
        }
        self.activity.progress();
    }
    /// Playable up to `ms`, sent when it has grown by a step.
    fn decoded_up_to(&self, ms: u64) {
        let last = self.inner.lock().unwrap_or_else(|e| e.into_inner()).playable_ms;
        if ms >= last + PLAYABLE_STEP_MS {
            self.emit(&Record::Playable { ms });
        }
    }
}

// ---- the source: reads of /in/source that wait for the bytes to arrive ----

#[derive(Clone, Copy)]
struct Request {
    id: u64,
    offset: u64,
    len: u64,
}

#[derive(Default)]
struct SourceState {
    /// Available byte ranges, sorted, merged, half-open.
    ranges: Vec<(u64, u64)>,
    done: bool,
    /// Where the next read starts (appsrc's position).
    offset: u64,
    request: Option<Request>,
    next_id: u64,
    /// MP4: a `moov` box has been read.
    moov_seen: bool,
    /// MP4: that `moov` has an `mvex`, so the samples are in `moof` fragments further on.
    fragmented: bool,
}
impl SourceState {
    fn add(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        self.ranges.push((start, end));
        self.ranges.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(self.ranges.len());
        for (s, e) in self.ranges.drain(..) {
            match merged.last_mut() {
                Some(last) if s <= last.1 => last.1 = last.1.max(e),
                _ => merged.push((s, e)),
            }
        }
        self.ranges = merged;
    }
    fn covers(&self, start: u64, end: u64) -> bool {
        self.ranges.iter().any(|(s, e)| *s <= start && end <= *e)
    }
    /// The first byte of `[start, end)` that is not available.
    fn first_missing(&self, start: u64) -> u64 {
        self.ranges.iter().find(|(s, e)| *s <= start && start < *e).map_or(start, |(_, e)| *e)
    }
    /// End of the bytes available from 0 without a gap.
    fn edge(&self) -> u64 {
        self.ranges.first().filter(|(s, _)| *s == 0).map_or(0, |(_, e)| *e)
    }
}

struct Source {
    state: Mutex<SourceState>,
    changed: Condvar,
    /// The demuxer has exposed its streams.
    exposed: AtomicBool,
    container: Container,
}

enum Decision {
    Serve(u64),
    End,
    Wait(u64),
}

impl Source {
    fn lock(&self) -> std::sync::MutexGuard<'_, SourceState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn decide(&self, state: &SourceState, request: Request, file: &File) -> Decision {
        let end = request.offset.saturating_add(request.len.min(MAX_READ));
        if state.done {
            let length = file.metadata().map_or(0, |m| m.len());
            return if request.offset >= length { Decision::End } else { Decision::Serve(end.min(length)) };
        }
        if state.covers(request.offset, end) {
            return Decision::Serve(end);
        }
        // matroskademux reads in 64 KiB look-ahead chunks and accepts fewer bytes; reads of any
        // other size are for exactly one element and wait for all of it.
        let available = state.first_missing(request.offset);
        if self.container == Container::Matroska && request.len == LOOKAHEAD && available > request.offset {
            return Decision::Serve(available);
        }
        // A read that jumps past every byte available from the start, into a gap, is the demuxer
        // looking ahead: qtdemux walking top-level boxes past the last `mdat` once it has the
        // `moov`, or matroskademux looking for the Cues at the end. Waiting would hold playback
        // until the download ends, so it is answered with end of stream; the demuxer then plays
        // from what it has. Reads that continue from available data always wait.
        // A read no file could reach: qtdemux probing for the `mfro` index at the end of a file
        // whose size it does not know.
        if request.offset > MAX_OFFSET {
            return Decision::End;
        }
        // In a fragmented MP4, qtdemux jumps from each `moof` over its `mdat` to the next `moof`:
        // that is the rest of the video, not a look ahead, so it waits like any other read.
        let jump = !state.covers(request.offset, request.offset + 1) && request.offset > state.edge();
        let speculative = match self.container {
            Container::Mp4 => !self.exposed.load(Ordering::SeqCst) && state.moov_seen && !state.fragmented,
            Container::Matroska => true,
        };
        if jump && speculative {
            Decision::End
        } else {
            Decision::Wait(state.first_missing(request.offset))
        }
    }

    /// Serve the demuxer's reads, waiting for bytes as needed. Runs on its own thread so that the
    /// streaming thread waits inside appsrc, where a flushing seek can wake it.
    fn feed(&self, appsrc: &gst_app::AppSrc, file: &File, out: &Out, activity: &Activity) {
        let mut warned: Option<u64> = None;
        loop {
            let mut state = self.lock();
            let Some(request) = state.request else {
                drop(self.changed.wait_timeout(state, Duration::from_millis(500)));
                continue;
            };
            match self.decide(&state, request, file) {
                Decision::Serve(end) => {
                    activity.waiting.store(false, Ordering::SeqCst);
                    let mut data = vec![0u8; (end - request.offset) as usize];
                    let mut filled = 0;
                    while filled < data.len() {
                        match file.read_at(&mut data[filled..], request.offset + filled as u64) {
                            Ok(0) => break,
                            Ok(n) => filled += n,
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                            Err(_) => break,
                        }
                    }
                    data.truncate(filled);
                    state.request = None;
                    if data.is_empty() {
                        let _ = appsrc.end_of_stream();
                    } else {
                        if self.container == Container::Mp4 && data.len() >= 8 && &data[4..8] == b"moov" {
                            state.moov_seen = true;
                            state.fragmented = moov_has_mvex(&data);
                        }
                        state.offset = request.offset + data.len() as u64;
                        // Pushed under the lock, so a newer request cannot receive stale bytes.
                        let _ = appsrc.push_buffer(gst::Buffer::from_mut_slice(data));
                    }
                    activity.progress();
                }
                Decision::End => {
                    activity.waiting.store(false, Ordering::SeqCst);
                    state.request = None;
                    let _ = appsrc.end_of_stream();
                    activity.progress();
                }
                Decision::Wait(offset) => {
                    activity.waiting.store(true, Ordering::SeqCst);
                    if warned != Some(request.id) {
                        drop(state);
                        // Never write while holding the lock: the reader may not be reading.
                        // Before the header the record is dropped and tried again on the next wake.
                        if out.emit(&Record::Waiting { offset }) {
                            warned = Some(request.id);
                            continue;
                        }
                        state = self.lock();
                    }
                    drop(self.changed.wait_timeout(state, Duration::from_millis(500)));
                }
            }
        }
    }
}

/// Read control lines until `abort` or the end of stdin, then exit.
fn control(source: &Source, out: &Out, duration_ms: &AtomicU64) -> ! {
    let stdin = std::io::stdin();
    let mut line = String::new();
    loop {
        line.clear();
        match stdin.lock().take(256).read_line(&mut line) {
            Ok(0) | Err(_) => exit_now(0),
            Ok(_) => {}
        }
        let words: Vec<&str> = line.split_ascii_whitespace().collect();
        match words.as_slice() {
            ["have", start, end] => {
                let (Ok(start), Ok(end)) = (start.parse::<u64>(), end.parse::<u64>()) else { exit_now(3) };
                source.lock().add(start, end);
                source.changed.notify_all();
            }
            ["done"] => {
                source.lock().done = true;
                source.changed.notify_all();
                let duration = duration_ms.load(Ordering::SeqCst);
                if duration > 0 {
                    out.emit(&Record::Playable { ms: duration });
                }
            }
            ["abort"] => exit_now(0),
            [] => {}
            _ => exit_now(3),
        }
    }
}

// ---- the pipeline ----

fn make(factory: &str) -> Result<gst::Element, i32> {
    gst::ElementFactory::make(factory).build().map_err(|_| MISSING)
}
/// The first of `factories` that exists (a distribution may ship one decoder and not another).
fn make_first(factories: &[&str]) -> Result<gst::Element, i32> {
    factories.iter().find_map(|name| gst::ElementFactory::make(name).build().ok()).ok_or(MISSING)
}

/// Parser and decoder for a demuxed video stream, from a fixed list.
fn video_decoder(structure: &gst::StructureRef) -> Result<Vec<gst::Element>, i32> {
    Ok(match structure.name().as_str() {
        "video/x-h264" => vec![make("h264parse")?, make_first(&["avdec_h264", "openh264dec"])?],
        "video/x-h265" => vec![make("h265parse")?, make_first(&["avdec_h265", "libde265dec"])?],
        "video/x-vp8" => vec![make_first(&["vp8dec", "avdec_vp8"])?],
        "video/x-vp9" => vec![make_first(&["vp9dec", "avdec_vp9"])?],
        "video/x-av1" => vec![make("av1parse")?, make_first(&["dav1ddec", "av1dec"])?],
        _ => return Err(UNSUPPORTED),
    })
}
fn audio_decoder(structure: &gst::StructureRef) -> Result<Vec<gst::Element>, i32> {
    Ok(match structure.name().as_str() {
        "audio/mpeg" if matches!(structure.get::<i32>("mpegversion"), Ok(2 | 4)) => {
            vec![make("aacparse")?, make_first(&["faad", "avdec_aac"])?]
        }
        "audio/x-opus" => vec![make("opusdec")?],
        "audio/x-vorbis" => vec![make("vorbisdec")?],
        _ => return Err(UNSUPPORTED),
    })
}

fn audio_caps() -> gst::Caps {
    gst::Caps::builder("audio/x-raw")
        .field("format", "S16LE")
        .field("rate", RATE)
        .field("channels", 2i32)
        .field("layout", "interleaved")
        .build()
}

/// Fit a frame of `width` x `height` with pixel aspect `par` into the box, keeping its shape.
fn fit(width: i32, height: i32, par: (i32, i32)) -> (u32, u32) {
    let shown_width = f64::from(width) * f64::from(par.0.max(1)) / f64::from(par.1.max(1));
    let shown_height = f64::from(height);
    let (box_w, box_h) = if shown_width >= shown_height { (BOX_LONG, BOX_SHORT) } else { (BOX_SHORT, BOX_LONG) };
    let scale = (box_w / shown_width).min(box_h / shown_height).min(1.0);
    let even = |v: f64| ((v.round() as u32) & !1).max(2);
    (even(shown_width * scale), even(shown_height * scale))
}

fn too_big(structure: &gst::StructureRef) -> bool {
    let w = structure.get::<i32>("width").unwrap_or(0);
    let h = structure.get::<i32>("height").unwrap_or(0);
    w > MAX_SOURCE || h > MAX_SOURCE
}

/// Larger than any file the helper reads (2^60 bytes).
const MAX_OFFSET: u64 = 1 << 60;

/// Whether the `moov` box at the start of `data` has an `mvex` child (a fragmented MP4).
fn moov_has_mvex(data: &[u8]) -> bool {
    let size = data.get(..4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let moov = &data[..size.clamp(8, data.len().max(8)).min(data.len())];
    let mut at = 8;
    while at + 8 <= moov.len() {
        let child = u32::from_be_bytes([moov[at], moov[at + 1], moov[at + 2], moov[at + 3]]) as usize;
        if &moov[at + 4..at + 8] == b"mvex" {
            return true;
        }
        if child < 8 {
            return false;
        }
        at += child;
    }
    false
}

/// An I420 frame in the tightly packed layout the records carry. GStreamer's default layout pads
/// each plane's rows to 4 bytes.
fn tight_i420(data: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    let tight = width * height * 3 / 2;
    if data.len() == tight {
        return Some(data.to_vec());
    }
    let (chroma_w, chroma_h) = (width / 2, height / 2);
    let (luma_stride, chroma_stride) = ((width + 3) & !3, (chroma_w + 3) & !3);
    let u_at = luma_stride * height;
    let v_at = u_at + chroma_stride * chroma_h;
    if data.len() < v_at + chroma_stride * chroma_h {
        return None;
    }
    let mut frame = Vec::with_capacity(tight);
    for row in 0..height {
        frame.extend_from_slice(&data[row * luma_stride..][..width]);
    }
    for plane in [u_at, v_at] {
        for row in 0..chroma_h {
            frame.extend_from_slice(&data[plane + row * chroma_stride..][..chroma_w]);
        }
    }
    Some(frame)
}

fn stream_time(sample: &gst::Sample, pts: gst::ClockTime) -> Option<u64> {
    let segment = sample.segment()?.downcast_ref::<gst::ClockTime>()?;
    segment.to_stream_time(pts).map(|t| t.nseconds())
}

struct Shared {
    out: Arc<Out>,
    flags: Arc<Flags>,
    /// Output frame size, fixed once the header is sent.
    dims: Arc<Mutex<Option<(u32, u32)>>>,
    locked: Arc<AtomicBool>,
    video: AtomicBool,
    audio: AtomicBool,
    video_sink: OnceLock<gst_app::AppSink>,
    has_audio: AtomicBool,
}

fn link_chain(pipeline: &gst::Pipeline, pad: &gst::Pad, chain: &[gst::Element]) -> Option<()> {
    for element in chain {
        pipeline.add(element).ok()?;
    }
    gst::Element::link_many(chain).ok()?;
    for element in chain {
        element.sync_state_with_parent().ok()?;
    }
    pad.link(&chain.first()?.static_pad("sink")?).ok()?;
    Some(())
}

fn queue() -> Result<gst::Element, i32> {
    let queue = make("queue")?;
    queue.set_property("max-size-buffers", 0u32);
    queue.set_property("max-size-time", 0u64);
    queue.set_property("max-size-bytes", QUEUE_BYTES);
    Ok(queue)
}

fn video_branch(shared: &Arc<Shared>, structure: &gst::StructureRef) -> Result<Vec<gst::Element>, i32> {
    if too_big(structure) {
        return Err(LIMIT);
    }
    let mut chain = vec![queue()?];
    chain.extend(video_decoder(structure)?);
    let convert = make("videoconvert")?;
    let flip = make("videoflip")?;
    flip.set_property_from_str("video-direction", "auto");
    let scale = make("videoscale")?;
    let filter = make("capsfilter")?;
    filter.set_property("caps", gst::Caps::builder("video/x-raw").field("format", "I420").build());
    let sink = make("appsink")?.downcast::<gst_app::AppSink>().map_err(|_| FAILED)?;
    sink.set_property("sync", false);
    sink.set_property("enable-last-sample", false);
    sink.set_max_buffers(2);

    // The decoder's output size is checked before anything is converted.
    let flags = shared.flags.clone();
    convert.static_pad("sink").ok_or(FAILED)?.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        if let Some(gst::PadProbeData::Event(event)) = &info.data
            && let gst::EventView::Caps(caps) = event.view()
            && caps.caps().structure(0).is_some_and(too_big)
        {
            flags.too_large.store(true, Ordering::SeqCst);
            return gst::PadProbeReturn::Drop;
        }
        gst::PadProbeReturn::Ok
    });
    // The rotated size decides the output size, until the header has fixed it.
    let (weak_filter, locked) = (filter.downgrade(), shared.locked.clone());
    scale.static_pad("sink").ok_or(FAILED)?.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        if let Some(gst::PadProbeData::Event(event)) = &info.data
            && let gst::EventView::Caps(caps) = event.view()
            && !locked.load(Ordering::SeqCst)
            && let (Some(s), Some(filter)) = (caps.caps().structure(0), weak_filter.upgrade())
        {
            let par = s.get::<gst::Fraction>("pixel-aspect-ratio").map_or((1, 1), |f| (f.numer(), f.denom()));
            let (w, h) = fit(s.get::<i32>("width").unwrap_or(2), s.get::<i32>("height").unwrap_or(2), par);
            filter.set_property(
                "caps",
                gst::Caps::builder("video/x-raw")
                    .field("format", "I420")
                    .field("width", w as i32)
                    .field("height", h as i32)
                    .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
                    .build(),
            );
        }
        gst::PadProbeReturn::Ok
    });

    let (out, dims) = (shared.out.clone(), shared.dims.clone());
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let Some((w, h)) = *dims.lock().unwrap_or_else(|e| e.into_inner()) else { return Ok(gst::FlowSuccess::Ok) };
                let size = sample.caps().and_then(|c| c.structure(0)).map(|s| (s.get::<i32>("width"), s.get::<i32>("height")));
                let (Some(buffer), Some((Ok(cw), Ok(ch)))) = (sample.buffer(), size) else { return Ok(gst::FlowSuccess::Ok) };
                if (cw as u32, ch as u32) != (w, h) {
                    return Ok(gst::FlowSuccess::Ok);
                }
                let Some(pts) = buffer.pts().and_then(|pts| stream_time(&sample, pts)) else { return Ok(gst::FlowSuccess::Ok) };
                let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                if let Some(frame) = tight_i420(map.as_slice(), w as usize, h as usize) {
                    out.emit(&Record::Video { pts_ns: pts, frame });
                    out.decoded_up_to(pts / 1_000_000);
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    let _ = shared.video_sink.set(sink.clone());
    chain.extend([convert, flip, scale, filter, sink.upcast()]);
    Ok(chain)
}

fn audio_branch(shared: &Arc<Shared>, structure: &gst::StructureRef) -> Result<Vec<gst::Element>, i32> {
    let mut chain = vec![queue()?];
    chain.extend(audio_decoder(structure)?);
    let convert = make("audioconvert")?;
    let resample = make("audioresample")?;
    let filter = make("capsfilter")?;
    filter.set_property("caps", audio_caps());
    let sink = make("appsink")?.downcast::<gst_app::AppSink>().map_err(|_| FAILED)?;
    sink.set_caps(Some(&audio_caps()));
    sink.set_property("sync", false);
    sink.set_property("enable-last-sample", false);
    sink.set_max_buffers(8);
    let out = shared.out.clone();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let Some(buffer) = sample.buffer() else { return Ok(gst::FlowSuccess::Ok) };
                let Some(pts) = buffer.pts().and_then(|pts| stream_time(&sample, pts)) else { return Ok(gst::FlowSuccess::Ok) };
                let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                let whole = map.len() / 4 * 4;
                for (index, chunk) in map[..whole].chunks(MAX_CHUNK).enumerate() {
                    let frames = (index * MAX_CHUNK / 4) as u64;
                    out.emit(&Record::Audio { pts_ns: pts + frames * 1_000_000_000 / RATE as u64, pcm: chunk.to_vec() });
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    chain.extend([convert, resample, filter, sink.upcast()]);
    Ok(chain)
}

fn on_pad(pipeline: &gst::Pipeline, shared: &Arc<Shared>, pad: &gst::Pad) {
    let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
    let Some(structure) = caps.structure(0) else { return };
    let name = structure.name().as_str();
    // Only the first video track and the first audio track; subtitles and data are ignored.
    let built = if name.starts_with("video/") && !shared.video.swap(true, Ordering::SeqCst) {
        video_branch(shared, structure)
    } else if name.starts_with("audio/") && !shared.audio.swap(true, Ordering::SeqCst) {
        let chain = audio_branch(shared, structure);
        if chain.is_ok() {
            shared.has_audio.store(true, Ordering::SeqCst);
        }
        chain
    } else {
        return;
    };
    let flags = &shared.flags;
    match built {
        Ok(chain) => {
            if link_chain(pipeline, pad, &chain).is_none() {
                flags.rejected.store(true, Ordering::SeqCst);
            }
        }
        Err(LIMIT) => flags.too_large.store(true, Ordering::SeqCst),
        Err(MISSING) => flags.missing.store(true, Ordering::SeqCst),
        Err(_) => flags.rejected.store(true, Ordering::SeqCst),
    }
}

/// Wait until the pipeline has prerolled, or fail with the reason.
fn wait_async(pipeline: &gst::Pipeline, flags: &Flags) -> Result<(), i32> {
    let bus = pipeline.bus().ok_or(FAILED)?;
    loop {
        if let Some(code) = flags.code() {
            return Err(code);
        }
        let message = bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(100),
            &[gst::MessageType::AsyncDone, gst::MessageType::Error, gst::MessageType::Eos],
        );
        match message.as_ref().map(|m| m.view()) {
            Some(gst::MessageView::AsyncDone(_)) => return Ok(()),
            Some(_) => return Err(flags.code().unwrap_or(FAILED)),
            None => {}
        }
    }
}

fn play(container: Container, start_ms: u64) -> Result<(), i32> {
    let file = Arc::new(File::open(SOURCE).map_err(|_| FAILED)?);
    let activity = Arc::new(Activity::default());
    activity.progress();
    let out = Arc::new(Out { inner: Mutex::new(OutState { header_sent: false, playable_ms: 0 }), activity: activity.clone() });
    let source = Arc::new(Source {
        state: Mutex::new(SourceState::default()),
        changed: Condvar::new(),
        exposed: AtomicBool::new(false),
        container,
    });
    let duration_ms = Arc::new(AtomicU64::new(0));
    {
        let (source, out, duration_ms) = (source.clone(), out.clone(), duration_ms.clone());
        std::thread::spawn(move || control(&source, &out, &duration_ms));
    }
    {
        let activity = activity.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            let idle = now_ms().saturating_sub(activity.last.load(Ordering::SeqCst));
            let blocked = activity.waiting.load(Ordering::SeqCst) || activity.writing.load(Ordering::SeqCst) > 0;
            if !blocked && idle > STALL.as_millis() as u64 {
                exit_now(FAILED);
            }
        });
    }

    let pipeline = gst::Pipeline::new();
    let appsrc = make("appsrc")?.downcast::<gst_app::AppSrc>().map_err(|_| FAILED)?;
    appsrc.set_stream_type(gst_app::AppStreamType::RandomAccess);
    appsrc.set_size(-1);
    {
        let (need, seek) = (source.clone(), source.clone());
        appsrc.set_callbacks(
            gst_app::AppSrcCallbacks::builder()
                .need_data(move |_, length| {
                    let mut state = need.lock();
                    state.next_id += 1;
                    state.request = Some(Request { id: state.next_id, offset: state.offset, len: u64::from(length) });
                    need.changed.notify_all();
                })
                .seek_data(move |_, offset| {
                    let mut state = seek.lock();
                    state.offset = offset;
                    state.request = None;
                    true
                })
                .build(),
        );
    }
    let demux = make(match container {
        Container::Mp4 => "qtdemux",
        Container::Matroska => "matroskademux",
    })?;
    pipeline.add_many([appsrc.upcast_ref::<gst::Element>(), &demux]).map_err(|_| FAILED)?;
    appsrc.link(&demux).map_err(|_| FAILED)?;
    {
        let (source, appsrc, file, out, activity) = (source.clone(), appsrc.clone(), file.clone(), out.clone(), activity.clone());
        std::thread::spawn(move || source.feed(&appsrc, &file, &out, &activity));
    }

    let shared = Arc::new(Shared {
        out: out.clone(),
        flags: Arc::new(Flags::default()),
        dims: Arc::new(Mutex::new(None)),
        locked: Arc::new(AtomicBool::new(false)),
        video: AtomicBool::new(false),
        audio: AtomicBool::new(false),
        video_sink: OnceLock::new(),
        has_audio: AtomicBool::new(false),
    });
    {
        let (weak, on_added) = (pipeline.downgrade(), shared.clone());
        demux.connect_pad_added(move |_, pad| {
            if let Some(pipeline) = weak.upgrade() {
                on_pad(&pipeline, &on_added, pad);
            }
        });
        let (shared, source) = (shared.clone(), source.clone());
        demux.connect_no_more_pads(move |_| {
            source.exposed.store(true, Ordering::SeqCst);
            source.changed.notify_all();
            if !shared.video.load(Ordering::SeqCst) {
                // No video track at all.
                shared.flags.rejected.store(true, Ordering::SeqCst);
            }
        });
    }

    let flags = shared.flags.clone();
    let result = (|| {
        pipeline.set_state(gst::State::Paused).map_err(|_| flags.code().unwrap_or(FAILED))?;
        wait_async(&pipeline, &flags)?;
        if start_ms > 0 {
            pipeline
                .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, gst::ClockTime::from_mseconds(start_ms))
                .map_err(|_| FAILED)?;
            wait_async(&pipeline, &flags)?;
        }
        let sink = shared.video_sink.get().ok_or(UNSUPPORTED)?;
        let caps = sink.static_pad("sink").and_then(|pad| pad.current_caps()).ok_or(FAILED)?;
        let s = caps.structure(0).ok_or(FAILED)?;
        let (w, h) = (s.get::<i32>("width").map_err(|_| FAILED)?, s.get::<i32>("height").map_err(|_| FAILED)?);
        let header = Header {
            width: u32::try_from(w).map_err(|_| FAILED)?,
            height: u32::try_from(h).map_err(|_| FAILED)?,
            has_audio: shared.has_audio.load(Ordering::SeqCst),
            duration_ms: pipeline.query_duration::<gst::ClockTime>().map_or(0, |d| d.mseconds()),
        };
        shared.locked.store(true, Ordering::SeqCst);
        *shared.dims.lock().unwrap_or_else(|e| e.into_inner()) = Some((header.width, header.height));
        duration_ms.store(header.duration_ms, Ordering::SeqCst);
        out.emit(&Record::Header(header));
        if source.lock().done && header.duration_ms > 0 {
            out.emit(&Record::Playable { ms: header.duration_ms });
        }
        pipeline.set_state(gst::State::Playing).map_err(|_| FAILED)?;
        let bus = pipeline.bus().ok_or(FAILED)?;
        loop {
            if let Some(code) = flags.code() {
                return Err(code);
            }
            let message = bus.timed_pop_filtered(gst::ClockTime::from_mseconds(100), &[gst::MessageType::Error, gst::MessageType::Eos]);
            match message.as_ref().map(|m| m.view()) {
                Some(gst::MessageView::Eos(_)) => return Ok(()),
                Some(_) => return Err(flags.code().unwrap_or(FAILED)),
                None => {}
            }
        }
    })();
    // The process exits next; the pipeline is not torn down, since a streaming thread may still be
    // inside a read or a write.
    std::mem::forget(pipeline);
    result
}

fn main() {
    const MIB: libc::rlim_t = 1024 * 1024;
    let mode = std::env::args().nth(1).unwrap_or_default();
    // Which build this is, so the app can tell when it is paired with an out-of-date helper.
    if mode == "build" {
        println!("{}", env!("CARGO_PKG_VERSION").to_owned() + option_env!("MONOGRAM_GIT_COMMIT").unwrap_or("") + option_env!("MONOGRAM_GIT_DIRTY").unwrap_or(""));
        return;
    }
    // Address space for GStreamer, its decoders' threads and a few full-size frames.
    if !helper_hardening::harden(8 * 1024 * MIB, 128, 16 * MIB) {
        std::process::exit(2);
    }
    if !helper_hardening::limit(libc::RLIMIT_CPU, CPU_SECONDS) {
        std::process::exit(2);
    }
    unsafe {
        libc::umask(0o077);
    }
    if mode == "selftest" {
        std::process::exit(helper_hardening::selftest().err().unwrap_or(0));
    }
    started();
    let args: Vec<String> = std::env::args().skip(2).collect();
    let container = match args.first().map(String::as_str) {
        Some("mp4") => Some(Container::Mp4),
        Some("matroska") => Some(Container::Matroska),
        _ => None,
    };
    let result = match (mode.as_str(), container, args.get(1).map(|s| s.parse::<u64>())) {
        ("play", Some(container), Some(Ok(start))) if args.len() == 2 => gst::init().map_err(|_| FAILED).and_then(|()| play(container, start)),
        _ => Err(3),
    };
    exit_now(result.err().unwrap_or(0));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn moov_has_mvex_finds_only_a_direct_child() {
        let mvhd = boxed(b"mvhd", &[0; 100]);
        let trak = boxed(b"trak", &boxed(b"mvex", &[]));
        let plain = boxed(b"moov", &[mvhd.clone(), trak.clone()].concat());
        let fragmented = boxed(b"moov", &[mvhd.clone(), trak, boxed(b"mvex", &boxed(b"trex", &[0; 24]))].concat());
        assert!(!moov_has_mvex(&plain), "an mvex inside a trak is not the moov's");
        assert!(moov_has_mvex(&fragmented));
        // Followed by other boxes in the same read, cut short, or broken.
        assert!(moov_has_mvex(&[fragmented.clone(), boxed(b"moof", &[0; 16])].concat()));
        assert!(!moov_has_mvex(&fragmented[..20]));
        assert!(!moov_has_mvex(&boxed(b"moov", &[0, 0, 0, 1, b'x', b'x', b'x', b'x'])));
        assert!(!moov_has_mvex(&[]));
    }
}
