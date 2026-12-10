//! Runs picture authoring in the confined `monogram-media-author` helper.
//!
//! The helper never runs in this process. It is started inside bubblewrap with no network, the
//! source mounted read-only, one fresh private output directory and only the few GStreamer
//! plugin files the picture chain needs, so no other plugin or codec can be loaded. Everything the
//! helper reports is re-validated here, and the produced file is checked again from its own
//! header. Callers must run this on a worker thread: it blocks until the helper exits.
use crate::media_authoring::{self, Format, Job, Kind, Limits, Plan, SourceInfo};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command},
    time::{Duration, Instant},
};

const HELPER: &str = "monogram-media-author";
/// Slightly above the helper's own alarm, so a hung helper is killed from outside too.
const DEADLINE: Duration = Duration::from_secs(40);

/// Plugin files the picture chain needs, by the names used across distributions. Missing ones are
/// skipped: the helper then fails to build its chain and editing is reported unavailable.
const PLUGINS: &[&str] = &[
    "libgstcoreelements.so",
    "libgstpng.so",
    "libgstjpeg.so",
    "libgstjpegformat.so",
    "libgstwebp.so",
    "libgstvideoconvertscale.so",
    "libgstvideoconvert.so",
    "libgstvideoscale.so",
    "libgstvideocrop.so",
    "libgstvideofilter.so",
];

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// The helper or bubblewrap is not installed, or the source cannot be used.
    Unavailable,
    /// The request or the file was refused by the limits.
    Refused(media_authoring::Error),
    /// The helper rejected or could not process the file.
    Failed,
    /// The helper refused a request this build wrote: it is an older build that does not know a
    /// field. `cargo run` rebuilds only the app, so the helper next to it can lag behind.
    OutOfDate,
    TimedOut,
    Cancelled,
    /// The helper claimed success but its output did not match the plan.
    BadOutput,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => f.write_str("Picture editing is unavailable"),
            Self::Refused(error) => error.fmt(f),
            Self::Failed => f.write_str("This picture could not be edited"),
            Self::OutOfDate => f.write_str("The picture editing helper is out of date. Rebuild with cargo build, then restart"),
            Self::TimedOut => f.write_str("Editing this picture took too long"),
            Self::Cancelled => f.write_str("Editing was cancelled"),
            Self::BadOutput => f.write_str("The edited picture could not be verified"),
        }
    }
}
impl std::error::Error for Error {}

#[derive(Debug)]
pub struct Authored {
    pub path: PathBuf,
    pub format: Format,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
}

fn helper() -> Option<PathBuf> {
    crate::confined::helper(HELPER, "MONOGRAM_MEDIA_AUTHOR_HELPER")
}
fn bwrap() -> Option<PathBuf> {
    crate::confined::bwrap()
}
fn plugin_dirs() -> Vec<PathBuf> {
    crate::confined::plugin_dirs()
}
fn plugin_files(dirs: &[PathBuf]) -> Vec<PathBuf> {
    crate::confined::plugin_files(PLUGINS, dirs)
}
/// The bubblewrap command line (see `confined`); separate from spawning so tests can inspect it.
fn sandbox_command(
    bwrap: &Path,
    helper: &Path,
    source: &Path,
    out_dir: &Path,
    plugins: &[PathBuf],
    mode: &str,
) -> Command {
    crate::confined::sandbox_command(bwrap, helper, crate::confined::Input::Path(source), Some(out_dir), plugins, &[mode])
}

/// The JSON the helper reads on stdin. It refuses more than `max_job_json` bytes, so a request that
/// is bigger (marks with large text bitmaps that do not pack) is refused here, with the real reason,
/// rather than sent to be cut off and reported as a broken helper.
fn build_request(plan: &Plan, info: &SourceInfo, limits: &Limits) -> Result<Vec<u8>, Error> {
    let request = serde_json::to_vec(&serde_json::json!({ "plan": plan, "source": info })).map_err(|_| Error::Failed)?;
    if request.len() > limits.max_job_json {
        return Err(Error::Refused(media_authoring::Error::JobTooLarge));
    }
    Ok(request)
}

/// Wait for the helper, killing it on cancellation or after `deadline`.
fn wait(child: &mut Child, cancel: &dyn Fn() -> bool, deadline: Duration) -> Result<Option<i32>, Error> {
    wait_polling(child, cancel, deadline, &|| {})
}

/// `wait`, calling `poll` on this thread between checks (used to forward progress).
fn wait_polling(
    child: &mut Child,
    cancel: &dyn Fn() -> bool,
    deadline: Duration,
    poll: &dyn Fn(),
) -> Result<Option<i32>, Error> {
    let started = Instant::now();
    loop {
        poll();
        if let Some(status) = child.try_wait().map_err(|_| Error::Failed)? {
            return Ok(status.code());
        }
        let stop = if cancel() {
            Some(Error::Cancelled)
        } else if started.elapsed() > deadline {
            Some(Error::TimedOut)
        } else {
            None
        };
        if let Some(error) = stop {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn execute(
    source: &Path,
    out_dir: &Path,
    mode: &str,
    input: &[u8],
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<u8>, Error> {
    let source = source.canonicalize().map_err(|_| Error::Unavailable)?;
    if !source.is_file() {
        return Err(Error::Unavailable);
    }
    execute_input(crate::confined::Input::Path(&source),out_dir,mode,input,cancel)
}

fn execute_input(source:crate::confined::Input<'_>,out_dir:&Path,mode:&str,input:&[u8],cancel:&dyn Fn()->bool)->Result<Vec<u8>,Error> {
    let (Some(helper),Some(bwrap))=(helper(),bwrap()) else{return Err(Error::Unavailable)};
    let plugins = if mode=="hdr" {vec![]} else {plugin_files(&plugin_dirs())};
    let mut child = crate::confined::sandbox_command(&bwrap,&helper,source,Some(out_dir),&plugins,&[mode])
        .spawn()
        .map_err(|_| Error::Unavailable)?;
    // A request with text bitmaps can be larger than the pipe buffer, so it is written from its own
    // thread; the helper reads it all before it starts, and closing the pipe ends it.
    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let mut stdout = child.stdout.take().ok_or(Error::Failed)?;
    let reader = std::thread::spawn(move || {
        let mut reply = Vec::new();
        // The helper prints one short JSON line; anything beyond this is ignored.
        let _ = (&mut stdout).take(4096).read_to_end(&mut reply);
        reply
    });
    match wait(&mut child, cancel, DEADLINE)? {
        Some(0) => {}
        code => {
            let _ = reader.join();
            // Exit code 3 is "bad request": this build checked the plan itself, so the helper
            // must be older than the app.
            return Err(if code == Some(3) { Error::OutOfDate } else { Error::Failed });
        }
    }
    reader.join().map_err(|_| Error::Failed)
}

/// Reconstruct a JPEG gain map only inside the existing hardened helper.
pub(crate) fn hdr_image(input:&crate::downloads::VerifiedFile,cancel:&gtk::gio::Cancellable)->Result<Option<(Vec<u8>,u32,u32)>,Error> {
    use std::os::fd::AsRawFd;
    use gtk::prelude::CancellableExt;
    let scratch=tempdir()?;let input=input.reopen().map_err(|_|Error::Unavailable)?;
    let reply=execute_input(crate::confined::Input::Fd(input.0.as_raw_fd()),&scratch.0,"hdr",b"",&||cancel.is_cancelled())?;
    let reply:serde_json::Value=serde_json::from_slice(&reply).map_err(|_|Error::BadOutput)?;
    if reply["hdr"].as_bool()==Some(false){return Ok(None);}
    let (w,h)=(reply["width"].as_u64().ok_or(Error::BadOutput)?,reply["height"].as_u64().ok_or(Error::BadOutput)?);
    if w==0 || h==0 || w>65535 || h>65535 || w*h>64000000 {return Err(Error::BadOutput);}
    let path=scratch.0.join("result.png");let metadata=std::fs::symlink_metadata(&path).map_err(|_|Error::BadOutput)?;
    if !metadata.is_file() || metadata.len()==0 || metadata.len()>128*1024*1024 {return Err(Error::BadOutput);}
    let bytes=std::fs::read(path).map_err(|_|Error::BadOutput)?;
    let (format,pw,ph)=media_authoring::sniff_image(&bytes[..bytes.len().min(media_authoring::SNIFF_BYTES)]).map_err(|_|Error::BadOutput)?;
    if format!=Format::Png || pw>4096 || ph>4096 || pw==0 || ph==0 {return Err(Error::BadOutput);}
    Ok(Some((bytes,w as u32,h as u32)))
}

/// Describe a picture without decoding it outside the sandbox.
pub fn probe(source: &Path, cancel: &dyn Fn() -> bool) -> Result<SourceInfo, Error> {
    let scratch = tempdir()?;
    let reply = execute(source, &scratch.0, "probe", b"", cancel)?;
    let info: SourceInfo = serde_json::from_slice(&reply).map_err(|_| Error::Failed)?;
    if info.kind != Kind::Image {
        return Err(Error::Failed);
    }
    Ok(info)
}

/// Apply `job` to the picture at `source`, writing the result inside `work_dir`. The caller owns
/// the returned file and should delete it when finished.
pub fn author(
    source: &Path,
    job: &Job,
    work_dir: &Path,
    cancel: &dyn Fn() -> bool,
) -> Result<Authored, Error> {
    let limits = Limits::default();
    let info = probe(source, cancel)?;
    let plan = media_authoring::plan(job, &info, &limits).map_err(Error::Refused)?;
    let scratch = tempdir_in(work_dir)?;
    let request = build_request(&plan, &info, &limits)?;
    let reply = execute(source, &scratch.0, "run", &request, cancel)?;
    let name = serde_json::from_slice::<serde_json::Value>(&reply)
        .ok()
        .and_then(|value| value["file"].as_str().map(str::to_owned))
        .ok_or(Error::Failed)?;
    if !matches!(name.as_str(), "result.png" | "result.jpg") {
        return Err(Error::BadOutput);
    }
    let produced = scratch.0.join(&name);
    let authored = verify(&produced, &plan, &limits)?;
    // Move the verified file out of the scratch directory, which is then removed.
    let kept = work_dir.join(format!("authored-{}.{}", uuid::Uuid::new_v4(), &name["result.".len()..]));
    std::fs::rename(&produced, &kept).map_err(|_| Error::BadOutput)?;
    Ok(Authored { path: kept, ..authored })
}

/// Trust the helper's output only after reading the file's own header: a regular file, within the
/// size cap, of a picture format, with exactly the planned dimensions.
fn verify(path: &Path, plan: &Plan, limits: &Limits) -> Result<Authored, Error> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| Error::BadOutput)?;
    if !metadata.is_file()
        || metadata.len() == 0
        || metadata.len() > plan.max_output_bytes.min(limits.max_output_bytes)
    {
        return Err(Error::BadOutput);
    }
    let mut head = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(media_authoring::SNIFF_BYTES as u64).read_to_end(&mut head))
        .map_err(|_| Error::BadOutput)?;
    let (format, width, height) = media_authoring::sniff_image(&head).map_err(|_| Error::BadOutput)?;
    if (width, height) != (plan.output_width, plan.output_height) || format == Format::Webp {
        return Err(Error::BadOutput);
    }
    Ok(Authored { path: path.into(), format, width, height, bytes: metadata.len() })
}

// ---------------------------------------------------------------------------------------------
// Preparing media for sending: metadata removal and compression in the same confined helper.

use crate::send_prep::{self, Action, Container, MediaKind, Probe, Reply};

/// Plugins for reading video and audio (`send-probe`, remux and compression). Pictures never get
/// these: stripping them loads no plugin and compressing them uses `PLUGINS`.
const SEND_AV_PLUGINS: &[&str] = &[
    "libgstcoreelements.so",
    "libgsttypefindfunctions.so",
    "libgstplayback.so",
    "libgstisomp4.so",
    "libgstmatroska.so",
    "libgstogg.so",
    "libgstaudioparsers.so",
    "libgstopusparse.so",
    "libgstvideoparsersbad.so",
    "libgstflac.so",
    "libgstwavparse.so",
    "libgstmpg123.so",
    "libgstopus.so",
    "libgstvorbis.so",
    "libgstvpx.so",
    "libgstdav1d.so",
    "libgstopenh264.so",
    "libgstlibav.so",
    "libgstx264.so",
    "libgstfdkaac.so",
    "libgstvideoconvertscale.so",
    "libgstvideoconvert.so",
    "libgstvideoscale.so",
    "libgstvideofilter.so",
    "libgstaudioconvert.so",
    "libgstaudioresample.so",
    "libgstapp.so",
];
/// Longest line the helper may print, and most lines per run.
const MAX_LINE: usize = 256;
const MAX_LINES: usize = 10_000;
/// Beyond the helper's own alarm (deadline + 10 s), so a hung helper is killed from outside too.
const SEND_MARGIN: Duration = Duration::from_secs(15);

const UNAVAILABLE: &str = "Media processing is unavailable";
const NOT_STRIPPED: &str = "Couldn't remove metadata from this file";
const NOT_COMPRESSED: &str = "This file couldn't be compressed";
const TOO_LONG: &str = "Processing this file took too long";
const CANCELLED: &str = "Cancelled";
const TOO_LARGE: &str = "This file is too large to process";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum SendMode {
    Compress,
    Strip,
}
impl SendMode {
    fn prep(self) -> send_prep::Mode {
        match self {
            Self::Compress => send_prep::Mode::Compress,
            Self::Strip => send_prep::Mode::Strip,
        }
    }
    fn failure(self) -> &'static str {
        match self {
            Self::Compress => NOT_COMPRESSED,
            Self::Strip => NOT_STRIPPED,
        }
    }
}

