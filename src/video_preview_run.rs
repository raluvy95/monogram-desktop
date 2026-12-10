#![allow(dead_code)]
//! Playing a video that is still downloading, through the confined `monogram-video-preview` helper.
//!
//! The main process never demuxes or decodes video. It starts the helper in bubblewrap with the
//! `.part` file bind-mounted read-only (a live view of the growing file), tells it on stdin which
//! byte ranges have arrived, and reads framed records from its stdout. Every record is checked by
//! `video_records::Reader` against the header and the limits; anything else ends the stream.
//!
//! The helper is started on the long-lived spawner thread: it outlives the call that starts it,
//! and `--die-with-parent` counts the starting *thread* as its parent (`docs/SANDBOXED_HELPERS.md`).
use crate::{
    confined::{self, Input},
    video_records::{self, Reader, Record},
};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout},
};

const HELPER: &str = "monogram-video-preview";
const HELPER_VARIABLE: &str = "MONOGRAM_VIDEO_PREVIEW_HELPER";
/// The furthest a playback may start, as the helper would read it (a day).
const MAX_START_MS: u64 = 24 * 60 * 60 * 1000;

/// Plugin files every video preview needs, whatever the codecs.
const BASE_PLUGINS: &[&str] = &[
    "libgstcoreelements.so",
    "libgstapp.so",
    // `videoconvert` and `videoscale`: one plugin since GStreamer 1.22, two before.
    "libgstvideoconvertscale.so",
    "libgstvideoconvert.so",
    "libgstvideoscale.so",
    // `videoflip`, for the orientation tag.
    "libgstvideofilter.so",
    "libgstaudioconvert.so",
    "libgstaudioresample.so",
];
/// Parsers and decoders for H.264, HEVC, VP8, VP9, AV1, AAC, Opus and Vorbis.
const CODEC_PLUGINS: &[&str] = &[
    // h264parse, h265parse, av1parse
    "libgstvideoparsersbad.so",
    // aacparse
    "libgstaudioparsers.so",
    "libgstvpx.so",
    "libgstdav1d.so",
    "libgstfaad.so",
    "libgstopus.so",
    "libgstvorbis.so",
];
/// FFmpeg: the only HEVC decoder most systems have, and the preferred H.264 decoder. Mounted when
/// the system has it; nothing is bundled.
const FFMPEG: &str = "libgstlibav.so";
/// Used only when the preferred decoder for their codec is not installed.
const OPENH264: &str = "libgstopenh264.so";
const AOM: &str = "libgstaom.so";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Mp4,
    Matroska,
}
impl Container {
    fn arg(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Matroska => "matroska",
        }
    }
    fn demuxer_plugin(self) -> &'static str {
        match self {
            Self::Mp4 => "libgstisomp4.so",
            Self::Matroska => "libgstmatroska.so",
        }
    }
}

/// The container, from the first bytes of the file: ISO BMFF (MP4, MOV) or EBML (Matroska, WebM).
pub fn container(head: &[u8]) -> Option<Container> {
    if head.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        return Some(Container::Matroska);
    }
    let kind = head.get(4..8)?;
    [b"ftyp", b"moov", b"mdat", b"free", b"wide"].iter().any(|k| kind == *k).then_some(Container::Mp4)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// The helper or bubblewrap is not installed.
    Unavailable,
    /// The helper could not be started.
    Spawn,
    /// The helper could not decode the file (or stalled).
    Failed,
    /// A codec or track layout the helper does not play.
    Unsupported,
    /// The source is larger than 4096x4096.
    TooLarge,
    /// A GStreamer plugin this file needs is not installed.
    MissingDecoder(&'static str),
    /// The helper was built from different code than the app (an old `target/` after a checkout).
    HelperOutOfDate,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => f.write_str("Video preview is unavailable"),
            Self::Spawn => f.write_str("The video helper could not be started"),
            Self::Failed => f.write_str("This video could not be played"),
            Self::Unsupported => f.write_str("This video format can't be played while downloading"),
            Self::TooLarge => f.write_str("This video is too large to play while downloading"),
            Self::MissingDecoder(needs) => write!(f, "Can't play this: it needs {needs}, which is not installed"),
            Self::HelperOutOfDate => f.write_str("The video helper is out of date. Rebuild it with `cargo build --bins`"),
        }
    }
}
impl std::error::Error for Error {}

