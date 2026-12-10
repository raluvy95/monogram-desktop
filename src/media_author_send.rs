// SPDX-License-Identifier: GPL-3.0-or-later
//! `send-probe` and `send` for the sandboxed `monogram-media-author` helper: prepare a picture,
//! video or audio file for sending by removing its metadata or compressing it.
//!
//! Included only by the helper binary (`#[path]`), never by the app. The file is identified from
//! its magic bytes (`send_prep::classify`) and every action is re-derived here from the file
//! itself; the request only has to agree with it. Pictures never go through `decodebin3`: byte
//! level stripping loads no plugin, and compression reuses the helper's explicit decode chain.
//!
//! Video and audio are remuxed with an explicit demuxer and parsers (never `decodebin3`), or
//! compressed through `decodebin3`, which may only load the plugins the sandbox mounts. Tag and
//! chapter events never reach a muxer. Compression needs the source duration (exit 4 without).
use crate::{
    media_authoring::{self, Format, Limits},
    send_prep::{self, Action, MediaKind, Probe, Quality, Reply, Request},
    strip_audio, strip_image, OUTPUT_DIR, SOURCE,
};
use gst::prelude::*;
use gstreamer as gst;
use std::{
    io::Read,
    sync::{Arc, Mutex},
};

/// How long the probe pipeline may take to preroll.
const PROBE_SECONDS: u64 = 10;

fn progress(permille: u32) {
    println!("progress {}", permille.min(1000));
}

/// The size-checked source and its first bytes.
fn head() -> Result<Vec<u8>, i32> {
    let file = std::fs::File::open(SOURCE).map_err(|_| 4)?;
    let metadata = file.metadata().map_err(|_| 4)?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > send_prep::MAX_INPUT_BYTES {
        return Err(4);
    }
    let mut head = Vec::new();
    file.take(media_authoring::SNIFF_BYTES as u64).read_to_end(&mut head).map_err(|_| 4)?;
    Ok(head)
}

/// The whole source, at most `MAX_INPUT_BYTES`.
fn whole() -> Result<Vec<u8>, i32> {
    let file = std::fs::File::open(SOURCE).map_err(|_| 4)?;
    let mut bytes = Vec::new();
    file.take(send_prep::MAX_INPUT_BYTES + 1).read_to_end(&mut bytes).map_err(|_| 4)?;
    if bytes.is_empty() || bytes.len() as u64 > send_prep::MAX_INPUT_BYTES {
        return Err(4);
    }
    Ok(bytes)
}

/// What a paused `filesrc ! decodebin3 ! fakesink` pipeline (one sink per stream) finds.
struct Found {
    duration_ms: Option<u64>,
    size: Option<(u32, u32)>,
    audio: bool,
    /// Frames per second of the video, when it has a fixed rate.
    fps: Option<gst::Fraction>,
}

/// Duration, video size and whether there is audio. Only ever built for video and audio
/// containers.
fn av_probe() -> Result<Found, i32> {
    let source = crate::make("filesrc")?;
    source.set_property("location", SOURCE);
    let decode = crate::make("decodebin3")?;
    let pipeline = gst::Pipeline::new();
    pipeline.add_many([&source, &decode]).map_err(|_| 5)?;
    source.link(&decode).map_err(|_| 5)?;
    let sinks: Arc<Mutex<Vec<gst::Element>>> = Arc::default();
    let (weak, found) = (pipeline.downgrade(), sinks.clone());
    decode.connect_pad_added(move |_, pad| {
        let Some(pipeline) = weak.upgrade() else { return };
        let Ok(sink) = gst::ElementFactory::make("fakesink").property("sync", false).build() else { return };
        if pipeline.add(&sink).is_err() {
            return;
        }
        let _ = sink.sync_state_with_parent();
        if let Some(target) = sink.static_pad("sink") {
            let _ = pad.link(&target);
        }
        if let Ok(mut sinks) = found.lock() {
            sinks.push(sink);
        }
    });
    let result = (|| {
        pipeline.set_state(gst::State::Paused).map_err(|_| 5)?;
        let bus = pipeline.bus().ok_or(5)?;
        let message = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(PROBE_SECONDS),
            &[gst::MessageType::AsyncDone, gst::MessageType::Error],
        );
        if !matches!(&message, Some(m) if m.type_() == gst::MessageType::AsyncDone) {
            return Err(5);
        }
        let duration = pipeline.query_duration::<gst::ClockTime>().map(|d| d.mseconds()).filter(|ms| *ms > 0);
        let caps: Vec<gst::Caps> = sinks
            .lock()
            .map(|sinks| sinks.iter().filter_map(|sink| sink.static_pad("sink")?.current_caps()).collect())
            .unwrap_or_default();
        let audio = caps.iter().any(|caps| caps.structure(0).is_some_and(|s| s.name().starts_with("audio/")));
        let size = {
            caps.iter().find_map(|caps| {
                let structure = caps.structure(0)?;
                if !structure.name().starts_with("video/") {
                    return None;
                }
                let width = u32::try_from(structure.get::<i32>("width").ok()?).ok()?;
                let height = u32::try_from(structure.get::<i32>("height").ok()?).ok()?;
                Some((width, height))
            })
        };
        let fps = caps.iter().find_map(|caps| {
            let structure = caps.structure(0)?;
            let rate = structure.get::<gst::Fraction>("framerate").ok()?;
            (structure.name().starts_with("video/") && rate.numer() > 0 && rate.denom() > 0).then_some(rate)
        });
        Ok(Found { duration_ms: duration, size, audio, fps })
    })();
    let _ = pipeline.set_state(gst::State::Null);
    result
}