/// A file ready to upload. The caller owns it and deletes it when finished.
#[derive(Debug)]
#[allow(dead_code)]
pub struct Prepared {
    pub path: PathBuf,
    pub extension: &'static str,
    pub mime: &'static str,
}

/// One line printed by `send` or `send-probe`.
#[derive(Debug, PartialEq, Eq)]
enum Line<'a> {
    Progress(u32),
    Json(&'a [u8]),
}

/// `progress <0..=1000>` (plain decimal) or one JSON object; anything else is refused.
fn parse_line(line: &[u8]) -> Option<Line<'_>> {
    if line.len() > MAX_LINE {
        return None;
    }
    if let Some(digits) = line.strip_prefix(b"progress ") {
        if digits.is_empty() || digits.len() > 4 || !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let value = std::str::from_utf8(digits).ok()?.parse::<u32>().ok()?;
        return (value <= 1000).then_some(Line::Progress(value));
    }
    (line.starts_with(b"{") && line.ends_with(b"}")).then_some(Line::Json(line))
}

/// Read the helper's stdout line by line, forwarding progress, until it closes. Returns its one
/// JSON line; `None` if it printed none, more than one, or anything malformed or too much.
fn read_lines(stdout: impl Read, progress: &std::sync::mpsc::Sender<u32>) -> Option<Vec<u8>> {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::new(stdout);
    let mut reply = None;
    for _ in 0..=MAX_LINES {
        let mut line = Vec::new();
        let read = (&mut reader).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line).ok()?;
        if read == 0 {
            return reply;
        }
        if line.pop() != Some(b'\n') {
            return None;
        }
        match parse_line(&line)? {
            Line::Progress(value) => {
                let _ = progress.send(value);
            }
            Line::Json(json) if reply.is_none() => reply = Some(json.to_vec()),
            Line::Json(_) => return None,
        }
    }
    None
}

#[derive(Debug, PartialEq, Eq)]
enum ProbeRefusal {
    TooLarge,
    Invalid,
}

/// Trust `send-probe` only for what it may say about a file this process classified as
/// `expected`: known values, the same kind and container, and plausible numbers.
fn validate_probe(reply: &[u8], expected: (MediaKind, Container)) -> Result<Probe, ProbeRefusal> {
    if reply.len() > MAX_LINE {
        return Err(ProbeRefusal::Invalid);
    }
    let probe: Probe = serde_json::from_slice(reply).map_err(|_| ProbeRefusal::Invalid)?;
    if (probe.kind, probe.container) != expected {
        return Err(ProbeRefusal::Invalid);
    }
    let size_ok = match (probe.width, probe.height) {
        (None, None) => true,
        (Some(width), Some(height)) => {
            probe.kind != MediaKind::Audio
                && (1..=send_prep::MAX_EDGE).contains(&width)
                && (1..=send_prep::MAX_EDGE).contains(&height)
        }
        _ => false,
    };
    let flags_ok = probe.kind == MediaKind::Image || (!probe.alpha && !probe.animated);
    let duration_ok = match probe.duration_ms {
        None => true,
        Some(0) => false,
        Some(_) => probe.kind != MediaKind::Image,
    };
    if !size_ok || !flags_ok || !duration_ok {
        return Err(ProbeRefusal::Invalid);
    }
    if probe.duration_ms.is_some_and(|ms| ms > send_prep::MAX_DURATION_MS) {
        return Err(ProbeRefusal::TooLarge);
    }
    Ok(probe)
}

enum Failure {
    Unavailable,
    Failed,
    TimedOut,
    Cancelled,
}

/// Run the helper in `mode` with `plugins`, feeding it `input` and forwarding its progress lines.
/// Returns its JSON line.
fn run_send_helper(
    source: &Path,
    out_dir: &Path,
    mode: &str,
    input: Vec<u8>,
    plugins: &[PathBuf],
    deadline: Duration,
    cancel: &dyn Fn() -> bool,
    progress: &dyn Fn(u32),
) -> Result<Vec<u8>, Failure> {
    let (Some(helper), Some(bwrap)) = (helper(), bwrap()) else { return Err(Failure::Unavailable) };
    let mut child = crate::confined::sandbox_command(
        &bwrap,
        &helper,
        crate::confined::Input::Path(source),
        Some(out_dir),
        plugins,
        &[mode],
    )
    .spawn()
    .map_err(|_| Failure::Unavailable)?;
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Failure::Failed);
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || read_lines(stdout, &sender));
    let forward = || {
        while let Ok(value) = receiver.try_recv() {
            progress(value);
        }
    };
    let code = wait_polling(&mut child, cancel, deadline, &forward).map_err(|error| match error {
        Error::Cancelled => Failure::Cancelled,
        Error::TimedOut => Failure::TimedOut,
        _ => Failure::Failed,
    })?;
    // The helper has exited, so its stdout is closed and the reader finishes.
    let reply = reader.join().ok().flatten();
    forward();
    match (code, reply) {
        (Some(0), Some(reply)) => Ok(reply),
        _ => Err(Failure::Failed),
    }
}

/// Read the first bytes of a file.
fn read_head(path: &Path, bytes: usize) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    std::fs::File::open(path).and_then(|file| file.take(bytes as u64).read_to_end(&mut head)).ok()?;
    Some(head)
}

/// The produced file is trusted only after its own header is read: a regular file (not a
/// symlink), not empty, within the cap, of the planned container, and for a compressed picture
/// of the reported size within the edge limit. Returns its size.
fn verify_send_output(path: &Path, action: Action, expected: Container, reply: &Reply, quality: send_prep::Quality) -> Option<u64> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > send_prep::MAX_OUTPUT_BYTES {
        return None;
    }
    let head = read_head(path, media_authoring::SNIFF_BYTES)?;
    if send_prep::classify(&head).map(|(_, container)| container) != Some(expected) {
        return None;
    }
    if let Action::CompressImage { .. } = action {
        let (_, width, height) = media_authoring::sniff_image(&head).ok()?;
        if (Some(width), Some(height)) != (reply.width, reply.height) || width.max(height) > quality.picture_max_edge() {
            return None;
        }
    }
    // A compressed video reports the size it encoded; it must fit the limit with even sides.
    if action == Action::CompressVideo {
        let size_ok = |side: Option<u32>| side.map_or(reply.width.is_none(), |side| side > 0 && side % 2 == 0);
        if !size_ok(reply.width) || !size_ok(reply.height) || reply.width.max(reply.height).unwrap_or(0) > quality.video_max_edge() {
            return None;
        }
    }
    Some(metadata.len())
}