fn have_plugin(dirs: &[PathBuf], name: &str) -> bool {
    dirs.iter().any(|dir| dir.join(name).is_file())
}

/// The plugin files mounted for `container`: its demuxer, the base elements, and the decoders for
/// the supported codecs. Fallback decoders only when the preferred one is missing.
fn plugin_names(container: Container, dirs: &[PathBuf]) -> Vec<&'static str> {
    let mut names = vec![container.demuxer_plugin()];
    names.extend_from_slice(BASE_PLUGINS);
    names.extend_from_slice(CODEC_PLUGINS);
    let ffmpeg = have_plugin(dirs, FFMPEG);
    if ffmpeg {
        names.push(FFMPEG);
    } else {
        names.push(OPENH264);
    }
    if !have_plugin(dirs, "libgstdav1d.so") {
        names.push(AOM);
    }
    names
}

/// What is missing for this container before anything is started: its demuxer, or every video
/// decoder. A missing decoder for one codec is reported by the helper (exit code 8).
fn missing_decoder(container: Container, dirs: &[PathBuf]) -> Option<&'static str> {
    if !have_plugin(dirs, container.demuxer_plugin()) {
        return Some(match container {
            Container::Mp4 => "the GStreamer isomp4 plugin (gst-plugins-good)",
            Container::Matroska => "the GStreamer matroska plugin (gst-plugins-good)",
        });
    }
    let any_video = [FFMPEG, OPENH264, "libgstvpx.so", "libgstdav1d.so", AOM].iter().any(|name| have_plugin(dirs, name));
    (!any_video).then_some("a GStreamer video decoder (FFmpeg, vpx or dav1d)")
}
/// What the helper means by exit code 8.
const SOME_DECODER: &str = "a GStreamer video or audio decoder";

/// This app's build, in the form the helper prints for `build`.
fn own_build() -> String {
    env!("CARGO_PKG_VERSION").to_owned() + option_env!("MONOGRAM_GIT_COMMIT").unwrap_or("") + option_env!("MONOGRAM_GIT_DIRTY").unwrap_or("")
}
/// Ask the helper which build it is (it prints one line and touches nothing) and compare.
fn helper_is_out_of_date() -> bool {
    confined::helper(HELPER, HELPER_VARIABLE).is_some_and(|helper| build_differs(&helper))
}
fn build_differs(helper: &Path) -> bool {
    std::process::Command::new(helper)
        .arg("build")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .is_some_and(|output| output.stdout.trim_ascii() != own_build().as_bytes())
}

fn spawn(part: &Path, container: Container, start_ms: u64) -> Result<Child, Error> {
    let (Some(helper), Some(bwrap)) = (confined::helper(HELPER, HELPER_VARIABLE), confined::bwrap()) else {
        return Err(Error::Unavailable);
    };
    let dirs = confined::plugin_dirs();
    if let Some(needs) = missing_decoder(container, &dirs) {
        return Err(Error::MissingDecoder(needs));
    }
    let plugins = confined::plugin_files(&plugin_names(container, &dirs), &dirs);
    let start = start_ms.to_string();
    let args = ["play", container.arg(), start.as_str()];
    confined::sandbox_command(&bwrap, &helper, Input::Path(part), None, &plugins, &args).spawn().map_err(|_| Error::Spawn)
}

/// A running helper decoding one `.part` file. Dropping it stops the helper.
pub struct VideoPreview {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    reader: Reader<ChildStdout>,
}

/// The control half of a [`VideoPreview`], so one thread can announce ranges while another is
/// blocked in [`VideoPreview::next`]. Dropping it closes stdin, which ends the helper.
pub struct Control(ChildStdin);

impl Control {
    pub fn have(&mut self, start: u64, end: u64) -> std::io::Result<()> {
        writeln!(self.0, "have {start} {end}")?;
        self.0.flush()
    }
    pub fn done(&mut self) -> std::io::Result<()> {
        self.0.write_all(b"done\n")?;
        self.0.flush()
    }
    pub fn abort(&mut self) {
        let _ = self.0.write_all(b"abort\n");
        let _ = self.0.flush();
    }
}