/// Width and height from a picture header, when the format has one this helper reads.
fn picture_size(head: &[u8]) -> Option<(u32, u32)> {
    media_authoring::sniff_image(head).ok().map(|(_, width, height)| (width, height))
}

/// `send-probe`: one JSON line describing the source.
pub fn probe() -> Result<(), i32> {
    let head = head()?;
    let (kind, container) = send_prep::classify(&head).ok_or(4)?;
    let mut info = Probe {
        kind,
        container,
        alpha: send_prep::has_alpha(&head),
        animated: send_prep::animated(&head),
        duration_ms: None,
        width: None,
        height: None,
    };
    if container.is_image() {
        if let Some((width, height)) = picture_size(&head) {
            (info.width, info.height) = (Some(width), Some(height));
        }
    } else {
        // A stream no decoder here understands still has a container to rewrite, so a failed
        // probe only leaves the duration unknown (and the deadline at its minimum).
        if let Ok(found) = av_probe() {
            info.duration_ms = found.duration_ms;
            if kind == MediaKind::Video {
                if let Some((width, height)) = found.size {
                    (info.width, info.height) = (Some(width), Some(height));
                }
            }
        }
    }
    println!("{}", serde_json::to_string(&info).map_err(|_| 5)?);
    Ok(())
}

/// `send`: read the request, check it against the file, run the action, report.
pub fn send() -> Result<(), i32> {
    let mut json = Vec::new();
    std::io::stdin()
        .lock()
        .take(send_prep::MAX_REQUEST_BYTES as u64 + 1)
        .read_to_end(&mut json)
        .map_err(|_| 3)?;
    if json.len() > send_prep::MAX_REQUEST_BYTES {
        return Err(3);
    }
    let request: Request = serde_json::from_slice(&json).map_err(|_| 3)?;
    if !request.quality.check() {
        return Err(3);
    }
    let alarm = send_prep::deadline(request.duration_ms).as_secs() + 10;
    unsafe { libc::alarm(u32::try_from(alarm).unwrap_or(u32::MAX)) };

    let head = head()?;
    let (kind, container) = send_prep::classify(&head).ok_or(4)?;
    if (kind, container) != (request.kind, request.container) {
        return Err(6);
    }
    let action = send_prep::plan_for(request.mode, kind, container, send_prep::has_alpha(&head), send_prep::animated(&head))
        .ok_or(3)?;
    let (mut name, _, _) = send_prep::output_name(action, kind, container).ok_or(3)?;
    let output = format!("{OUTPUT_DIR}/{name}");
    progress(0);
    let (size, duration_ms) = match action {
        Action::StripImage => {
            let stripped = strip_image::strip(&whole()?).map_err(|error| match error {
                strip_image::Error::Unsupported => 4,
                strip_image::Error::Malformed => 5,
            })?;
            std::fs::write(&output, &stripped).map_err(|_| 7)?;
            (picture_size(&stripped[..stripped.len().min(media_authoring::SNIFF_BYTES)]), None)
        }
        Action::StripAudioBytes => {
            let stripped = strip_audio::strip(&whole()?).map_err(|error| match error {
                strip_audio::Error::Unsupported => 4,
                strip_audio::Error::Malformed => 5,
            })?;
            std::fs::write(&output, &stripped).map_err(|_| 7)?;
            (None, None)
        }
        Action::CompressImage { png } => (Some(compress_image(&head, png, request.quality, &output, &progress)?), None),
        Action::Remux => {
            // A Matroska file whose streams all suit WebM is written as `result.webm`.
            let (written, size) = remux(kind, container, name, request.duration_ms, &progress)?;
            name = written;
            (size, request.duration_ms)
        }
        Action::CompressVideo => compress_video(&output, request.duration_ms, request.quality, &progress)?,
        Action::CompressAudio => compress_audio(&output, request.duration_ms, request.quality, &progress)?,
    };
    let output = format!("{OUTPUT_DIR}/{name}");
    let written = std::fs::symlink_metadata(&output).map_err(|_| 7)?;
    if !written.is_file() || written.len() == 0 || written.len() > send_prep::MAX_OUTPUT_BYTES {
        let _ = std::fs::remove_file(&output);
        return Err(7);
    }
    progress(1000);
    let reply = Reply {
        file: name.to_owned(),
        kind,
        container_out: send_prep::output_container(action, container),
        width: size.map(|(width, _)| width),
        height: size.map(|(_, height)| height),
        duration_ms,
    };
    println!("{}", serde_json::to_string(&reply).map_err(|_| 7)?);
    Ok(())
}