/// One `send` run in `scratch`. Returns the produced file, its size and its name parts.
fn send_once(
    source: &Path,
    scratch: &Path,
    mode: SendMode,
    probe: &Probe,
    cancel: &dyn Fn() -> bool,
    progress: &dyn Fn(u32),
    quality: send_prep::Quality,
) -> Result<(PathBuf, u64, Action, &'static str, &'static str), &'static str> {
    let failed = mode.failure();
    let action = send_prep::plan_for(mode.prep(), probe.kind, probe.container, probe.alpha, probe.animated).ok_or(failed)?;
    let (mut name, mut extension, mut mime) = send_prep::output_name(action, probe.kind, probe.container).ok_or(failed)?;
    let plugins = match action {
        Action::StripImage | Action::StripAudioBytes => Vec::new(),
        Action::CompressImage { .. } => plugin_files(&plugin_dirs()),
        Action::Remux | Action::CompressVideo | Action::CompressAudio => {
            crate::confined::plugin_files(SEND_AV_PLUGINS, &plugin_dirs())
        }
    };
    let request = send_prep::Request {
        mode: mode.prep(),
        kind: probe.kind,
        container: probe.container,
        duration_ms: probe.duration_ms,
        quality,
    };
    let request = serde_json::to_vec(&request).map_err(|_| failed)?;
    let deadline = send_prep::deadline(probe.duration_ms) + SEND_MARGIN;
    let reply = run_send_helper(source, scratch, "send", request, &plugins, deadline, cancel, progress)
        .map_err(|failure| match failure {
            Failure::Unavailable => UNAVAILABLE,
            Failure::Failed => failed,
            Failure::TimedOut => TOO_LONG,
            Failure::Cancelled => CANCELLED,
        })?;
    let reply: Reply = serde_json::from_slice(&reply).map_err(|_| failed)?;
    let expected = send_prep::output_container(action, probe.container);
    // A Matroska remux whose streams all suit WebM is written as WebM.
    if action == Action::Remux && probe.container == Container::Matroska && reply.file == send_prep::WEBM_FILE {
        name = send_prep::WEBM_FILE;
        (extension, mime) = send_prep::webm_type(reply.width.is_some());
    }
    if reply.file != name || reply.kind != probe.kind || reply.container_out != expected {
        return Err(failed);
    }
    let path = scratch.join(name);
    let size = verify_send_output(&path, action, expected, &reply, quality).ok_or(failed)?;
    Ok((path, size, action, extension, mime))
}

/// Prepare `source` for sending in the confined helper: compress it, or remove its metadata
/// without re-encoding. The result is a new private file (`send-<uuid>.<ext>`, mode 0600) in
/// `dest_dir`; the source is never changed. A compressed file larger than its source is replaced
/// by the metadata-free original. Nothing ever falls back to the untouched source: every failure
/// is an error the caller shows. Blocks until done, so call it from a worker thread; `progress`
/// (0..=1000) is called on this thread. Compresses at the default quality; see
/// `prepare_for_send_with`.
#[allow(dead_code)]
pub fn prepare_for_send(
    source: &Path,
    mode: SendMode,
    dest_dir: &Path,
    cancel: &dyn Fn() -> bool,
    progress: &dyn Fn(u32),
) -> Result<Prepared, &'static str> {
    prepare_for_send_with(source, mode, dest_dir, cancel, progress, send_prep::Quality::default())
}

/// `prepare_for_send` at the given compression quality (picture and video size, bitrates). The
/// quality is passed to the helper as enum values only, and the output is checked against it.
#[allow(dead_code)]
pub fn prepare_for_send_with(
    source: &Path,
    mode: SendMode,
    dest_dir: &Path,
    cancel: &dyn Fn() -> bool,
    progress: &dyn Fn(u32),
    quality: send_prep::Quality,
) -> Result<Prepared, &'static str> {
    let failed = mode.failure();
    if !quality.check() {
        return Err(NOT_COMPRESSED);
    }
    let source = source.canonicalize().map_err(|_| failed)?;
    let metadata = std::fs::metadata(&source).map_err(|_| failed)?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(failed);
    }
    if metadata.len() > send_prep::MAX_INPUT_BYTES {
        return Err(TOO_LARGE);
    }
    // Only magic bytes are read here; nothing is decoded outside the sandbox.
    let head = read_head(&source, send_prep::HEAD_BYTES).ok_or(failed)?;
    let (kind, container) = send_prep::classify(&head).ok_or(failed)?;
    let scratch = tempdir_in(dest_dir).map_err(|_| UNAVAILABLE)?;
    let plugins = if container.is_av() {
        crate::confined::plugin_files(SEND_AV_PLUGINS, &plugin_dirs())
    } else {
        Vec::new()
    };
    let reply = run_send_helper(&source, &scratch.0, "send-probe", Vec::new(), &plugins, DEADLINE, cancel, &|_| {})
        .map_err(|failure| match failure {
            Failure::Unavailable => UNAVAILABLE,
            Failure::Failed => failed,
            Failure::TimedOut => TOO_LONG,
            Failure::Cancelled => CANCELLED,
        })?;
    let probe = validate_probe(&reply, (kind, container)).map_err(|refusal| match refusal {
        ProbeRefusal::TooLarge => TOO_LARGE,
        ProbeRefusal::Invalid => failed,
    })?;
    let (mut path, size, action, mut extension, mut mime) =
        send_once(&source, &scratch.0, mode, &probe, cancel, progress, quality)?;
    let compressed = !matches!(action, Action::StripImage | Action::StripAudioBytes | Action::Remux);
    if mode == SendMode::Compress && compressed && size > metadata.len() {
        let _ = std::fs::remove_file(&path);
        (path, _, _, extension, mime) = send_once(&source, &scratch.0, SendMode::Strip, &probe, cancel, progress, quality)?;
    }
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|_| failed)?;
    let kept = dest_dir.join(format!("send-{}.{extension}", uuid::Uuid::new_v4()));
    std::fs::rename(&path, &kept).map_err(|_| failed)?;
    Ok(Prepared { path: kept, extension, mime })
}