impl VideoPreview {
    /// Takes the control half. Afterwards `have` and `done` on the preview fail with BrokenPipe.
    pub fn control(&mut self) -> Option<Control> {
        self.stdin.take().map(Control)
    }
    /// Starts the helper on the spawner thread with `part` bind-mounted read-only.
    pub fn start(part: &Path, container: Container, start_ms: u64) -> Result<Self, Error> {
        if start_ms > MAX_START_MS {
            return Err(Error::Failed);
        }
        let part = part.to_path_buf();
        let spawned = crate::audio_preview_run::on_the_spawner_thread(move || Ok(spawn(&part, container, start_ms)));
        let mut child = spawned.map_err(|_| Error::Spawn)??;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Spawn);
        };
        Ok(Self { child: Some(child), stdin: Some(stdin), reader: Reader::new(stdout) })
    }

    fn send(&mut self, line: &str) -> std::io::Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| std::io::Error::from(std::io::ErrorKind::BrokenPipe))?;
        stdin.write_all(line.as_bytes())?;
        stdin.flush()
    }

    /// The plaintext bytes `[start, end)` are now in the file.
    pub fn have(&mut self, start: u64, end: u64) -> std::io::Result<()> {
        self.send(&format!("have {start} {end}\n"))
    }

    /// The file is complete.
    pub fn done(&mut self) -> std::io::Result<()> {
        self.send("done\n")
    }

    /// Tells the helper to stop, kills it and reaps it.
    pub fn abort(&mut self) {
        let _ = self.send("abort\n");
        self.stdin = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// The next record, `Ok(None)` when the helper has finished its output.
    pub fn next(&mut self) -> Result<Option<Record>, video_records::Error> {
        self.reader.next()
    }

    /// The header, once it has been read.
    pub fn header(&self) -> Option<video_records::Header> {
        self.reader.header()
    }

    /// After the output has ended: wait for the helper and say why it stopped, if it failed.
    pub fn finish(&mut self) -> Result<(), Error> {
        self.stdin = None;
        let mut child = self.child.take().ok_or(Error::Failed)?;
        let status = child.wait().map_err(|_| Error::Failed)?;
        match status.code() {
            Some(0) => Ok(()),
            // A helper from other code may ask for plugins this app does not provide; say so.
            Some(8) if helper_is_out_of_date() => Err(Error::HelperOutOfDate),
            Some(8) => Err(Error::MissingDecoder(SOME_DECODER)),
            Some(7) => Err(Error::Unsupported),
            Some(6) => Err(Error::TooLarge),
            _ => Err(Error::Failed),
        }
    }

    /// The helper's process id (bubblewrap's), while it runs.
    pub fn id(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }
}

impl Drop for VideoPreview {
    fn drop(&mut self) {
        self.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        time::{Duration, Instant},
    };

    #[test]
    fn video_preview_container_is_recognised_from_the_first_bytes() {
        assert_eq!(container(b"\0\0\0\x20ftypisom"), Some(Container::Mp4));
        assert_eq!(container(b"\0\0\0\x08free\0\0\0\x10mdat"), Some(Container::Mp4));
        for kind in [b"moov", b"mdat", b"wide"] {
            let mut head = vec![0, 0, 0, 8];
            head.extend_from_slice(kind);
            assert_eq!(container(&head), Some(Container::Mp4));
        }
        assert_eq!(container(&[0x1a, 0x45, 0xdf, 0xa3, 0x9f]), Some(Container::Matroska));
        for other in [&b""[..], b"\0\0\0", b"\0\0\0\x20ftu", b"RIFF\0\0\0\0AVI ", b"OggS\0\x02", b"\x1a\x45\xdf"] {
            assert_eq!(container(other), None, "{other:?}");
        }
    }