/// Re-encode a still JPEG, PNG or WebP: EXIF orientation applied to the pixels, the long edge at
/// most `quality.picture_max_edge()` (never enlarged), then `jpegenc` or, with transparency, `pngenc`. The
/// encoders write no metadata. Returns the output size.
fn compress_image(head: &[u8], png: bool, quality: Quality, output: &str, progress: &dyn Fn(u32)) -> Result<(u32, u32), i32> {
    let (format, width, height, _) = crate::identify(&Limits::default())?;
    let turned = format == Format::Jpeg && matches!(strip_image::jpeg_orientation(head), 5..=8);
    let (width, height) = if turned { (height, width) } else { (width, height) };
    let (out_width, out_height) = send_prep::fit(width, height, quality.picture_max_edge());
    let mut chain = crate::decode_chain(format)?;
    chain.push(crate::make("videoscale")?);
    let size = crate::make("capsfilter")?;
    size.set_property(
        "caps",
        gst::Caps::builder("video/x-raw")
            .field("width", out_width as i32)
            .field("height", out_height as i32)
            .build(),
    );
    chain.push(size);
    chain.push(crate::make("videoconvert")?);
    let encoder = if png {
        crate::make("pngenc")?
    } else {
        let encoder = crate::make("jpegenc")?;
        encoder.set_property("quality", send_prep::JPEG_QUALITY);
        encoder
    };
    chain.push(encoder);
    let sink = crate::make("filesink")?;
    sink.set_property("location", output);
    chain.push(sink);
    let pipeline = crate::assemble(&chain)?;
    progress(100);
    pipeline.set_state(gst::State::Playing).map_err(|_| 5)?;
    if let Err(code) = crate::finish(&pipeline, gst::MessageType::Eos) {
        let _ = std::fs::remove_file(output);
        return Err(code);
    }
    Ok((out_width, out_height))
}


/// Whether a plugin in the sandbox provides `factory` (optional parsers, encoder fallbacks).
fn exists(factory: &str) -> bool {
    gst::ElementFactory::find(factory).is_some()
}

/// Make the pipeline fail from a streaming-thread callback: `run` sees the error and exits 5.
fn fail(pipeline: &gst::Pipeline, why: &str) {
    let _ = pipeline.post_message(gst::message::Error::builder(gst::CoreError::Negotiation, why).src(pipeline).build());
}

/// A sink for a stream that is not sent (subtitles, timed metadata such as GPS telemetry, extra
/// tracks). It never holds up preroll, so a sparse stream cannot stall the pipeline.
fn discard(pipeline: &gst::Pipeline, pad: &gst::Pad) -> bool {
    let Ok(sink) = gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build() else {
        return false;
    };
    if pipeline.add(&sink).is_err() || sink.sync_state_with_parent().is_err() {
        return false;
    }
    sink.static_pad("sink").is_some_and(|target| pad.link(&target).is_ok())
}