/// A private scratch directory removed on drop, including after a failure.
struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn tempdir() -> Result<Scratch, Error> {
    tempdir_in(&std::env::temp_dir())
}
fn tempdir_in(parent: &Path) -> Result<Scratch, Error> {
    use std::os::unix::fs::DirBuilderExt;
    let path = parent.join(format!(".monogram-author-{}", uuid::Uuid::new_v4()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .map_err(|_| Error::Unavailable)?;
    Ok(Scratch(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_authoring::{Mark, Rect, Rotation};

    fn args(command: &Command) -> Vec<String> {
        command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn the_sandbox_has_no_network_one_writable_directory_and_only_listed_plugins() {
        let command = sandbox_command(
            Path::new("/usr/bin/bwrap"),
            Path::new("/opt/helper"),
            Path::new("/home/me/photo.png"),
            Path::new("/tmp/scratch"),
            &[PathBuf::from("/usr/lib/gstreamer-1.0/libgstpng.so")],
            "run",
        );
        let args = args(&command);
        let has = |needle: &[&str]| args.windows(needle.len()).any(|w| w == needle);
        for flag in ["--unshare-all", "--die-with-parent", "--new-session", "--clearenv"] {
            assert!(args.iter().any(|arg| arg == flag), "{flag}");
        }
        assert!(has(&["--cap-drop", "ALL"]));
        assert!(!args.iter().any(|arg| arg == "--share-net"), "network stays unshared");
        assert!(has(&["--ro-bind", "/home/me/photo.png", "/in/source"]), "source is read-only");
        assert!(has(&["--bind", "/tmp/scratch", "/out"]), "one writable directory");
        assert_eq!(args.iter().filter(|arg| *arg == "--bind").count(), 1);
        assert!(has(&["--ro-bind", "/usr/lib/gstreamer-1.0/libgstpng.so", "/plugins/libgstpng.so"]));
        assert!(has(&["--setenv", "GST_PLUGIN_SYSTEM_PATH_1_0", "/plugins"]));
        assert!(has(&["--setenv", "GST_REGISTRY_FORK", "no"]), "no plugin scanner process");
        assert_eq!(args.last().map(String::as_str), Some("run"));
    }

    #[test]
    fn plugin_files_are_found_by_name_across_search_directories() {
        let root = std::env::temp_dir().join(format!("plugin-test-{}", uuid::Uuid::new_v4()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("libgstpng.so"), b"x").unwrap();
        std::fs::write(b.join("libgstjpeg.so"), b"x").unwrap();
        std::fs::write(b.join("libgstevil.so"), b"x").unwrap();
        let found = plugin_files(&[a.clone(), b.clone()]);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found, [a.join("libgstpng.so"), b.join("libgstjpeg.so")]);
    }

    #[test]
    fn output_is_trusted_only_when_its_own_header_matches_the_plan() {
        let dir = tempdir().unwrap();
        let plan = Plan {
            kind: Kind::Image,
            crop: Rect { x: 0, y: 0, width: 10, height: 10 },
            rotation: Rotation::None,
            trim: None,
            output_width: 10,
            output_height: 10,
            max_output_bytes: 1024,
            marks: vec![],
        };
        let png = |width: u32, height: u32| {
            let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
            bytes.extend_from_slice(&13u32.to_be_bytes());
            bytes.extend_from_slice(b"IHDR");
            bytes.extend_from_slice(&width.to_be_bytes());
            bytes.extend_from_slice(&height.to_be_bytes());
            bytes
        };
        let file = dir.0.join("result.png");
        std::fs::write(&file, png(10, 10)).unwrap();
        assert_eq!(verify(&file, &plan, &Limits::default()).unwrap().width, 10);
        std::fs::write(&file, png(11, 10)).unwrap();
        assert_eq!(verify(&file, &plan, &Limits::default()).unwrap_err(), Error::BadOutput, "wrong size");
        std::fs::write(&file, b"not a picture").unwrap();
        assert_eq!(verify(&file, &plan, &Limits::default()).unwrap_err(), Error::BadOutput);
        std::fs::write(&file, vec![0u8; 2048]).unwrap();
        assert_eq!(verify(&file, &plan, &Limits::default()).unwrap_err(), Error::BadOutput, "over the cap");
        let link = dir.0.join("link.png");
        std::fs::write(&file, png(10, 10)).unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(verify(&link, &plan, &Limits::default()).unwrap_err(), Error::BadOutput, "symlinks are refused");
    }

    #[test]
    fn scratch_directories_are_private_and_removed_on_drop() {
        use std::os::unix::fs::PermissionsExt;
        let path = {
            let scratch = tempdir().unwrap();
            assert_eq!(std::fs::metadata(&scratch.0).unwrap().permissions().mode() & 0o777, 0o700);
            scratch.0.clone()
        };
        assert!(!path.exists());
    }

    // The tests below run the real helper in bubblewrap; build it first with `cargo build --bins`.
    const NEVER: &dyn Fn() -> bool = &|| false;
    fn fixture(name: &str, bytes: &[u8]) -> (Scratch, PathBuf) {
        let dir = tempdir().unwrap();
        let path = dir.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        (dir, path)
    }
    fn gradient_png() -> Vec<u8> {
        // 64x32 RGB gradient, written by the scratchpad generator and embedded as hex.
        include_bytes!("../tests/fixtures/authoring/gradient-64x32.png").to_vec()
    }

    /// The helper hardens itself, then tries calls a picture decoder must never make.
    #[test]
    #[ignore = "requires the built helper (cargo build --bins)"]
    fn the_helper_filter_really_refuses_dangerous_calls_but_not_ordinary_ones() {
        let helper = helper().expect("built helper");
        let output = Command::new(helper).arg("selftest").output().unwrap();
        let report = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "the filter let something through:\n{report}");
        for call in ["socket", "io_uring_setup", "bpf", "keyctl", "userfaultfd", "perf_event_open", "execve", "mount"] {
            assert!(report.contains(&format!("{call}: refused")), "{call} must be refused:\n{report}");
        }
        assert!(report.contains("ordinary calls and threads: work"), "{report}");
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn crop_rotate_and_scale_run_in_the_real_sandbox() {
        let (_dir, source) = fixture("photo.png", &gradient_png());
        let info = probe(&source, NEVER).unwrap();
        assert_eq!((info.width, info.height, info.kind), (64, 32, Kind::Image));
        let work = tempdir().unwrap();
        let job = Job {
            crop: Some(Rect { x: 16, y: 8, width: 32, height: 16 }),
            rotation: Rotation::Clockwise90,
            max_edge: Some(8),
            ..Default::default()
        };
        let made = author(&source, &job, &work.0, NEVER).unwrap();
        // 32x16 cropped, turned to 16x32, then scaled so the long edge is 8.
        assert_eq!((made.width, made.height, made.format), (4, 8, Format::Png));
        assert!(made.path.starts_with(&work.0) && made.path.is_file());
        let leftovers: Vec<_> = std::fs::read_dir(&work.0).unwrap().collect();
        assert_eq!(leftovers.len(), 1, "scratch directory removed, only the result remains");
        assert!(std::fs::read(&source).unwrap() == gradient_png(), "the original is untouched");
    }

    fn pixel_at(decoded: &(usize, usize, usize, Vec<u8>), x: usize, y: usize) -> [u8; 3] {
        let (width, _, channels, pixels) = decoded;
        let at = (y * width + x) * channels;
        [pixels[at], pixels[at + 1], pixels[at + 2]]
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn a_square_is_drawn_by_the_helper_and_nothing_else_changes() {
        let (_dir, source) = fixture("photo.png", &gradient_png());
        let original = decode_png(&gradient_png());
        let work = tempdir().unwrap();
        let job = Job {
            marks: vec![Mark::Square { rect: Rect { x: 8, y: 4, width: 20, height: 12 }, color: [255, 0, 0], stroke: 2 }],
            ..Default::default()
        };
        let made = author(&source, &job, &work.0, NEVER).unwrap();
        assert_eq!((made.width, made.height), (64, 32));
        let marked = decode_png(&std::fs::read(&made.path).unwrap());
        for (x, y) in [(8, 4), (27, 4), (8, 15), (27, 15), (9, 5), (17, 4), (17, 5), (8, 9), (27, 9)] {
            assert_eq!(pixel_at(&marked, x, y), [255, 0, 0], "({x},{y}) is on the outline");
        }
        for (x, y) in [(17, 9), (12, 8), (7, 4), (28, 4), (8, 3), (8, 16), (0, 0), (63, 31), (40, 20)] {
            assert_eq!(pixel_at(&marked, x, y), pixel_at(&original, x, y), "({x},{y}) is untouched");
        }
        assert!(std::fs::read(&source).unwrap() == gradient_png(), "the original is untouched");
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn marks_follow_the_crop_and_the_rotation() {
        let (_dir, source) = fixture("photo.png", &gradient_png());
        let work = tempdir().unwrap();
        let job = Job {
            crop: Some(Rect { x: 4, y: 2, width: 40, height: 20 }),
            rotation: Rotation::Clockwise90,
            // In source pixels: its top-left corner is (4, 2) inside the crop.
            marks: vec![Mark::Square { rect: Rect { x: 8, y: 4, width: 20, height: 12 }, color: [0, 0, 255], stroke: 2 }],
            ..Default::default()
        };
        let made = author(&source, &job, &work.0, NEVER).unwrap();
        assert_eq!((made.width, made.height), (20, 40), "40x20 turned a quarter");
        let marked = decode_png(&std::fs::read(&made.path).unwrap());
        // Crop-local (x, y) goes to (20 - 1 - y, x) after a clockwise quarter turn.
        let turned = |x: usize, y: usize| (19 - y, x);
        for (x, y) in [(4, 2), (23, 2), (4, 13), (23, 13), (10, 2), (4, 8)] {
            let (tx, ty) = turned(x, y);
            assert_eq!(pixel_at(&marked, tx, ty), [0, 0, 255], "crop-local ({x},{y}) on the outline");
        }
        let (cx, cy) = turned(14, 8);
        assert_ne!(pixel_at(&marked, cx, cy), [0, 0, 255], "the inside of the square is not painted");
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn circles_arrows_and_freehand_lines_are_drawn_by_the_helper() {
        let (_dir, source) = fixture("photo.png", &gradient_png());
        let original = decode_png(&gradient_png());
        let work = tempdir().unwrap();
        let job = Job {
            marks: vec![
                Mark::Circle { rect: Rect { x: 4, y: 2, width: 20, height: 20 }, color: [0, 255, 0], stroke: 2 },
                Mark::Arrow { from: (30, 6), to: (60, 6), color: [0, 0, 255], stroke: 2 },
                Mark::Freehand { points: vec![(30, 20), (60, 20), (60, 30)], color: [255, 255, 0], stroke: 2, pressure: vec![] },
            ],
            ..Default::default()
        };
        let made = author(&source, &job, &work.0, NEVER).unwrap();
        let marked = decode_png(&std::fs::read(&made.path).unwrap());
        let painted = |points: &[(usize, usize)], colour: [u8; 3], what: &str| {
            for (x, y) in points {
                assert_eq!(pixel_at(&marked, *x, *y), colour, "{what} at ({x},{y})");
            }
        };
        painted(&[(13, 2), (14, 2), (4, 11), (23, 11), (13, 21)], [0, 255, 0], "the ring");
        painted(&[(31, 6), (45, 6), (59, 6), (60, 6), (54, 9), (54, 3)], [0, 0, 255], "the arrow");
        painted(&[(30, 20), (45, 20), (60, 20), (60, 25), (60, 30)], [255, 255, 0], "the line");
        for (x, y) in [(14, 12), (45, 12), (0, 0), (20, 28), (63, 0), (45, 26), (40, 31)] {
            assert_eq!(pixel_at(&marked, x, y), pixel_at(&original, x, y), "({x},{y}) is untouched");
        }
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn arrows_and_lines_follow_the_crop_and_the_rotation() {
        let (_dir, source) = fixture("photo.png", &gradient_png());
        let work = tempdir().unwrap();
        let job = Job {
            crop: Some(Rect { x: 4, y: 2, width: 40, height: 20 }),
            rotation: Rotation::Clockwise90,
            marks: vec![
                // Crop-local: a horizontal arrow along y = 8 from x = 6 to x = 30.
                Mark::Arrow { from: (10, 10), to: (34, 10), color: [0, 0, 255], stroke: 2 },
                Mark::Freehand { points: vec![(10, 18), (34, 18)], color: [255, 255, 0], stroke: 2, pressure: vec![] },
            ],
            ..Default::default()
        };
        let made = author(&source, &job, &work.0, NEVER).unwrap();
        assert_eq!((made.width, made.height), (20, 40));
        let marked = decode_png(&std::fs::read(&made.path).unwrap());
        // Crop-local (x, y) goes to (19 - y, x) after a clockwise quarter turn, so the horizontal
        // arrow (y = 8) became a vertical one at x = 11 and the line (y = 16) one at x = 3.
        for y in [8, 14, 20, 28] {
            assert_eq!(pixel_at(&marked, 11, y), [0, 0, 255], "arrow shaft at row {y}");
        }
        for y in [6, 14, 24, 30] {
            assert_eq!(pixel_at(&marked, 3, y), [255, 255, 0], "line at row {y}");
        }
        // Between the two lines, four pixels from each, nothing is drawn.
        let between = pixel_at(&marked, 7, 10);
        assert!(between != [0, 0, 255] && between != [255, 255, 0], "{between:?}");
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn a_stroke_outside_the_picture_is_refused_before_the_sandbox_runs() {
        let (_dir, source) = fixture("photo.png", &gradient_png());
        let work = tempdir().unwrap();
        for mark in [
            Mark::Arrow { from: (0, 0), to: (65, 10), color: [0, 0, 0], stroke: 2 },
            Mark::Freehand { points: vec![(1, 1), (10, 33)], color: [0, 0, 0], stroke: 2, pressure: vec![] },
            Mark::Freehand { points: vec![], color: [0, 0, 0], stroke: 2, pressure: vec![] },
            Mark::Circle { rect: Rect { x: 50, y: 0, width: 20, height: 20 }, color: [0, 0, 0], stroke: 2 },
        ] {
            let job = Job { marks: vec![mark], ..Default::default() };
            assert!(author(&source, &job, &work.0, NEVER).is_err());
        }
        assert_eq!(std::fs::read_dir(&work.0).unwrap().count(), 0, "nothing was written");
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn text_is_composited_by_the_helper_at_exact_pixels() {
        let (_dir, source) = fixture("photo.png", &gradient_png());
        let original = decode_png(&gradient_png());
        let work = tempdir().unwrap();
        // A bitmap that is fully covered in the left half and empty in the right, for exact pixels.
        let (tw, th) = (20usize, 10usize);
        let coverage: Vec<u8> = (0..tw * th).map(|i| if i % tw < tw / 2 { 255 } else { 0 }).collect();
        let job = Job {
            marks: vec![
                Mark::Text { rect: Rect { x: 8, y: 6, width: tw as u32, height: th as u32 }, color: [255, 255, 0], mask: media_authoring::encode_mask(&coverage) },
            ],
            ..Default::default()
        };
        let made = author(&source, &job, &work.0, NEVER).unwrap();
        let marked = decode_png(&std::fs::read(&made.path).unwrap());
        for (x, y) in [(8, 6), (17, 6), (8, 15), (17, 15), (12, 10)] {
            assert_eq!(pixel_at(&marked, x, y), [255, 255, 0], "({x},{y}) is covered");
        }
        for (x, y) in [(18, 6), (27, 15), (7, 6), (8, 5), (8, 16), (0, 0), (40, 20)] {
            assert_eq!(pixel_at(&marked, x, y), pixel_at(&original, x, y), "({x},{y}) is untouched");
        }
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn a_request_larger_than_the_pipe_buffer_still_reaches_the_helper() {
        let (_dir, source) = fixture("photo.png", &gradient_png());
        let work = tempdir().unwrap();
        // A 64x32 picture can hold at most a 64x32 bitmap, so make the request big with many
        // marks that all carry a poorly packing mask of the full size.
        let mut seed = 99u32;
        let noise: Vec<u8> = (0..64 * 32)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 24) as u8
            })
            .collect();
        let mask = media_authoring::encode_mask(&noise);
        let marks: Vec<Mark> = (0..4).map(|_| Mark::Text { rect: Rect { x: 0, y: 0, width: 64, height: 32 }, color: [255, 0, 0], mask: mask.clone() }).collect();
        let job = Job { marks, ..Default::default() };
        let json = serde_json::to_vec(&job).unwrap();
        assert!(json.len() > 8_000, "a sizeable request: {} bytes", json.len());
        let made = author(&source, &job, &work.0, NEVER).unwrap();
        assert_eq!((made.width, made.height), (64, 32));
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn a_mark_outside_the_picture_is_refused_before_the_sandbox_runs() {
        let (_dir, source) = fixture("photo.png", &gradient_png());
        let work = tempdir().unwrap();
        let job = Job {
            marks: vec![Mark::Square { rect: Rect { x: 60, y: 0, width: 20, height: 12 }, color: [255, 0, 0], stroke: 2 }],
            ..Default::default()
        };
        assert!(author(&source, &job, &work.0, NEVER).is_err());
        assert_eq!(std::fs::read_dir(&work.0).unwrap().count(), 0, "nothing was written");
    }

    /// Minimal PNG reader for 8-bit RGB/RGBA, non-interlaced files (what the helper writes), so
    /// tests can check that the right pixels ended up in the right places.
    fn decode_png(bytes: &[u8]) -> (usize, usize, usize, Vec<u8>) {
        let (width, height) = (
            u32::from_be_bytes(bytes[16..20].try_into().unwrap()) as usize,
            u32::from_be_bytes(bytes[20..24].try_into().unwrap()) as usize,
        );
        assert_eq!((bytes[24], bytes[28]), (8, 0), "8-bit, not interlaced");
        let channels = match bytes[25] {
            2 => 3,
            6 => 4,
            other => panic!("unexpected colour type {other}"),
        };
        let (mut at, mut data) = (8, Vec::new());
        while at + 8 <= bytes.len() {
            let length = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
            if &bytes[at + 4..at + 8] == b"IDAT" {
                data.extend_from_slice(&bytes[at + 8..at + 8 + length]);
            }
            at += 12 + length;
        }
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&data[..]).read_to_end(&mut raw).unwrap();
        let stride = width * channels;
        let mut pixels = vec![0u8; stride * height];
        for y in 0..height {
            let filter = raw[y * (stride + 1)];
            for i in 0..stride {
                let value = raw[y * (stride + 1) + 1 + i];
                let left = if i >= channels { pixels[y * stride + i - channels] } else { 0 };
                let up = if y > 0 { pixels[(y - 1) * stride + i] } else { 0 };
                let corner = if y > 0 && i >= channels { pixels[(y - 1) * stride + i - channels] } else { 0 };
                let predicted = match filter {
                    0 => 0,
                    1 => left,
                    2 => up,
                    3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                    4 => {
                        let (a, b, c) = (i32::from(left), i32::from(up), i32::from(corner));
                        let p = a + b - c;
                        let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                        (if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }) as u8
                    }
                    other => panic!("filter {other}"),
                };
                pixels[y * stride + i] = value.wrapping_add(predicted);
            }
        }
        (width, height, channels, pixels)
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn crop_and_rotation_move_the_right_pixels() {
        let (_dir, source) = fixture("photo.png", &gradient_png());
        let work = tempdir().unwrap();
        let job = Job {
            crop: Some(Rect { x: 16, y: 8, width: 32, height: 16 }),
            rotation: Rotation::Clockwise90,
            ..Default::default()
        };
        let made = author(&source, &job, &work.0, NEVER).unwrap();
        assert_eq!((made.width, made.height), (16, 32));
        let (width, height, channels, pixels) = decode_png(&std::fs::read(&made.path).unwrap());
        assert_eq!((width, height), (16, 32));
        // The source is the gradient (x*4, y*8, (x+y)*2). Clockwise: out(ox, oy) = crop(oy, 15-ox).
        for (ox, oy) in [(0, 0), (15, 0), (0, 31), (15, 31), (7, 12)] {
            let (sx, sy) = (16 + oy, 8 + (15 - ox));
            let expected = [(sx * 4 % 256) as u8, (sy * 8 % 256) as u8, ((sx + sy) * 2 % 256) as u8];
            let at = (oy * width + ox) * channels;
            assert_eq!(pixels[at..at + 3], expected, "pixel ({ox}, {oy}) comes from source ({sx}, {sy})");
        }
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn jpeg_keeps_its_format_and_exif_orientation_and_webp_becomes_png() {
        let work = tempdir().unwrap();
        let plain = include_bytes!("../tests/fixtures/authoring/smpte-64x32.jpg");
        let turned = include_bytes!("../tests/fixtures/authoring/smpte-exif90-64x32.jpg");
        let webp = include_bytes!("../tests/fixtures/authoring/gradient-64x32.webp");
        let edit = |name: &str, bytes: &[u8]| {
            let (_dir, source) = fixture(name, bytes);
            let info = probe(&source, NEVER).unwrap();
            let made = author(&source, &Job::default(), &work.0, NEVER).unwrap();
            (info, made)
        };
        let (info, made) = edit("a.jpg", plain);
        assert_eq!((info.width, info.height, made.format), (64, 32, Format::Jpeg));
        // The phone-style orientation tag is applied: the file is stored 64x32 but shown 32x64.
        let (info, made) = edit("b.jpg", turned);
        assert_eq!((info.width, info.height), (32, 64));
        assert_eq!((made.width, made.height, made.format), (32, 64, Format::Jpeg));
        let (info, made) = edit("c.webp", webp);
        assert_eq!((info.width, info.height), (64, 32));
        assert_eq!((made.format, made.path.extension().unwrap().to_str().unwrap()), (Format::Png, "png"));
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn hostile_files_are_refused_or_fail_without_hanging() {
        let started = Instant::now();
        let png_claiming = |width: u32, height: u32| {
            let mut bytes = gradient_png();
            bytes[16..20].copy_from_slice(&width.to_be_bytes());
            bytes[20..24].copy_from_slice(&height.to_be_bytes());
            bytes
        };
        for (name, bytes) in [
            ("text.png", b"hello, not a picture".to_vec()),
            ("anim.gif", b"GIF89a\x01\x00\x01\x00\x00\x00\x00;".to_vec()),
            ("huge.png", png_claiming(60_000, 60_000)),
            ("zero.png", png_claiming(0, 10)),
            ("truncated.png", gradient_png()[..60].to_vec()),
            ("empty.png", Vec::new()),
        ] {
            let (_dir, source) = fixture(name, &bytes);
            let work = tempdir().unwrap();
            let result = author(&source, &Job::default(), &work.0, NEVER);
            assert!(result.is_err(), "{name} must not be edited");
            assert_eq!(std::fs::read_dir(&work.0).unwrap().count(), 0, "{name} leaves nothing behind");
        }
        assert!(started.elapsed() < Duration::from_secs(60));
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn editing_can_be_cancelled_and_missing_sources_are_unavailable() {
        let (_dir, source) = fixture("photo.png", &gradient_png());
        let work = tempdir().unwrap();
        assert_eq!(
            author(&source, &Job::default(), &work.0, &|| true).unwrap_err(),
            Error::Cancelled
        );
        assert_eq!(
            probe(Path::new("/nonexistent/photo.png"), NEVER).unwrap_err(),
            Error::Unavailable
        );
    }

    #[test]
    fn a_request_the_helper_would_cut_off_is_refused_here_with_its_real_reason() {
        use crate::media_authoring::{encode_mask, Mark};
        let limits = Limits::default();
        let info = SourceInfo { kind: Kind::Image, width: 3000, height: 3000, duration_ms: None, bytes: 1000 };
        // Noise does not pack, so a few large text bitmaps make a request over a mebibyte.
        let mut seed = 7u32;
        let noise: Vec<u8> = (0..700_000)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 24) as u8
            })
            .collect();
        let mark = Mark::Text { rect: Rect { x: 0, y: 0, width: 1000, height: 700 }, color: [0, 0, 0], mask: encode_mask(&noise) };
        let plan = |marks: Vec<Mark>| Plan {
            kind: Kind::Image,
            crop: Rect { x: 0, y: 0, width: 3000, height: 3000 },
            rotation: Rotation::None,
            trim: None,
            output_width: 3000,
            output_height: 3000,
            max_output_bytes: 1 << 20,
            marks,
        };
        assert!(build_request(&plan(vec![mark.clone()]), &info, &limits).is_ok(), "one bitmap fits");
        let refused = build_request(&plan(vec![mark.clone(), mark.clone()]), &info, &limits);
        assert!(matches!(refused, Err(Error::Refused(media_authoring::Error::JobTooLarge))), "{refused:?}");
        assert_eq!(Error::Refused(media_authoring::Error::JobTooLarge).to_string(), "There is too much drawn or typed on this picture to save");
    }

    // Preparing media for sending.

    #[test]
    fn helper_lines_are_parsed_strictly() {
        assert_eq!(parse_line(b"progress 0"), Some(Line::Progress(0)));
        assert_eq!(parse_line(b"progress 1000"), Some(Line::Progress(1000)));
        assert_eq!(parse_line(b"progress 0042"), Some(Line::Progress(42)));
        for bad in [&b"progress 1001"[..], b"progress -1", b"progress +5", b"progress ", b"progress 10000", b"progress 1 ", b"Progress 5", b"hello", b"", b"{\"a\":1"] {
            assert_eq!(parse_line(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
        assert_eq!(parse_line(b"{\"file\":\"x\"}"), Some(Line::Json(b"{\"file\":\"x\"}")));
        let long = [b"{".as_slice(), &[b' '; MAX_LINE], b"}"].concat();
        assert_eq!(parse_line(&long), None, "too long");
    }

    #[test]
    fn helper_output_gives_progress_and_exactly_one_reply() {
        let run = |output: &[u8]| {
            let (sender, receiver) = std::sync::mpsc::channel();
            let reply = read_lines(output, &sender);
            drop(sender);
            (reply, receiver.iter().collect::<Vec<_>>())
        };
        let (reply, seen) = run(b"progress 0\nprogress 500\n{\"file\":\"result.jpg\"}\n");
        assert_eq!(reply.as_deref(), Some(&b"{\"file\":\"result.jpg\"}"[..]));
        assert_eq!(seen, [0, 500]);
        assert_eq!(run(b"progress 0\n").0, None, "no reply");
        assert_eq!(run(b"{\"a\":1}\n{\"b\":2}\n").0, None, "two replies");
        assert_eq!(run(b"{\"a\":1}").0, None, "unterminated");
        assert_eq!(run(b"progress 5\nsomething else\n{\"a\":1}\n").0, None, "an unknown line");
        let long = [&[b'{'; 300][..], b"}\n"].concat();
        assert_eq!(run(&long).0, None, "an overlong line");
        let flood: Vec<u8> = b"progress 1\n".repeat(MAX_LINES + 1).into_iter().chain(b"{}\n".iter().copied()).collect();
        assert_eq!(run(&flood).0, None, "too many lines");
        let many: Vec<u8> = b"progress 1\n".repeat(MAX_LINES - 1).into_iter().chain(b"{}\n".iter().copied()).collect();
        assert_eq!(run(&many).0.as_deref(), Some(&b"{}"[..]));
    }

    #[test]
    fn probe_replies_are_validated_strictly() {
        use crate::send_prep::{Container::*, MediaKind::*};
        let ok = |json: &str, expected| validate_probe(json.as_bytes(), expected);
        let image = ok(r#"{"kind":"image","container":"png","alpha":true,"animated":false,"width":3000,"height":2000}"#, (Image, Png)).unwrap();
        assert_eq!((image.alpha, image.width, image.height), (true, Some(3000), Some(2000)));
        assert!(ok(r#"{"kind":"image","container":"gif","alpha":false,"animated":true}"#, (Image, Gif)).is_ok());
        assert!(ok(r#"{"kind":"audio","container":"mp3","alpha":false,"animated":false,"duration_ms":180000}"#, (Audio, Mp3)).is_ok());
        assert!(ok(r#"{"kind":"video","container":"mp4","alpha":false,"animated":false,"duration_ms":5000,"width":1920,"height":1080}"#, (Video, Mp4)).is_ok());
        assert_eq!(
            ok(r#"{"kind":"audio","container":"mp3","alpha":false,"animated":false,"duration_ms":3600001}"#, (Audio, Mp3)).unwrap_err(),
            ProbeRefusal::TooLarge
        );
        for (json, expected) in [
            (r#"{"kind":"image","container":"png","alpha":false,"animated":false}"#, (Image, Jpeg)),
            (r#"{"kind":"video","container":"mp4","alpha":false,"animated":false}"#, (Audio, Mp4)),
            (r#"{"kind":"image","container":"png","alpha":false,"animated":false,"extra":1}"#, (Image, Png)),
            (r#"{"kind":"image","container":"bmp","alpha":false,"animated":false}"#, (Image, Png)),
            (r#"{"kind":"image","container":"png","alpha":false,"animated":false,"width":0,"height":5}"#, (Image, Png)),
            (r#"{"kind":"image","container":"png","alpha":false,"animated":false,"width":20000,"height":5}"#, (Image, Png)),
            (r#"{"kind":"image","container":"png","alpha":false,"animated":false,"width":5}"#, (Image, Png)),
            (r#"{"kind":"image","container":"png","alpha":false,"animated":false,"duration_ms":5}"#, (Image, Png)),
            (r#"{"kind":"audio","container":"flac","alpha":true,"animated":false}"#, (Audio, Flac)),
            (r#"{"kind":"audio","container":"flac","alpha":false,"animated":false,"width":5,"height":5}"#, (Audio, Flac)),
            (r#"{"kind":"audio","container":"flac","alpha":false,"animated":false,"duration_ms":0}"#, (Audio, Flac)),
            (r#"{"kind":"audio","container":"flac","alpha":false,"animated":false,"duration_ms":-5}"#, (Audio, Flac)),
            ("not json", (Audio, Flac)),
        ] {
            assert_eq!(ok(json, expected).unwrap_err(), ProbeRefusal::Invalid, "{json}");
        }
        let padded = format!("{{\"kind\":\"audio\",\"container\":\"flac\",\"alpha\":false,\"animated\":false{}}}", " ".repeat(300));
        assert_eq!(ok(&padded, (Audio, Flac)).unwrap_err(), ProbeRefusal::Invalid, "too long");
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|window| window == needle)
    }

    /// A JPEG with EXIF (orientation 6 and a GPS block), XMP, IPTC and a comment. The entropy
    /// coded data is not a real picture: stripping never decodes it.
    fn jpeg_with_gps() -> Vec<u8> {
        let segment = |marker: u8, payload: &[u8]| {
            let mut v = vec![0xff, marker];
            v.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
            v.extend_from_slice(payload);
            v
        };
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0".to_vec();
        exif.extend_from_slice(&2u16.to_le_bytes());
        exif.extend_from_slice(&[0x12, 0x01, 0x03, 0x00, 0x01, 0, 0, 0, 6, 0, 0, 0]);
        exif.extend_from_slice(&[0x25, 0x88, 0x04, 0x00, 0x01, 0, 0, 0, 38, 0, 0, 0]);
        exif.extend_from_slice(&[0, 0, 0, 0]);
        exif.extend_from_slice(b"GPSLatitude 48.8584N GPSLongitude 2.2945E");
        let mut v = vec![0xff, 0xd8];
        v.extend(segment(0xe0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"));
        v.extend(segment(0xe1, &exif));
        v.extend(segment(0xe1, b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta>secret</x:xmpmeta>"));
        v.extend(segment(0xed, b"Photoshop 3.0\08BIM\x04\x04caption secret"));
        v.extend(segment(0xfe, b"a comment by somebody"));
        v.extend(segment(0xdb, &[[0u8].as_slice(), &[1u8; 64]].concat()));
        v.extend(segment(0xc0, &[8, 0, 16, 0, 16, 1, 1, 0x11, 0]));
        v.extend(segment(0xc4, &[[0u8, 1].as_slice(), &[0u8; 16]].concat()));
        v.extend(segment(0xda, &[1, 1, 0, 0, 0x3f, 0]));
        v.extend([0x12, 0x34, 0xff, 0x00, 0x56, 0xff, 0xd9]);
        v
    }

    /// An RGB noise PNG of the given size, written here so no fixture file is needed. Noise keeps
    /// the PNG larger than its JPEG, so compression is not undone as "larger than the source".
    fn big_png(width: u32, height: u32) -> Vec<u8> {
        use std::io::Write as _;
        let mut raw = Vec::with_capacity((width as usize * 3 + 1) * height as usize);
        let mut seed = 12345u32;
        for _ in 0..height {
            raw.push(0);
            for _ in 0..width * 3 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                raw.push((seed >> 24) as u8);
            }
        }
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        zlib.write_all(&raw).unwrap();
        let data = zlib.finish().unwrap();
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8; 4], body: &[u8]| {
            png.extend_from_slice(&(body.len() as u32).to_be_bytes());
            let mut crc = flate2::Crc::new();
            crc.update(kind);
            crc.update(body);
            png.extend_from_slice(kind);
            png.extend_from_slice(body);
            png.extend_from_slice(&crc.sum().to_be_bytes());
        };
        let mut ihdr = width.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(b"IHDR", &ihdr);
        chunk(b"tEXt", b"Author\0secret person");
        chunk(b"IDAT", &data);
        chunk(b"IEND", b"");
        png
    }

    fn assert_private_send_file(prepared: &Prepared, work: &Path, extension: &str) {
        use std::os::unix::fs::PermissionsExt;
        assert!(prepared.path.starts_with(work) && prepared.path.is_file());
        assert_eq!(prepared.extension, extension);
        assert_eq!(prepared.path.extension().unwrap().to_str().unwrap(), extension);
        assert!(prepared.path.file_name().unwrap().to_str().unwrap().starts_with("send-"));
        assert_eq!(std::fs::metadata(&prepared.path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(work).unwrap().count(), 1, "only the result remains");
    }

    #[test]
    #[ignore = "requires the built helper and real bubblewrap namespaces"]
    fn metadata_is_removed_from_a_jpeg_and_its_orientation_kept() {
        let (_dir, source) = fixture("photo.jpg", &jpeg_with_gps());
        let work = tempdir().unwrap();
        let seen = std::cell::RefCell::new(Vec::new());
        let prepared = prepare_for_send(&source, SendMode::Strip, &work.0, NEVER, &|p| seen.borrow_mut().push(p)).unwrap();
        assert_private_send_file(&prepared, &work.0, "jpg");
        assert_eq!(prepared.mime, "image/jpeg");
        let out = std::fs::read(&prepared.path).unwrap();
        for needle in [&b"GPS"[..], b"xmpmeta", b"8BIM", b"a comment", b"secret"] {
            assert!(!contains(&out, needle), "{:?} left", String::from_utf8_lossy(needle));
        }
        // Only the minimal EXIF that carries the orientation is written back.
        assert!(out.windows(4).filter(|w| *w == b"Exif").count() <= 1);
        assert_eq!(crate::strip_image::jpeg_orientation(&out), 6);
        assert_eq!(seen.borrow().last(), Some(&1000), "progress reached the end");
        assert_eq!(std::fs::read(&source).unwrap(), jpeg_with_gps(), "the original is untouched");
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn a_large_png_is_compressed_to_a_jpeg_within_the_edge_limit() {
        let png = big_png(3000, 2000);
        let (_dir, source) = fixture("big.png", &png);
        let work = tempdir().unwrap();
        let prepared = prepare_for_send(&source, SendMode::Compress, &work.0, NEVER, &|_| {}).unwrap();
        assert_private_send_file(&prepared, &work.0, "jpg");
        assert_eq!(prepared.mime, "image/jpeg");
        let out = std::fs::read(&prepared.path).unwrap();
        let (format, width, height) = media_authoring::sniff_image(&out).unwrap();
        assert_eq!((format, width, height), (Format::Jpeg, 2560, 1707));
        assert!(!contains(&out, b"secret person"));
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn a_png_is_compressed_to_the_standard_picture_size() {
        use crate::send_prep::{PictureSize, Quality};
        let (_dir, source) = fixture("big.png", &big_png(3000, 2000));
        let work = tempdir().unwrap();
        let quality = Quality { picture: PictureSize::Standard, ..Quality::default() };
        let prepared = prepare_for_send_with(&source, SendMode::Compress, &work.0, NEVER, &|_| {}, quality).unwrap();
        assert_private_send_file(&prepared, &work.0, "jpg");
        let out = std::fs::read(&prepared.path).unwrap();
        let (format, width, height) = media_authoring::sniff_image(&out).unwrap();
        assert_eq!((format, width, height), (Format::Jpeg, 1280, 853));
    }

    #[test]
    #[ignore = "requires the built helper and real bubblewrap namespaces"]
    fn id3_tags_and_cover_art_are_removed_from_an_mp3() {
        let syncsafe = |n: usize| [(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f];
        let mut apic = b"APIC".to_vec();
        let picture = [b"image/jpeg\0\x03\0\xff\xd8\xff\xe0".as_slice(), &[0xab; 300]].concat();
        apic.extend_from_slice(&syncsafe(picture.len()));
        apic.extend_from_slice(&[0, 0]);
        apic.extend_from_slice(&picture);
        let mut artist = b"TPE1".to_vec();
        artist.extend_from_slice(&syncsafe(7));
        artist.extend_from_slice(&[0, 0, 3]);
        artist.extend_from_slice(b"Secret");
        let body = [artist, apic].concat();
        let mut mp3 = b"ID3\x04\x00\x00".to_vec();
        mp3.extend_from_slice(&syncsafe(body.len()));
        mp3.extend_from_slice(&body);
        let mut frames = Vec::new();
        for _ in 0..4 {
            frames.extend_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
            frames.extend_from_slice(&[0x55; 413]);
        }
        mp3.extend_from_slice(&frames);
        let (_dir, source) = fixture("song.mp3", &mp3);
        let work = tempdir().unwrap();
        let prepared = prepare_for_send(&source, SendMode::Strip, &work.0, NEVER, &|_| {}).unwrap();
        assert_private_send_file(&prepared, &work.0, "mp3");
        assert_eq!(prepared.mime, "audio/mpeg");
        assert_eq!(std::fs::read(&prepared.path).unwrap(), frames, "only the audio frames remain");
    }

    #[test]
    #[ignore = "requires the built helper and real bubblewrap namespaces"]
    fn a_broken_video_fails_and_never_passes_the_original_through() {
        let mut mp4 = 20u32.to_be_bytes().to_vec();
        mp4.extend_from_slice(b"ftypisom\0\0\0\0isom");
        mp4.extend_from_slice(&16u32.to_be_bytes());
        mp4.extend_from_slice(b"mdat");
        mp4.extend_from_slice(&[0; 8]);
        let (_dir, source) = fixture("clip.mp4", &mp4);
        let work = tempdir().unwrap();
        let result = prepare_for_send(&source, SendMode::Strip, &work.0, NEVER, &|_| {});
        assert_eq!(result.unwrap_err(), "Couldn't remove metadata from this file");
        assert_eq!(std::fs::read_dir(&work.0).unwrap().count(), 0, "nothing was left behind");
    }

    #[test]
    #[ignore = "requires the built helper and real bubblewrap namespaces"]
    fn files_that_are_not_media_are_refused_and_cancel_stops_the_helper() {
        let (_dir, text) = fixture("notes.txt", b"hello, not media");
        let work = tempdir().unwrap();
        assert_eq!(
            prepare_for_send(&text, SendMode::Compress, &work.0, NEVER, &|_| {}).unwrap_err(),
            "This file couldn't be compressed"
        );
        let (_dir, photo) = fixture("photo.jpg", &jpeg_with_gps());
        assert_eq!(prepare_for_send(&photo, SendMode::Strip, &work.0, &|| true, &|_| {}).unwrap_err(), "Cancelled");
        assert_eq!(std::fs::read_dir(&work.0).unwrap().count(), 0);
    }

    // Video and audio: fixtures are made here with GStreamer in the test process, then sent
    // through the real helper in bubblewrap, and its output is demuxed here again.
    use gst::prelude::*;
    use gstreamer as gst;
    use std::sync::{Arc, Mutex};

    /// GStreamer in this process, when every element a test needs exists; otherwise the test is
    /// skipped with a note.
    fn gst_with(elements: &[&str]) -> bool {
        if gst::init().is_err() {
            eprintln!("skipped: GStreamer is not available");
            return false;
        }
        let missing: Vec<_> = elements.iter().filter(|name| gst::ElementFactory::find(name).is_none()).collect();
        if !missing.is_empty() {
            eprintln!("skipped: missing GStreamer elements {missing:?}");
        }
        missing.is_empty()
    }

    /// The AAC encoder the fixtures use, as the helper chooses it.
    fn aac_encoder() -> Option<&'static str> {
        ["fdkaacenc", "avenc_aac"].into_iter().find(|name| gst::ElementFactory::find(name).is_some())
    }

    /// Run a fixture pipeline to its end.
    fn render(description: &str) {
        let pipeline = gst::parse::launch(description).unwrap().downcast::<gst::Pipeline>().unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let message = pipeline
            .bus()
            .unwrap()
            .timed_pop_filtered(gst::ClockTime::from_seconds(120), &[gst::MessageType::Eos, gst::MessageType::Error]);
        pipeline.set_state(gst::State::Null).unwrap();
        assert!(matches!(&message, Some(m) if m.type_() == gst::MessageType::Eos), "{description}: {message:?}");
    }

    /// What a demuxer finds in a file: every stream's caps name (video ones with their size), the
    /// image-orientation tag if any, and the duration.
    #[derive(Debug, Default)]
    struct Demuxed {
        video: Vec<(String, i32, i32)>,
        audio: Vec<String>,
        other: Vec<String>,
        orientation: Option<String>,
        duration_ms: u64,
    }

    fn demux(path: &Path, demuxer: &str) -> Demuxed {
        let pipeline = gst::Pipeline::new();
        let source = gst::ElementFactory::make("filesrc").property("location", path.to_str().unwrap()).build().unwrap();
        let demux = gst::ElementFactory::make(demuxer).build().unwrap();
        pipeline.add_many([&source, &demux]).unwrap();
        source.link(&demux).unwrap();
        let seen: Arc<Mutex<Demuxed>> = Arc::default();
        let (found, weak) = (seen.clone(), pipeline.downgrade());
        demux.connect_pad_added(move |_, pad| {
            let caps = pad.current_caps().unwrap();
            let structure = caps.structure(0).unwrap();
            let name = structure.name().to_string();
            {
                let mut seen = found.lock().unwrap();
                if name.starts_with("video/") {
                    let side = |field| structure.get::<i32>(field).unwrap_or(0);
                    seen.video.push((name, side("width"), side("height")));
                } else if name.starts_with("audio/") {
                    seen.audio.push(name);
                } else {
                    seen.other.push(name);
                }
            }
            let tags = found.clone();
            pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
                if let Some(gst::PadProbeData::Event(event)) = &info.data {
                    if let gst::EventView::Tag(tag) = event.view() {
                        if let Some(value) = tag.tag().get::<gst::tags::ImageOrientation>() {
                            tags.lock().unwrap().orientation = Some(value.get().to_owned());
                        }
                    }
                }
                gst::PadProbeReturn::Ok
            });
            let pipeline = weak.upgrade().unwrap();
            let sink = gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build().unwrap();
            pipeline.add(&sink).unwrap();
            sink.sync_state_with_parent().unwrap();
            pad.link(&sink.static_pad("sink").unwrap()).unwrap();
        });
        pipeline.set_state(gst::State::Playing).unwrap();
        let message = pipeline
            .bus()
            .unwrap()
            .timed_pop_filtered(gst::ClockTime::from_seconds(60), &[gst::MessageType::Eos, gst::MessageType::Error]);
        assert!(matches!(&message, Some(m) if m.type_() == gst::MessageType::Eos), "{message:?}");
        let duration = pipeline.query_duration::<gst::ClockTime>().map(|d| d.mseconds()).unwrap_or(0);
        pipeline.set_state(gst::State::Null).unwrap();
        let mut seen = std::mem::take(&mut *seen.lock().unwrap());
        seen.duration_ms = duration;
        seen
    }

    /// `moov` before `mdat`: the file can start playing before it is fully downloaded.
    fn moov_first(bytes: &[u8]) -> bool {
        let at = |needle: &[u8]| bytes.windows(4).position(|w| w == needle);
        matches!((at(b"moov"), at(b"mdat")), (Some(moov), Some(mdat)) if moov < mdat)
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn an_mp4_is_remuxed_without_tags_and_compressed_upright() {
        if !gst_with(&["videotestsrc", "x264enc", "taginject", "mp4mux", "qtdemux", "audiotestsrc"]) {
            return;
        }
        let Some(aac) = aac_encoder() else { return eprintln!("skipped: no AAC encoder") };
        let work = tempdir().unwrap();
        let source = work.0.join("clip.mp4");
        // Noise at a high bitrate, so the compressed copy is smaller and is kept.
        render(&format!(
            "videotestsrc pattern=snow num-buffers=60 ! video/x-raw,format=I420,width=640,height=360,framerate=30/1 \
             ! x264enc speed-preset=ultrafast bitrate=8000 \
             ! taginject tags=\"geo-location-latitude=48.85,geo-location-longitude=2.35,title=Secret,image-orientation=rotate-90\" \
             ! mp4mux name=m ! filesink location={} \
             audiotestsrc num-buffers=86 ! audioconvert ! {aac} ! m.",
            source.display()
        ));
        let original = std::fs::read(&source).unwrap();
        assert!(contains(&original, b"Secret"), "the fixture carries a title");
        assert_eq!(demux(&source, "qtdemux").orientation.as_deref(), Some("rotate-90"));
        let out_dir = tempdir().unwrap();

        let stripped = prepare_for_send(&source, SendMode::Strip, &out_dir.0, NEVER, &|_| {}).unwrap();
        assert_eq!((stripped.extension, stripped.mime), ("mp4", "video/mp4"));
        let bytes = std::fs::read(&stripped.path).unwrap();
        for needle in [&b"Secret"[..], b"\xa9xyz", b"+48.85"] {
            assert!(!contains(&bytes, needle), "{:?} left", String::from_utf8_lossy(needle));
        }
        let found = demux(&stripped.path, "qtdemux");
        assert_eq!(found.video, [("video/x-h264".to_owned(), 640, 360)], "the H.264 track is copied");
        assert_eq!(found.audio, ["audio/mpeg"]);
        assert_eq!(found.orientation.as_deref(), Some("rotate-90"), "rotation survives");
        assert!(moov_first(&bytes));
        std::fs::remove_file(&stripped.path).unwrap();

        let seen = std::cell::RefCell::new(Vec::new());
        let compressed =
            prepare_for_send(&source, SendMode::Compress, &out_dir.0, NEVER, &|p| seen.borrow_mut().push(p)).unwrap();
        assert_private_send_file(&compressed, &out_dir.0, "mp4");
        assert_eq!(compressed.mime, "video/mp4");
        let bytes = std::fs::read(&compressed.path).unwrap();
        assert!(bytes.len() < original.len());
        assert!(!contains(&bytes, b"Secret") && !contains(&bytes, b"+48.85"));
        assert!(moov_first(&bytes), "faststart");
        let found = demux(&compressed.path, "qtdemux");
        assert_eq!(found.video, [("video/x-h264".to_owned(), 360, 640)], "turned upright in the pixels");
        assert_eq!(found.audio, ["audio/mpeg"]);
        assert!(matches!(found.orientation.as_deref(), None | Some("rotate-0")), "{:?}", found.orientation);
        assert!(found.duration_ms.abs_diff(2000) <= 500, "{} ms", found.duration_ms);
        assert_eq!(seen.borrow().last(), Some(&1000));
        assert_eq!(std::fs::read(&source).unwrap(), original, "the original is untouched");
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn a_webm_is_remuxed_as_webm_without_its_title() {
        if !gst_with(&["videotestsrc", "vp8enc", "opusenc", "taginject", "webmmux", "matroskademux", "audiotestsrc"]) {
            return;
        }
        let work = tempdir().unwrap();
        let source = work.0.join("clip.webm");
        render(&format!(
            "videotestsrc num-buffers=30 ! video/x-raw,width=320,height=240,framerate=30/1 ! vp8enc deadline=1 \
             ! taginject tags=\"title=Secret\" ! webmmux name=m ! filesink location={} \
             audiotestsrc num-buffers=50 ! audioconvert ! audioresample ! opusenc ! m.",
            source.display()
        ));
        assert!(contains(&std::fs::read(&source).unwrap(), b"Secret"), "the fixture carries a title");
        let out_dir = tempdir().unwrap();
        let stripped = prepare_for_send(&source, SendMode::Strip, &out_dir.0, NEVER, &|_| {}).unwrap();
        assert_private_send_file(&stripped, &out_dir.0, "webm");
        assert_eq!(stripped.mime, "video/webm");
        assert!(!contains(&std::fs::read(&stripped.path).unwrap(), b"Secret"));
        let found = demux(&stripped.path, "matroskademux");
        assert_eq!(found.video, [("video/x-vp8".to_owned(), 320, 240)]);
        assert_eq!(found.audio, ["audio/x-opus"]);
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn a_1080p_video_without_audio_is_compressed_to_720p() {
        if !gst_with(&["videotestsrc", "x264enc", "mp4mux", "qtdemux"]) {
            return;
        }
        let work = tempdir().unwrap();
        let source = work.0.join("big.mp4");
        render(&format!(
            "videotestsrc pattern=snow num-buffers=90 ! video/x-raw,format=I420,width=1920,height=1080,framerate=30/1 \
             ! x264enc speed-preset=ultrafast bitrate=12000 ! mp4mux ! filesink location={}",
            source.display()
        ));
        let out_dir = tempdir().unwrap();
        let compressed = prepare_for_send(&source, SendMode::Compress, &out_dir.0, NEVER, &|_| {}).unwrap();
        assert_private_send_file(&compressed, &out_dir.0, "mp4");
        let found = demux(&compressed.path, "qtdemux");
        assert_eq!(found.video, [("video/x-h264".to_owned(), 1280, 720)]);
        assert!(found.audio.is_empty() && found.other.is_empty());
        assert!(found.duration_ms.abs_diff(3000) <= 500, "{} ms", found.duration_ms);
        std::fs::remove_file(&compressed.path).unwrap();

        use crate::send_prep::{Quality, VideoQuality};
        for (video, size) in [(VideoQuality::P480, (854, 480)), (VideoQuality::P1080, (1920, 1080))] {
            let quality = Quality { video, ..Quality::default() };
            let compressed =
                prepare_for_send_with(&source, SendMode::Compress, &out_dir.0, NEVER, &|_| {}, quality).unwrap();
            assert_private_send_file(&compressed, &out_dir.0, "mp4");
            let found = demux(&compressed.path, "qtdemux");
            assert_eq!(found.video, [("video/x-h264".to_owned(), size.0, size.1)], "{video:?}");
            std::fs::remove_file(&compressed.path).unwrap();
        }

        // The bitrate follows the source: dropping 90 % gives a smaller file than dropping 10 %.
        let mut sizes = Vec::new();
        for video_reduction in [90, 10] {
            let quality = Quality { video: VideoQuality::P1080, video_reduction, ..Quality::default() };
            let compressed =
                prepare_for_send_with(&source, SendMode::Compress, &out_dir.0, NEVER, &|_| {}, quality).unwrap();
            assert_private_send_file(&compressed, &out_dir.0, "mp4");
            let found = demux(&compressed.path, "qtdemux");
            assert_eq!(found.video, [("video/x-h264".to_owned(), 1920, 1080)], "{video_reduction} %");
            sizes.push(std::fs::metadata(&compressed.path).unwrap().len());
            std::fs::remove_file(&compressed.path).unwrap();
        }
        assert!(sizes[0] < sizes[1], "90 % reduction {} bytes, 10 % reduction {} bytes", sizes[0], sizes[1]);

        // A reduction outside 10..=90 or off the 5 % steps is refused before the helper starts.
        for video_reduction in [0, 5, 12, 95] {
            let quality = Quality { video_reduction, ..Quality::default() };
            assert_eq!(
                prepare_for_send_with(&source, SendMode::Compress, &out_dir.0, NEVER, &|_| {}, quality).unwrap_err(),
                "This file couldn't be compressed",
                "{video_reduction} %"
            );
        }
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn an_m4a_is_remuxed_and_compressed_without_its_tags() {
        if !gst_with(&["audiotestsrc", "taginject", "mp4mux", "qtdemux"]) {
            return;
        }
        let Some(aac) = aac_encoder() else { return eprintln!("skipped: no AAC encoder") };
        let work = tempdir().unwrap();
        let source = work.0.join("song.m4a");
        // Embedded cover art needs an image tag, which taginject cannot write; title and artist only.
        render(&format!(
            "audiotestsrc wave=white-noise num-buffers=130 ! audio/x-raw,channels=2 ! audioconvert \
             ! {aac} bitrate=320000 ! taginject tags=\"title=Secret,artist=Somebody\" ! mp4mux ! filesink location={}",
            source.display()
        ));
        // mp4mux writes an `mp42` brand; an iTunes-style audio file says `M4A `.
        let mut original = std::fs::read(&source).unwrap();
        original[8..12].copy_from_slice(b"M4A ");
        std::fs::write(&source, &original).unwrap();
        assert!(contains(&original, b"Secret") && contains(&original, b"Somebody"));
        let out_dir = tempdir().unwrap();
        for mode in [SendMode::Strip, SendMode::Compress] {
            let prepared = prepare_for_send(&source, mode, &out_dir.0, NEVER, &|_| {}).unwrap();
            assert_private_send_file(&prepared, &out_dir.0, "m4a");
            assert_eq!(prepared.mime, "audio/mp4");
            let bytes = std::fs::read(&prepared.path).unwrap();
            assert!(!contains(&bytes, b"Secret") && !contains(&bytes, b"Somebody"), "{mode:?}");
            let found = demux(&prepared.path, "qtdemux");
            assert_eq!(found.audio, ["audio/mpeg"], "{mode:?}");
            assert!(found.video.is_empty() && found.other.is_empty());
            assert!(found.duration_ms.abs_diff(3018) <= 500, "{mode:?}: {} ms", found.duration_ms);
            if mode == SendMode::Compress {
                assert!(bytes.len() < original.len());
            }
            std::fs::remove_file(&prepared.path).unwrap();
        }
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn a_remux_drops_a_subtitle_track() {
        if !gst_with(&["videotestsrc", "x264enc", "subparse", "mp4mux", "qtdemux"]) {
            return;
        }
        let work = tempdir().unwrap();
        let (subtitles, source) = (work.0.join("text.srt"), work.0.join("clip.mp4"));
        std::fs::write(&subtitles, "1\n00:00:00,000 --> 00:00:01,500\nSecret subtitle text\n\n").unwrap();
        render(&format!(
            "videotestsrc num-buffers=60 ! video/x-raw,format=I420,width=320,height=240,framerate=30/1 ! x264enc \
             ! mp4mux name=m ! filesink location={} \
             filesrc location={} ! subparse ! text/x-raw,format=utf8 ! m.subtitle_0",
            source.display(),
            subtitles.display()
        ));
        assert!(contains(&std::fs::read(&source).unwrap(), b"Secret subtitle"));
        assert_eq!(demux(&source, "qtdemux").other.len(), 1, "the fixture has a subtitle track");
        let out_dir = tempdir().unwrap();
        let stripped = prepare_for_send(&source, SendMode::Strip, &out_dir.0, NEVER, &|_| {}).unwrap();
        assert!(!contains(&std::fs::read(&stripped.path).unwrap(), b"Secret subtitle"));
        let found = demux(&stripped.path, "qtdemux");
        assert_eq!(found.video, [("video/x-h264".to_owned(), 320, 240)]);
        assert!(found.other.is_empty() && found.audio.is_empty());
    }
}