    #[test]
    fn video_preview_mounts_only_the_container_it_plays_and_ffmpeg_only_when_installed() {
        let root = std::env::temp_dir().join(format!("video-plugins-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let dirs = [root.clone()];
        let mp4 = plugin_names(Container::Mp4, &dirs);
        assert!(mp4.contains(&"libgstisomp4.so") && !mp4.contains(&"libgstmatroska.so"));
        let mkv = plugin_names(Container::Matroska, &dirs);
        assert!(mkv.contains(&"libgstmatroska.so") && !mkv.contains(&"libgstisomp4.so"));
        assert!(!mp4.contains(&FFMPEG) && mp4.contains(&OPENH264) && mp4.contains(&AOM), "fallbacks without FFmpeg and dav1d");
        assert_eq!(missing_decoder(Container::Mp4, &dirs).map(|hint| hint.contains("isomp4")), Some(true));
        std::fs::write(root.join("libgstisomp4.so"), b"x").unwrap();
        assert!(missing_decoder(Container::Mp4, &dirs).is_some_and(|hint| hint.contains("video decoder")));
        std::fs::write(root.join(FFMPEG), b"x").unwrap();
        std::fs::write(root.join("libgstdav1d.so"), b"x").unwrap();
        assert_eq!(missing_decoder(Container::Mp4, &dirs), None);
        let mp4 = plugin_names(Container::Mp4, &dirs);
        assert!(mp4.contains(&FFMPEG) && !mp4.contains(&OPENH264) && !mp4.contains(&AOM));
        assert!(!mp4.iter().any(|name| name.contains("decodebin") || name.contains("playback") || name.contains("typefind")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    // ---- the real helper, in the real sandbox: build it first with `cargo build --bins` ----

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap()
    }

    /// A temporary `.part` file, removed on drop.
    struct Part(PathBuf);
    impl Part {
        fn new(bytes: &[u8]) -> Self {
            let path = std::env::temp_dir().join(format!("video-preview-{}.part", uuid::Uuid::new_v4()));
            std::fs::write(&path, bytes).unwrap();
            Self(path)
        }
    }
    impl Drop for Part {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// Kill the helper if the test runs past `limit`, so a hang fails instead of blocking.
    fn deadline(preview: &VideoPreview, limit: Duration) -> Arc<AtomicBool> {
        let finished = Arc::new(AtomicBool::new(false));
        let pid = preview.id().unwrap() as libc::pid_t;
        let flag = finished.clone();
        std::thread::spawn(move || {
            let started = Instant::now();
            while started.elapsed() < limit {
                if flag.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if !flag.load(Ordering::SeqCst) {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        });
        finished
    }

    #[derive(Default, Debug)]
    struct Seen {
        header: Option<video_records::Header>,
        video: usize,
        audio: usize,
        first_kind: Option<u8>,
        last_video_pts: u64,
    }
    fn count(seen: &mut Seen, record: &Record) {
        let kind = match record {
            Record::Header(header) => {
                seen.header = Some(*header);
                b'H'
            }
            Record::Video { pts_ns, frame } => {
                let header = seen.header.unwrap();
                assert_eq!(frame.len() as u64, u64::from(header.width) * u64::from(header.height) * 3 / 2);
                seen.video += 1;
                seen.last_video_pts = *pts_ns;
                b'V'
            }
            Record::Audio { .. } => {
                seen.audio += 1;
                b'A'
            }
            Record::Playable { .. } => b'P',
            Record::Waiting { .. } => b'W',
        };
        seen.first_kind.get_or_insert(kind);
    }

    /// Play `bytes` with every byte announced and `done`, to the end.
    fn play_whole(bytes: &[u8], container: Container) -> (Seen, Result<(), Error>) {
        let part = Part::new(bytes);
        let mut preview = VideoPreview::start(&part.0, container, 0).expect("the helper starts");
        preview.have(0, bytes.len() as u64).unwrap();
        preview.done().unwrap();
        let finished = deadline(&preview, Duration::from_secs(30));
        let mut seen = Seen::default();
        while let Some(record) = preview.next().expect("well-formed records") {
            count(&mut seen, &record);
        }
        let result = preview.finish();
        finished.store(true, Ordering::SeqCst);
        (seen, result)
    }

    #[test]
    #[ignore = "requires the built helper (cargo build --bins)"]
    fn video_preview_selftest_passes_in_the_sandbox() {
        let (helper, bwrap) = (confined::helper(HELPER, HELPER_VARIABLE).expect("built helper"), confined::bwrap().expect("bubblewrap"));
        let part = Part::new(b"x");
        let output = confined::sandbox_command(&bwrap, &helper, Input::Path(&part.0), None, &[], &["selftest"]).output().unwrap();
        let report = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "the filter let something through:\n{report}");
        for call in ["socket", "execve", "mount"] {
            assert!(report.contains(&format!("{call}: refused")), "{call} must be refused:\n{report}");
        }
        assert!(report.contains("ordinary calls and threads: work"), "{report}");
        assert!(!build_differs(&helper), "the helper is built from this code");
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn video_preview_plays_an_mp4_with_aac_to_the_end() {
        let bytes = fixture("video-with-aac.mp4");
        let (seen, result) = play_whole(&bytes, Container::Mp4);
        assert_eq!(result, Ok(()), "{seen:?}");
        assert_eq!(seen.first_kind, Some(b'H'), "the header comes first");
        let header = seen.header.unwrap();
        assert_eq!((header.width, header.height, header.has_audio), (160, 120, true));
        assert!(header.duration_ms.abs_diff(2027) <= 50, "{header:?}");
        assert!(seen.video >= 30 && seen.audio >= 1, "{seen:?}");
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn video_preview_plays_a_webm_with_opus() {
        let bytes = fixture("video-with-audio.webm");
        let (seen, result) = play_whole(&bytes, Container::Matroska);
        assert_eq!(result, Ok(()), "{seen:?}");
        assert_eq!(seen.first_kind, Some(b'H'));
        let header = seen.header.unwrap();
        assert_eq!((header.width, header.height, header.has_audio), (160, 120, true));
        assert!(seen.video >= 20 && seen.audio >= 1, "{seen:?}");
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn video_preview_starts_at_the_requested_position() {
        let bytes = fixture("video-with-aac.mp4");
        let part = Part::new(&bytes);
        let mut preview = VideoPreview::start(&part.0, Container::Mp4, 1000).unwrap();
        preview.have(0, bytes.len() as u64).unwrap();
        preview.done().unwrap();
        let finished = deadline(&preview, Duration::from_secs(30));
        let mut first_video = None;
        let mut seen = Seen::default();
        while let Some(record) = preview.next().unwrap() {
            if let Record::Video { pts_ns, .. } = &record {
                first_video.get_or_insert(*pts_ns);
            }
            count(&mut seen, &record);
        }
        finished.store(true, Ordering::SeqCst);
        assert_eq!(preview.finish(), Ok(()));
        let first = first_video.expect("frames after the seek");
        assert!((950_000_000..=1_100_000_000).contains(&first), "stream time of the first frame: {first}");
        assert!(seen.video < 45, "about one second of frames, not two: {seen:?}");
    }

    /// The file grows in three steps; frames come before the download is complete, and the stream
    /// ends once `done` is sent.
    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn video_preview_plays_a_file_while_it_grows() {
        let bytes = fixture("video-with-aac.mp4");
        let part = Part::new(&[]);
        let mut preview = VideoPreview::start(&part.0, Container::Mp4, 0).unwrap();
        let mut stdin = preview.stdin.take().unwrap();
        let finished = deadline(&preview, Duration::from_secs(30));
        let done_sent = Arc::new(AtomicBool::new(false));
        let writer = {
            let (path, bytes, done_sent) = (part.0.clone(), bytes.clone(), done_sent.clone());
            std::thread::spawn(move || {
                let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
                let step = bytes.len().div_ceil(3);
                for (index, chunk) in bytes.chunks(step).enumerate() {
                    file.write_all(chunk).unwrap();
                    file.flush().unwrap();
                    let end = (index * step + chunk.len()) as u64;
                    // The helper may finish as soon as every sample has arrived, before `done`.
                    let _ = writeln!(stdin, "have 0 {end}");
                    std::thread::sleep(Duration::from_millis(700));
                }
                done_sent.store(true, Ordering::SeqCst);
                let _ = writeln!(stdin, "done");
                stdin
            })
        };
        let mut seen = Seen::default();
        let (mut video_before_done, mut waited) = (0, false);
        while let Some(record) = preview.next().expect("well-formed records") {
            if matches!(record, Record::Video { .. }) && !done_sent.load(Ordering::SeqCst) {
                video_before_done += 1;
            }
            waited |= matches!(record, Record::Waiting { .. });
            count(&mut seen, &record);
        }
        let _stdin = writer.join().unwrap();
        finished.store(true, Ordering::SeqCst);
        assert_eq!(preview.finish(), Ok(()), "{seen:?}");
        assert_eq!(seen.first_kind, Some(b'H'));
        assert!(video_before_done > 0, "frames arrive before the download completes: {seen:?}");
        assert!(waited, "the helper said it was waiting for bytes");
        assert!(seen.video >= 30 && seen.audio >= 1, "and the whole video arrives once it is done: {seen:?}");
    }

    /// The fixture remuxed (no re-encoding) with the `moov` box after `mdat`.
    fn moov_at_end(bytes: &[u8]) -> Vec<u8> {
        use gstreamer as gst;
        use gst::prelude::*;
        gst::init().unwrap();
        let input = Part::new(bytes);
        let output = std::env::temp_dir().join(format!("video-preview-remux-{}.mp4", uuid::Uuid::new_v4()));
        let pipeline = gst::Pipeline::new();
        let source = gst::ElementFactory::make("filesrc").property("location", input.0.to_str().unwrap()).build().unwrap();
        let demux = gst::ElementFactory::make("qtdemux").build().unwrap();
        // One queue per track: the muxer waits for both, and the demuxer feeds them from one thread.
        let mux = gst::ElementFactory::make("mp4mux").property("faststart", false).build().unwrap();
        let sink = gst::ElementFactory::make("filesink").property("location", output.to_str().unwrap()).build().unwrap();
        pipeline.add_many([&source, &demux, &mux, &sink]).unwrap();
        source.link(&demux).unwrap();
        mux.link(&sink).unwrap();
        let (weak, weak_pipeline) = (mux.downgrade(), pipeline.downgrade());
        demux.connect_pad_added(move |_, pad| {
            let (mux, pipeline) = (weak.upgrade().unwrap(), weak_pipeline.upgrade().unwrap());
            let caps = pad.current_caps().unwrap();
            let template = if caps.structure(0).unwrap().name().starts_with("video/") { "video_%u" } else { "audio_%u" };
            let queue = gst::ElementFactory::make("queue").build().unwrap();
            pipeline.add(&queue).unwrap();
            queue.sync_state_with_parent().unwrap();
            queue.static_pad("src").unwrap().link(&mux.request_pad_simple(template).unwrap()).unwrap();
            pad.link(&queue.static_pad("sink").unwrap()).unwrap();
        });
        pipeline.set_state(gst::State::Playing).unwrap();
        let bus = pipeline.bus().unwrap();
        let message = bus.timed_pop_filtered(gst::ClockTime::from_seconds(10), &[gst::MessageType::Eos, gst::MessageType::Error]);
        pipeline.set_state(gst::State::Null).unwrap();
        assert!(message.is_some_and(|m| matches!(m.view(), gst::MessageView::Eos(_))), "remuxed");
        let remuxed = std::fs::read(&output).unwrap();
        std::fs::remove_file(&output).unwrap();
        remuxed
    }

    /// Top-level boxes: (type, offset, size).
    fn boxes(bytes: &[u8]) -> Vec<([u8; 4], u64, u64)> {
        let mut found = Vec::new();
        let mut at = 0usize;
        while at + 8 <= bytes.len() {
            let size = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as u64;
            let kind: [u8; 4] = bytes[at + 4..at + 8].try_into().unwrap();
            let size = if size == 1 { u64::from_be_bytes(bytes[at + 8..at + 16].try_into().unwrap()) } else { size };
            found.push((kind, at as u64, size));
            if size < 8 {
                break;
            }
            at += size as usize;
        }
        found
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn video_preview_reaches_the_header_of_a_moov_at_end_file_from_its_tail() {
        let bytes = moov_at_end(&fixture("video-with-aac.mp4"));
        let layout = boxes(&bytes);
        let mdat = layout.iter().position(|(kind, ..)| kind == b"mdat").unwrap();
        let moov = layout.iter().position(|(kind, ..)| kind == b"moov").unwrap();
        assert!(mdat < moov, "the remux put moov at the end: {layout:?}");
        let tail = layout[mdat].1 + layout[mdat].2;
        let part = Part::new(&bytes);
        let mut preview = VideoPreview::start(&part.0, Container::Mp4, 0).unwrap();
        // The tail, then the head up to half of the media data: enough for the first frames of both
        // tracks (the header is sent once they are decoded), with the middle still missing.
        let head = layout[mdat].1 + layout[mdat].2 / 2;
        preview.have(tail, bytes.len() as u64).unwrap();
        preview.have(0, head).unwrap();
        let finished = deadline(&preview, Duration::from_secs(20));
        let first = preview.next().expect("well-formed records");
        assert!(matches!(first, Some(Record::Header(_))), "the header arrives from the tail and the head alone: {first:?}");
        let header = preview.header().unwrap();
        assert_eq!((header.width, header.height, header.has_audio), (160, 120, true));
        assert!(header.duration_ms > 1900, "the duration comes from the moov: {header:?}");
        // The rest arrives and the stream plays to the end.
        preview.have(0, bytes.len() as u64).unwrap();
        preview.done().unwrap();
        let mut seen = Seen { header: Some(header), ..Seen::default() };
        while let Some(record) = preview.next().expect("well-formed records") {
            count(&mut seen, &record);
        }
        finished.store(true, Ordering::SeqCst);
        assert_eq!(preview.finish(), Ok(()));
        assert!(seen.video >= 30 && seen.audio >= 1, "{seen:?}");
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn video_preview_abort_ends_the_helper_within_two_seconds() {
        let bytes = fixture("video-with-aac.mp4");
        // Only the start has arrived: the helper is waiting for more.
        let part = Part::new(&bytes);
        let mut preview = VideoPreview::start(&part.0, Container::Mp4, 0).unwrap();
        preview.have(0, 20_000).unwrap();
        let finished = deadline(&preview, Duration::from_secs(20));
        assert!(matches!(preview.next(), Ok(Some(Record::Header(_)))));
        // The `abort` line alone stops it, before any kill.
        preview.send("abort\n").unwrap();
        let started = Instant::now();
        let child = preview.child.as_mut().unwrap();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(started.elapsed() < Duration::from_secs(2), "the helper is still running after abort");
            std::thread::sleep(Duration::from_millis(20));
        };
        finished.store(true, Ordering::SeqCst);
        assert!(status.success(), "{status:?}");
        // And `abort()` on a running helper leaves nothing behind.
        let mut second = VideoPreview::start(&part.0, Container::Mp4, 0).unwrap();
        second.have(0, 20_000).unwrap();
        let pid = second.id().unwrap();
        let started = Instant::now();
        second.abort();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(!Path::new(&format!("/proc/{pid}")).exists(), "the helper (pid {pid}) is gone");
        assert_eq!(second.next(), Ok(None));
    }

    #[test]
    #[ignore = "requires the built helper, GStreamer plugins and real bubblewrap namespaces"]
    fn video_preview_crafted_files_fail_quickly_and_never_hang() {
        let mp4 = fixture("video-with-aac.mp4");
        let noise: Vec<u8> = (0..60_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
        let mut hollow = mp4[..mp4.len().min(64)].to_vec();
        hollow.extend(vec![0xa5u8; 20_000]);
        let mut huge_box = b"\0\0\0\x20ftypisom\0\0\0\0isomiso2avc1mp41".to_vec();
        huge_box.extend_from_slice(b"\xff\xff\xff\xf0moov");
        huge_box.extend(vec![0u8; 1000]);
        for (name, bytes, container) in [
            ("noise as mp4", noise.clone(), Container::Mp4),
            ("noise as matroska", noise, Container::Matroska),
            ("ftyp then garbage", hollow, Container::Mp4),
            ("moov larger than the file", huge_box, Container::Mp4),
            ("empty", Vec::new(), Container::Mp4),
        ] {
            let started = Instant::now();
            let (seen, result) = play_whole(&bytes, container);
            assert!(result.is_err(), "{name} must fail, got {seen:?}");
            assert!(started.elapsed() < Duration::from_secs(10), "{name} took {:?}", started.elapsed());
        }
    }
}