/// Drop every tag and table-of-contents (chapters) event leaving `pad`, so the muxer writes no
/// title, location, date or chapter. With `keep_orientation`, a tag list that carries
/// `image-orientation` is replaced by one carrying only that: rotation is needed to show the
/// video upright (mp4mux writes it into the track matrix).
fn drop_tags(pad: &gst::Pad, keep_orientation: bool) {
    pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        let orientation = match &info.data {
            Some(gst::PadProbeData::Event(event)) => match event.view() {
                gst::EventView::Tag(tag) => keep_orientation
                    .then(|| tag.tag().get::<gst::tags::ImageOrientation>().map(|value| value.get().to_owned()))
                    .flatten(),
                gst::EventView::Toc(_) => return gst::PadProbeReturn::Drop,
                _ => return gst::PadProbeReturn::Ok,
            },
            _ => return gst::PadProbeReturn::Ok,
        };
        let Some(orientation) = orientation else { return gst::PadProbeReturn::Drop };
        let mut tags = gst::TagList::new();
        {
            let tags = tags.get_mut().expect("new tag list");
            tags.add::<gst::tags::ImageOrientation>(&orientation.as_str(), gst::TagMergeMode::Replace);
            tags.set_scope(gst::TagScope::Stream);
        }
        info.data = Some(gst::PadProbeData::Event(gst::event::Tag::new(tags)));
        gst::PadProbeReturn::Ok
    });
}

/// Play `pipeline` to the end, reporting progress every 500 ms from its position. Any error
/// (including one posted by a callback) removes the partial output and exits 5.
fn run(pipeline: &gst::Pipeline, output: &str, duration_ms: Option<u64>, progress: &dyn Fn(u32)) -> Result<(), i32> {
    let result = (|| {
        pipeline.set_state(gst::State::Playing).map_err(|_| 5)?;
        let bus = pipeline.bus().ok_or(5)?;
        loop {
            match bus.timed_pop_filtered(
                gst::ClockTime::from_mseconds(500),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            ) {
                Some(message) if message.type_() == gst::MessageType::Eos => return Ok(()),
                Some(_) => return Err(5),
                None => {}
            }
            let total = duration_ms
                .or_else(|| pipeline.query_duration::<gst::ClockTime>().map(|d| d.mseconds()))
                .filter(|ms| *ms > 0);
            if let (Some(total), Some(at)) = (total, pipeline.query_position::<gst::ClockTime>()) {
                progress((at.mseconds().saturating_mul(1000) / total).min(999) as u32);
            }
        }
    })();
    let _ = pipeline.set_state(gst::State::Null);
    if result.is_err() {
        let _ = std::fs::remove_file(output);
    }
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Codec {
    H264,
    H265,
    Av1,
    Vp8,
    Vp9,
    Aac,
    Opus,
    Mp3,
    Ac3,
    Vorbis,
    Flac,
}

impl Codec {
    /// The codec of a demuxed stream; `None` for one this remux cannot carry.
    fn of(caps: &gst::CapsRef) -> Option<Self> {
        let structure = caps.structure(0)?;
        Some(match structure.name().as_str() {
            "video/x-h264" => Self::H264,
            "video/x-h265" => Self::H265,
            "video/x-av1" => Self::Av1,
            "video/x-vp8" => Self::Vp8,
            "video/x-vp9" => Self::Vp9,
            "audio/mpeg" => match structure.get::<i32>("mpegversion").ok()? {
                1 => Self::Mp3,
                2 | 4 => Self::Aac,
                _ => return None,
            },
            "audio/x-opus" => Self::Opus,
            "audio/x-ac3" | "audio/ac3" => Self::Ac3,
            "audio/x-vorbis" => Self::Vorbis,
            "audio/x-flac" => Self::Flac,
            _ => return None,
        })
    }
    /// The parser in front of the muxer. `Ok(None)` passes the stream as demuxed.
    fn parser(self) -> Result<Option<&'static str>, i32> {
        let optional = |factory: &'static str| Ok(exists(factory).then_some(factory));
        match self {
            Self::H264 => Ok(Some("h264parse")),
            Self::H265 => Ok(Some("h265parse")),
            Self::Av1 => Ok(Some("av1parse")),
            Self::Vp8 => optional("vp8parse"),
            Self::Vp9 => optional("vp9parse"),
            Self::Aac => Ok(Some("aacparse")),
            Self::Opus => optional("opusparse"),
            Self::Mp3 => Ok(Some("mpegaudioparse")),
            Self::Ac3 => Ok(Some("ac3parse")),
            Self::Vorbis | Self::Flac => Ok(None),
        }
    }
    fn webm(self) -> bool {
        matches!(self, Self::Vp8 | Self::Vp9 | Self::Av1 | Self::Opus | Self::Vorbis)
    }
}

/// A queue in front of a muxer pad, bounded by bytes only. The muxer blocks a stream until the
/// others catch up; the queue keeps that from stalling the one thread that reads the source
/// while an encoder is still filling its look-ahead.
fn mux_queue() -> Result<gst::Element, i32> {
    gst::ElementFactory::make("queue")
        .property("max-size-buffers", 0u32)
        .property("max-size-time", 0u64)
        .property("max-size-bytes", 64u32 * 1024 * 1024)
        .build()
        .map_err(|_| 5)
}

/// queue ! [parser] ! muxer, tags dropped before the muxer. Returns the queue (branch head).
fn copy_branch(
    pipeline: &gst::Pipeline,
    codec: Codec,
    mux: &gst::Element,
    template: &str,
    video: bool,
) -> Result<gst::Element, i32> {
    // The demuxer feeds every stream from one thread, so each branch gets its own queue.
    let queue = mux_queue()?;
    let mut chain = vec![queue.clone()];
    if let Some(parser) = codec.parser()? {
        chain.push(crate::make(parser)?);
    }
    pipeline.add_many(&chain).map_err(|_| 5)?;
    gst::Element::link_many(&chain).map_err(|_| 5)?;
    let last = chain.last().ok_or(5)?.static_pad("src").ok_or(5)?;
    drop_tags(&last, video);
    let target = mux.request_pad_simple(template).ok_or(5)?;
    last.link(&target).map_err(|_| 5)?;
    for element in chain.iter().rev() {
        element.sync_state_with_parent().map_err(|_| 5)?;
    }
    Ok(queue)
}

/// The demuxed pads once the demuxer has exposed them all: the first video and the first audio
/// stream are copied, everything else is discarded. Picks the muxer (WebM when every kept codec
/// allows it) and returns the output name.
fn link_copies(
    pipeline: &gst::Pipeline,
    pads: &[gst::Pad],
    kind: MediaKind,
    container: send_prep::Container,
    default_name: &'static str,
) -> Result<(&'static str, Option<(u32, u32)>), i32> {
    let kind_of = |pad: &gst::Pad| {
        let caps = pad.current_caps()?;
        let name = caps.structure(0)?.name().to_string();
        Some((name, caps))
    };
    let (mut video, mut audio, mut rest) = (None, None, Vec::new());
    for pad in pads {
        match kind_of(pad) {
            Some((name, caps)) if name.starts_with("video/") && video.is_none() && kind == MediaKind::Video => {
                video = Some((pad, Codec::of(&caps).ok_or(5)?, caps));
            }
            Some((name, caps)) if name.starts_with("audio/") && audio.is_none() => {
                audio = Some((pad, Codec::of(&caps).ok_or(5)?));
            }
            _ => rest.push(pad),
        }
    }
    if video.is_none() && audio.is_none() {
        return Err(5);
    }
    let webm = container == send_prep::Container::Matroska
        && video.as_ref().is_none_or(|(_, codec, _)| codec.webm())
        && audio.as_ref().is_none_or(|(_, codec)| codec.webm());
    let (mux, name) = match container {
        send_prep::Container::Mp4 => {
            let mux = crate::make("mp4mux")?;
            mux.set_property("faststart", true);
            (mux, default_name)
        }
        _ if webm => (crate::make("webmmux")?, send_prep::WEBM_FILE),
        // matroskamux keeps its own writing-app string; it never copies one from the source.
        _ => (crate::make("matroskamux")?, default_name),
    };
    let sink = crate::make("filesink")?;
    sink.set_property("location", format!("{}/{name}", crate::OUTPUT_DIR));
    pipeline.add_many([&mux, &sink]).map_err(|_| 5)?;
    mux.link(&sink).map_err(|_| 5)?;
    sink.sync_state_with_parent().map_err(|_| 5)?;
    mux.sync_state_with_parent().map_err(|_| 5)?;
    let mut size = None;
    if let Some((pad, codec, caps)) = video {
        let head = copy_branch(pipeline, codec, &mux, "video_%u", true)?;
        pad.link(&head.static_pad("sink").ok_or(5)?).map_err(|_| 5)?;
        let structure = caps.structure(0).ok_or(5)?;
        size = structure
            .get::<i32>("width")
            .ok()
            .zip(structure.get::<i32>("height").ok())
            .and_then(|(w, h)| Some((u32::try_from(w).ok()?, u32::try_from(h).ok()?)));
    }
    if let Some((pad, codec)) = audio {
        let head = copy_branch(pipeline, codec, &mux, "audio_%u", false)?;
        pad.link(&head.static_pad("sink").ok_or(5)?).map_err(|_| 5)?;
    }
    for pad in rest {
        if !discard(pipeline, pad) {
            return Err(5);
        }
    }
    Ok((name, size))
}

/// The written output of a remux: file name, video size.
type Remuxed = (&'static str, Option<(u32, u32)>);

/// Copy MP4/MOV/M4A or Matroska/WebM into the same container family without re-encoding: only
/// the first video and first audio stream, no tags, chapters or other tracks (subtitles, GPS
/// telemetry). Rotation is kept. Returns the file name written and the video size.
fn remux(
    kind: MediaKind,
    container: send_prep::Container,
    default_name: &'static str,
    duration_ms: Option<u64>,
    progress: &dyn Fn(u32),
) -> Result<Remuxed, i32> {
    let source = crate::make("filesrc")?;
    source.set_property("location", SOURCE);
    let demux = crate::make(match container {
        send_prep::Container::Mp4 => "qtdemux",
        send_prep::Container::Matroska => "matroskademux",
        _ => return Err(3),
    })?;
    let pipeline = gst::Pipeline::new();
    pipeline.add_many([&source, &demux]).map_err(|_| 5)?;
    source.link(&demux).map_err(|_| 5)?;
    let pads: Arc<Mutex<Vec<gst::Pad>>> = Arc::default();
    let done: Arc<Mutex<Option<Result<Remuxed, i32>>>> = Arc::default();
    let found = pads.clone();
    demux.connect_pad_added(move |_, pad| {
        if let Ok(mut pads) = found.lock() {
            pads.push(pad.clone());
        }
    });
    // Both demuxers expose every pad, then signal no-more-pads, before pushing any data, so the
    // muxer can be chosen from all the streams at once.
    let (weak, found, result) = (pipeline.downgrade(), pads.clone(), done.clone());
    demux.connect_no_more_pads(move |_| {
        let Some(pipeline) = weak.upgrade() else { return };
        let pads = found.lock().map(|pads| pads.clone()).unwrap_or_default();
        let linked = link_copies(&pipeline, &pads, kind, container, default_name);
        if linked.is_err() {
            fail(&pipeline, "a stream cannot be copied");
        }
        if let Ok(mut done) = result.lock() {
            *done = Some(linked);
        }
    });
    let wrote = run(&pipeline, &format!("{OUTPUT_DIR}/{default_name}"), duration_ms, progress);
    let linked = done.lock().ok().and_then(|mut done| done.take());
    match (wrote, linked) {
        (Ok(()), Some(Ok(remuxed))) => Ok(remuxed),
        (_, Some(Ok((name, _)))) => {
            let _ = std::fs::remove_file(format!("{OUTPUT_DIR}/{name}"));
            Err(5)
        }
        _ => Err(5),
    }
}

/// audioconvert ! audioresample ! stereo or mono at 48 or 44.1 kHz ! AAC at `quality.audio_kbps()` !
/// aacparse, tags dropped.
/// Returns the head and the tail of the chain, already added to `pipeline`.
fn aac_branch(pipeline: &gst::Pipeline, quality: Quality) -> Result<(gst::Element, gst::Element), i32> {
    let format = crate::make("capsfilter")?;
    format.set_property(
        "caps",
        gst::Caps::builder("audio/x-raw")
            .field("channels", gst::IntRange::new(1, 2))
            .field("rate", gst::List::new([48000i32, 44100]))
            .build(),
    );
    let encoder = if exists("fdkaacenc") { crate::make("fdkaacenc")? } else { crate::make("avenc_aac")? };
    encoder.set_property("bitrate", (quality.audio_kbps() * 1000) as i32);
    let chain = [
        crate::make("audioconvert")?,
        crate::make("audioresample")?,
        format,
        crate::make("audioconvert")?,
        encoder,
        crate::make("aacparse")?,
        mux_queue()?,
    ];
    pipeline.add_many(&chain).map_err(|_| 5)?;
    gst::Element::link_many(&chain).map_err(|_| 5)?;
    drop_tags(&chain[6].static_pad("src").ok_or(5)?, false);
    Ok((chain[0].clone(), chain[6].clone()))
}

/// videoflip (applies the orientation tag) ! videoconvert ! videoscale ! fitted I420 ! H.264 !
/// h264parse, tags dropped. The size is computed from the caps that reach videoscale, so the
/// result keeps the displayed aspect ratio, has even sides and fits `quality.video_max_edge()` without
/// ever being enlarged. Returns the head, the tail and the output size once known.
fn h264_branch(pipeline: &gst::Pipeline, fps: Option<gst::Fraction>, quality: Quality, kbps: u32) -> Result<(gst::Element, gst::Element, Arc<Mutex<Option<(u32, u32)>>>), i32> {
    let flip = crate::make("videoflip")?;
    flip.set_property_from_str("method", "automatic");
    let scale = crate::make("videoscale")?;
    let fitted = crate::make("capsfilter")?;
    fitted.set_property("caps", gst::Caps::builder("video/x-raw").field("format", "I420").build());
    // A key frame every two seconds (the encoders take this only before they start).
    let key_frames = fps.map_or(60, |rate| (2 * rate.numer() as u64 / rate.denom() as u64).clamp(1, 600) as u32);
    let encoder = if exists("x264enc") {
        let encoder = crate::make("x264enc")?;
        encoder.set_property("bitrate", kbps);
        encoder.set_property_from_str("speed-preset", "veryfast");
        encoder.set_property("key-int-max", key_frames);
        encoder.set_property("threads", 2u32);
        encoder
    } else {
        let encoder = crate::make("openh264enc")?;
        encoder.set_property_from_str("rate-control", "bitrate");
        encoder.set_property("bitrate", kbps * 1000);
        encoder.set_property("gop-size", key_frames);
        encoder
    };
    let size: Arc<Mutex<Option<(u32, u32)>>> = Arc::default();
    let max_edge = quality.video_max_edge();
    let (filter, out) = (fitted.clone(), size.clone());
    scale.static_pad("sink").ok_or(5)?.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        let Some(gst::PadProbeData::Event(event)) = &info.data else { return gst::PadProbeReturn::Ok };
        let gst::EventView::Caps(caps) = event.view() else { return gst::PadProbeReturn::Ok };
        let Some(structure) = caps.caps().structure(0) else { return gst::PadProbeReturn::Ok };
        let (Ok(width), Ok(height)) = (structure.get::<i32>("width"), structure.get::<i32>("height")) else {
            return gst::PadProbeReturn::Ok;
        };
        let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
            return gst::PadProbeReturn::Ok;
        };
        // Square pixels out: a source with non-square pixels is scaled to its displayed width.
        let par = structure.get::<gst::Fraction>("pixel-aspect-ratio").ok();
        let shown = match par {
            Some(par) if par.numer() > 0 && par.denom() > 0 => {
                (u64::from(width) * par.numer() as u64 / par.denom() as u64).clamp(1, u64::from(u32::MAX)) as u32
            }
            _ => width,
        };
        let (fit_width, fit_height) = send_prep::fit(shown, height, max_edge);
        let even = |side: u32| (side & !1).max(2);
        let (fit_width, fit_height) = (even(fit_width), even(fit_height));
        filter.set_property(
            "caps",
            gst::Caps::builder("video/x-raw")
                .field("format", "I420")
                .field("width", fit_width as i32)
                .field("height", fit_height as i32)
                .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
                .build(),
        );
        if let Ok(mut size) = out.lock() {
            *size = Some((fit_width, fit_height));
        }
        gst::PadProbeReturn::Ok
    });
    let chain = [flip, crate::make("videoconvert")?, scale, fitted, encoder, crate::make("h264parse")?, mux_queue()?];
    pipeline.add_many(&chain).map_err(|_| 5)?;
    gst::Element::link_many(&chain).map_err(|_| 5)?;
    drop_tags(&chain[6].static_pad("src").ok_or(5)?, false);
    Ok((chain[0].clone(), chain[6].clone(), size))
}

/// filesrc ! decodebin3 into the given branches: the first video pad to `video`, the first audio
/// pad to `audio`, every other pad to a discarding sink. decodebin3 may be used here: the sandbox
/// only mounts the `SEND_AV_PLUGINS`.
fn decode_into(pipeline: &gst::Pipeline, video: Option<gst::Element>, audio: Option<gst::Element>) -> Result<(), i32> {
    let source = crate::make("filesrc")?;
    source.set_property("location", SOURCE);
    let decode = crate::make("decodebin3")?;
    pipeline.add_many([&source, &decode]).map_err(|_| 5)?;
    source.link(&decode).map_err(|_| 5)?;
    let weak = pipeline.downgrade();
    let heads = Mutex::new((video, audio));
    decode.connect_pad_added(move |_, pad| {
        let Some(pipeline) = weak.upgrade() else { return };
        let stream_type = pad.stream().map(|stream| stream.stream_type());
        let name = pad.name();
        let is = |kind: gst::StreamType, prefix: &str| match stream_type {
            Some(found) if !found.is_empty() => found.contains(kind),
            _ => name.starts_with(prefix),
        };
        let head = heads.lock().ok().and_then(|mut heads| {
            if is(gst::StreamType::VIDEO, "video") {
                heads.0.take()
            } else if is(gst::StreamType::AUDIO, "audio") {
                heads.1.take()
            } else {
                None
            }
        });
        let linked = match head {
            Some(head) => head.static_pad("sink").is_some_and(|target| pad.link(&target).is_ok()),
            None => discard(&pipeline, pad),
        };
        if !linked {
            fail(&pipeline, "a decoded stream cannot be linked");
        }
    });
    Ok(())
}

/// The streams a probe finds: whether there is audio, the video size and frame rate.
fn streams() -> Result<(bool, Option<(u32, u32)>, Option<gst::Fraction>), i32> {
    let found = av_probe()?;
    Ok((found.audio, found.size, found.fps))
}

/// H.264 + AAC in MP4 (`moov` first), long edge at most `quality.video_max_edge()`, rotation applied to
/// the pixels, no tags. A source without audio gives a video-only MP4. The video bitrate is the
/// source's average less the requested reduction (`Quality::target_video_kbps`).
fn compress_video(output: &str, duration_ms: Option<u64>, quality: Quality, progress: &dyn Fn(u32)) -> Result<(Option<(u32, u32)>, Option<u64>), i32> {
    let duration_ms = duration_ms.ok_or(4)?;
    let source_bytes = std::fs::metadata(SOURCE).map_err(|_| 4)?.len();
    let kbps = quality.target_video_kbps(source_bytes, duration_ms);
    let (has_audio, video, fps) = streams()?;
    let pipeline = gst::Pipeline::new();
    let mux = crate::make("mp4mux")?;
    mux.set_property("faststart", true);
    let sink = crate::make("filesink")?;
    sink.set_property("location", output);
    pipeline.add_many([&mux, &sink]).map_err(|_| 5)?;
    mux.link(&sink).map_err(|_| 5)?;
    let mut size = None;
    let video_head = if video.is_some() {
        let (head, tail, fitted) = h264_branch(&pipeline, fps, quality, kbps)?;
        tail.link_pads(Some("src"), &mux, Some("video_%u")).map_err(|_| 5)?;
        size = Some(fitted);
        Some(head)
    } else {
        None
    };
    let audio_head = if has_audio {
        let (head, tail) = aac_branch(&pipeline, quality)?;
        tail.link_pads(Some("src"), &mux, Some("audio_%u")).map_err(|_| 5)?;
        Some(head)
    } else {
        None
    };
    if video_head.is_none() && audio_head.is_none() {
        return Err(5);
    }
    progress(10);
    decode_into(&pipeline, video_head, audio_head)?;
    run(&pipeline, output, Some(duration_ms), progress)?;
    let size = size.and_then(|size| size.lock().ok().and_then(|size| *size));
    Ok((size, Some(duration_ms)))
}

/// AAC at `quality.audio_kbps()` in M4A (`moov` first), the first audio stream only (cover art and other
/// streams are discarded), no tags.
fn compress_audio(output: &str, duration_ms: Option<u64>, quality: Quality, progress: &dyn Fn(u32)) -> Result<(Option<(u32, u32)>, Option<u64>), i32> {
    let duration_ms = duration_ms.ok_or(4)?;
    let (has_audio, _, _) = streams()?;
    if !has_audio {
        return Err(5);
    }
    let pipeline = gst::Pipeline::new();
    let mux = crate::make("mp4mux")?;
    mux.set_property("faststart", true);
    let sink = crate::make("filesink")?;
    sink.set_property("location", output);
    pipeline.add_many([&mux, &sink]).map_err(|_| 5)?;
    mux.link(&sink).map_err(|_| 5)?;
    let (head, tail) = aac_branch(&pipeline, quality)?;
    tail.link_pads(Some("src"), &mux, Some("audio_%u")).map_err(|_| 5)?;
    progress(10);
    decode_into(&pipeline, None, Some(head))?;
    run(&pipeline, output, Some(duration_ms), progress)?;
    Ok((None, Some(duration_ms)))
}
