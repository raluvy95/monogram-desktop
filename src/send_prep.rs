// SPDX-License-Identifier: GPL-3.0-or-later
//! Preparing media for sending: what a file is (from its magic bytes only), what the helper does
//! with it in each send mode, the limits, and the JSON exchanged with the sandboxed
//! `monogram-media-author` helper (`send-probe`, `send`).
//!
//! Pure `std` + `serde`, with no `crate::` paths: this file is also `#[path]`-included into the
//! helper, so both sides decide with the same code.
#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const JPEG_QUALITY: i32 = 87;
pub const MAX_INPUT_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: u64 = 520 * 1024 * 1024;
/// Longest source accepted (the documented one-hour limit).
pub const MAX_DURATION_MS: u64 = 60 * 60 * 1000;
/// Largest picture edge a probe may report (the authoring limit).
pub const MAX_EDGE: u32 = 16384;
/// Largest `send` request the helper reads.
pub const MAX_REQUEST_BYTES: usize = 4096;
/// Bytes of the header used to classify a file and read its flags.
pub const HEAD_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Compress,
    Strip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
    Video,
    Audio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Container {
    Jpeg,
    Png,
    Webp,
    Gif,
    Mp4,
    Matroska,
    Ogg,
    Mp3,
    Flac,
    Wav,
}

/// Largest edge of a compressed video, and its H.264 bitrate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoQuality {
    P480,
    #[default]
    P720,
    P1080,
}

/// Largest edge of a compressed picture (JPEG quality is `JPEG_QUALITY` for both).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PictureSize {
    Standard,
    #[default]
    High,
}

/// AAC bitrate of compressed audio, in kbit/s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioQuality {
    K64,
    K96,
    #[default]
    K128,
    K192,
}

/// How hard compression is. Only these enum values cross to the helper, never a raw number.
/// The default (720p, high-resolution pictures, 128 kbit/s) is the original fixed behaviour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quality {
    pub video: VideoQuality,
    pub picture: PictureSize,
    pub audio: AudioQuality,
}

impl Quality {
    pub fn video_max_edge(self) -> u32 {
        match self.video {
            VideoQuality::P480 => 854,
            VideoQuality::P720 => 1280,
            VideoQuality::P1080 => 1920,
        }
    }

    pub fn video_kbps(self) -> u32 {
        match self.video {
            VideoQuality::P480 => 1200,
            VideoQuality::P720 => 2500,
            VideoQuality::P1080 => 4500,
        }
    }

    pub fn picture_max_edge(self) -> u32 {
        match self.picture {
            PictureSize::Standard => 1280,
            PictureSize::High => 2560,
        }
    }

    pub fn audio_kbps(self) -> u32 {
        match self.audio {
            AudioQuality::K64 => 64,
            AudioQuality::K96 => 96,
            AudioQuality::K128 => 128,
            AudioQuality::K192 => 192,
        }
    }

    /// From stored preference strings ("480"/"720"/"1080", "standard"/"high",
    /// "64"/"96"/"128"/"192"). An unknown value gives that field's default.
    pub fn from_prefs(video: &str, picture: &str, audio: &str) -> Quality {
        Quality {
            video: match video {
                "480" => VideoQuality::P480,
                "1080" => VideoQuality::P1080,
                _ => VideoQuality::default(),
            },
            picture: match picture {
                "standard" => PictureSize::Standard,
                _ => PictureSize::default(),
            },
            audio: match audio {
                "64" => AudioQuality::K64,
                "96" => AudioQuality::K96,
                "192" => AudioQuality::K192,
                _ => AudioQuality::default(),
            },
        }
    }
}

/// What the runner asks `send` to do. The helper re-derives kind and container from the file and
/// refuses the job when they differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub mode: Mode,
    pub kind: MediaKind,
    pub container: Container,
    pub duration_ms: Option<u64>,
    /// Missing in a request from an older caller: the default quality.
    #[serde(default)]
    pub quality: Quality,
}

/// The last line `send` prints on success.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub file: String,
    pub kind: MediaKind,
    pub container_out: Container,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u64>,
}

/// The one line `send-probe` prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    pub kind: MediaKind,
    pub container: Container,
    pub alpha: bool,
    pub animated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Lossless byte-level rewrite of a JPEG, PNG, WebP or GIF (`strip_image`).
    StripImage,
    /// Lossless byte-level rewrite of MP3, FLAC, WAV or Ogg (`strip_audio`).
    StripAudioBytes,
    /// MP4/Matroska copied into the same container family without tags.
    Remux,
    /// Re-encoded as JPEG, or PNG when the picture has transparency.
    CompressImage { png: bool },
    CompressVideo,
    CompressAudio,
}

impl Container {
    pub fn is_image(self) -> bool {
        matches!(self, Self::Jpeg | Self::Png | Self::Webp | Self::Gif)
    }
    /// Containers whose duration the helper reads with a decoding pipeline.
    pub fn is_av(self) -> bool {
        !self.is_image()
    }
}

/// HEIF/AVIF still pictures share ISO-BMFF with video; they are not supported, so they are not
/// classified as video.
const PICTURE_BRANDS: &[&[u8; 4]] = &[
    b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1", b"msf1", b"avif", b"avis",
];

/// What a file is, from its first bytes. Names and MIME types are never consulted.
pub fn classify(head: &[u8]) -> Option<(MediaKind, Container)> {
    use Container::*;
    use MediaKind::*;
    if head.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some((Image, Jpeg));
    }
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some((Image, Png));
    }
    if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        return Some((Image, Gif));
    }
    if head.starts_with(b"RIFF") {
        return match head.get(8..12) {
            Some(b"WEBP") => Some((Image, Webp)),
            Some(b"WAVE") => Some((Audio, Wav)),
            _ => None,
        };
    }
    if head.get(4..8) == Some(b"ftyp") {
        let brand: &[u8; 4] = head.get(8..12)?.try_into().ok()?;
        if PICTURE_BRANDS.contains(&brand) {
            return None;
        }
        return Some((if brand == b"M4A " || brand == b"M4B " { Audio } else { Video }, Mp4));
    }
    if head.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        return Some((Video, Matroska));
    }
    if head.starts_with(b"OggS") {
        return Some((Audio, Ogg));
    }
    if head.starts_with(b"fLaC") {
        return Some((Audio, Flac));
    }
    if head.starts_with(b"ID3") || mpeg_frame_sync(head) {
        return Some((Audio, Mp3));
    }
    None
}

/// An MPEG audio frame header: 11 sync bits, a valid version and layer (ADTS AAC has layer 0),
/// a usable bitrate index and sample rate.
fn mpeg_frame_sync(head: &[u8]) -> bool {
    let [0xff, b1, b2, ..] = *head else { return false };
    b1 & 0xe0 == 0xe0 && (b1 >> 3) & 3 != 1 && b1 & 0x06 != 0 && b2 >> 4 != 0x0f && (b2 >> 2) & 3 != 3
}

/// PNG chunks before the first IDAT: (type, data offset, length). Stops on anything malformed.
fn png_chunks_before_idat(head: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    let mut chunks = Vec::new();
    let mut at = 8usize;
    while let Some(header) = at.checked_add(8).and_then(|end| head.get(at..end)) {
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let kind = [header[4], header[5], header[6], header[7]];
        if &kind == b"IDAT" {
            break;
        }
        chunks.push((kind, at + 8, length));
        match length.checked_add(12).and_then(|step| at.checked_add(step)) {
            Some(next) => at = next,
            None => break,
        }
    }
    chunks
}

fn webp_first_chunk(head: &[u8]) -> Option<(&[u8], &[u8])> {
    let kind = head.get(12..16)?;
    let data = head.get(20..)?;
    Some((kind, data))
}

/// Whether the picture can have transparent pixels, so compression must keep it as PNG.
pub fn has_alpha(head: &[u8]) -> bool {
    match classify(head) {
        Some((_, Container::Png)) => {
            let chunks = png_chunks_before_idat(head);
            let colour = chunks
                .first()
                .filter(|(kind, _, length)| kind == b"IHDR" && *length == 13)
                .and_then(|(_, data, _)| head.get(data + 9).copied());
            matches!(colour, Some(4 | 6)) || chunks.iter().any(|(kind, _, _)| kind == b"tRNS")
        }
        Some((_, Container::Webp)) => match webp_first_chunk(head) {
            Some((b"VP8L", _)) => true,
            Some((b"VP8X", data)) => data.first().is_some_and(|flags| flags & 0x10 != 0),
            _ => false,
        },
        _ => false,
    }
}

/// Whether the picture has several frames. Counting GIF frames would mean walking the whole
/// file, so every GIF counts as animated.
pub fn animated(head: &[u8]) -> bool {
    match classify(head) {
        Some((_, Container::Gif)) => true,
        Some((_, Container::Webp)) => match webp_first_chunk(head) {
            Some((b"VP8X", data)) => data.first().is_some_and(|flags| flags & 0x02 != 0),
            _ => false,
        },
        Some((_, Container::Png)) => png_chunks_before_idat(head).iter().any(|(kind, _, _)| kind == b"acTL"),
        _ => false,
    }
}

/// How long the helper may take: max(40 s, 3 × duration), at most 3 hours.
pub fn deadline(duration_ms: Option<u64>) -> Duration {
    let floor = Duration::from_secs(40);
    let scaled = Duration::from_millis(duration_ms.unwrap_or(0).saturating_mul(3));
    scaled.max(floor).min(Duration::from_secs(3 * 60 * 60))
}

/// What to do with a file. `None` when kind and container do not belong together.
/// (Whether an Ogg Opus voice message may be compressed is the caller's decision.)
pub fn plan_for(mode: Mode, kind: MediaKind, container: Container, alpha: bool, animated: bool) -> Option<Action> {
    use Container::*;
    use MediaKind::*;
    Some(match (kind, container, mode) {
        (Image, Jpeg | Png | Webp | Gif, Mode::Strip) => Action::StripImage,
        (Image, Gif, Mode::Compress) => Action::StripImage,
        (Image, Png | Webp, Mode::Compress) if animated => Action::StripImage,
        (Image, Jpeg, Mode::Compress) => Action::CompressImage { png: false },
        (Image, Png | Webp, Mode::Compress) => Action::CompressImage { png: alpha },
        (Video, Mp4 | Matroska, Mode::Strip) => Action::Remux,
        (Video, Mp4 | Matroska, Mode::Compress) => Action::CompressVideo,
        (Audio, Mp3 | Flac | Wav | Ogg, Mode::Strip) => Action::StripAudioBytes,
        (Audio, Mp4, Mode::Strip) => Action::Remux,
        (Audio, Mp4 | Mp3 | Flac | Wav | Ogg, Mode::Compress) => Action::CompressAudio,
        _ => return None,
    })
}

/// The container the action writes.
pub fn output_container(action: Action, container: Container) -> Container {
    match action {
        Action::StripImage | Action::StripAudioBytes | Action::Remux => container,
        Action::CompressImage { png: true } => Container::Png,
        Action::CompressImage { png: false } => Container::Jpeg,
        Action::CompressVideo | Action::CompressAudio => Container::Mp4,
    }
}

/// (file name in `/out`, extension, MIME type) of the action's output. `kind` tells an M4A from
/// an MP4 video, which share a container. `None` for combinations `plan_for` never produces.
pub fn output_name(action: Action, kind: MediaKind, container: Container) -> Option<(&'static str, &'static str, &'static str)> {
    use Container::*;
    Some(match (action, output_container(action, container)) {
        (Action::StripImage | Action::CompressImage { .. }, Jpeg) => ("result.jpg", "jpg", "image/jpeg"),
        (Action::StripImage | Action::CompressImage { .. }, Png) => ("result.png", "png", "image/png"),
        (Action::StripImage, Webp) => ("result.webp", "webp", "image/webp"),
        (Action::StripImage, Gif) => ("result.gif", "gif", "image/gif"),
        (Action::StripAudioBytes, Mp3) => ("result.mp3", "mp3", "audio/mpeg"),
        (Action::StripAudioBytes, Flac) => ("result.flac", "flac", "audio/flac"),
        (Action::StripAudioBytes, Wav) => ("result.wav", "wav", "audio/wav"),
        (Action::StripAudioBytes, Ogg) => ("result.ogg", "ogg", "audio/ogg"),
        (Action::Remux, Mp4) if kind == MediaKind::Audio => ("result.m4a", "m4a", "audio/mp4"),
        (Action::Remux, Mp4) => ("result.mp4", "mp4", "video/mp4"),
        (Action::Remux, Matroska) => ("result.mkv", "mkv", "video/x-matroska"),
        (Action::CompressVideo, Mp4) => ("result.mp4", "mp4", "video/mp4"),
        (Action::CompressAudio, Mp4) => ("result.m4a", "m4a", "audio/mp4"),
        _ => return None,
    })
}

/// The file a Matroska remux writes when every kept stream is VP8/VP9/AV1/Opus/Vorbis: the
/// helper then uses `webmmux` and names it so in its reply.
pub const WEBM_FILE: &str = "result.webm";

/// (extension, MIME type) of a WebM remux, by whether it holds video.
pub fn webm_type(video: bool) -> (&'static str, &'static str) {
    ("webm", if video { "video/webm" } else { "audio/webm" })
}

/// Size that fits `max_edge` on the long side, keeping the aspect ratio and never enlarging.
pub fn fit(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    let long = width.max(height);
    if long <= max_edge || long == 0 {
        return (width, height);
    }
    let scale = |side: u32| ((u64::from(side) * u64::from(max_edge) + u64::from(long) / 2) / u64::from(long)).max(1) as u32;
    (scale(width), scale(height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Container::*;
    use MediaKind::*;

    fn png(colour: u8, extra: &[&[u8; 4]]) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8; 4], data: &[u8]| {
            v.extend_from_slice(&(data.len() as u32).to_be_bytes());
            v.extend_from_slice(kind);
            v.extend_from_slice(data);
            v.extend_from_slice(&[0; 4]);
        };
        chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, colour, 0, 0, 0]);
        for kind in extra {
            chunk(kind, &[0, 0, 0, 0]);
        }
        chunk(b"IDAT", &[1, 2]);
        chunk(b"tRNS", &[0, 0]);
        v
    }

    fn webp(first: &[u8; 4], flags: u8) -> Vec<u8> {
        let mut v = b"RIFF\0\0\0\0WEBP".to_vec();
        v.extend_from_slice(first);
        v.extend_from_slice(&10u32.to_le_bytes());
        v.extend_from_slice(&[flags, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        v
    }

    fn ftyp(brand: &[u8; 4]) -> Vec<u8> {
        let mut v = 20u32.to_be_bytes().to_vec();
        v.extend_from_slice(b"ftyp");
        v.extend_from_slice(brand);
        v.extend_from_slice(&[0, 0, 0, 0]);
        v.extend_from_slice(b"isom");
        v
    }

    #[test]
    fn files_are_classified_by_magic_bytes() {
        assert_eq!(classify(&[0xff, 0xd8, 0xff, 0xe0]), Some((Image, Jpeg)));
        assert_eq!(classify(&png(2, &[])), Some((Image, Png)));
        assert_eq!(classify(b"GIF89a\x01\0"), Some((Image, Gif)));
        assert_eq!(classify(b"GIF87a\x01\0"), Some((Image, Gif)));
        assert_eq!(classify(&webp(b"VP8 ", 0)), Some((Image, Webp)));
        assert_eq!(classify(b"RIFF\0\0\0\0WAVEfmt "), Some((Audio, Wav)));
        assert_eq!(classify(b"RIFF\0\0\0\0AVI LIST"), None);
        assert_eq!(classify(&ftyp(b"isom")), Some((Video, Mp4)));
        assert_eq!(classify(&ftyp(b"qt  ")), Some((Video, Mp4)));
        assert_eq!(classify(&ftyp(b"M4A ")), Some((Audio, Mp4)));
        assert_eq!(classify(&ftyp(b"M4B ")), Some((Audio, Mp4)));
        assert_eq!(classify(&ftyp(b"heic")), None, "HEIF pictures are not videos");
        assert_eq!(classify(&ftyp(b"avif")), None);
        assert_eq!(classify(&[0x1a, 0x45, 0xdf, 0xa3, 0x01]), Some((Video, Matroska)));
        assert_eq!(classify(b"OggS\0\x02"), Some((Audio, Ogg)));
        assert_eq!(classify(b"fLaC\0\0\0\x22"), Some((Audio, Flac)));
        assert_eq!(classify(b"ID3\x04\0\0"), Some((Audio, Mp3)));
        assert_eq!(classify(&[0xff, 0xfb, 0x90, 0x64]), Some((Audio, Mp3)));
        assert_eq!(classify(&[0xff, 0xf1, 0x50, 0x80]), None, "ADTS AAC is layer 0");
        assert_eq!(classify(&[0xff, 0xfb, 0xf0, 0x64]), None, "bad bitrate index");
        assert_eq!(classify(&[0xff, 0xfb, 0x9c, 0x64]), None, "reserved sample rate");
        assert_eq!(classify(&[0xff, 0xd8]), None, "too short for a JPEG");
        assert_eq!(classify(b"%PDF-1.7"), None);
        assert_eq!(classify(b""), None);
        assert_eq!(classify(b"\0\0\0\x08ftyp"), None, "truncated brand");
    }

    #[test]
    fn transparency_is_read_from_the_header() {
        assert!(!has_alpha(&png(2, &[])));
        assert!(has_alpha(&png(6, &[])));
        assert!(has_alpha(&png(4, &[])));
        assert!(has_alpha(&png(2, &[b"tRNS"])), "tRNS before IDAT");
        assert!(!has_alpha(&png(3, &[b"PLTE"])), "a tRNS after IDAT does not count");
        assert!(has_alpha(&webp(b"VP8L", 0)));
        assert!(!has_alpha(&webp(b"VP8 ", 0)));
        assert!(has_alpha(&webp(b"VP8X", 0x10)));
        assert!(!has_alpha(&webp(b"VP8X", 0x02)));
        assert!(!has_alpha(&[0xff, 0xd8, 0xff, 0xe0]));
        assert!(!has_alpha(b"GIF89a"));
        // A chunk length that overflows must not panic.
        let mut hostile = b"\x89PNG\r\n\x1a\n\xff\xff\xff\xffIHDR".to_vec();
        hostile.extend([0u8; 20]);
        assert!(!has_alpha(&hostile));
    }

    #[test]
    fn animation_is_read_from_the_header() {
        assert!(animated(b"GIF89a\x01\0\x01\0"));
        assert!(animated(&webp(b"VP8X", 0x02)));
        assert!(!animated(&webp(b"VP8X", 0x10)));
        assert!(!animated(&webp(b"VP8L", 0)));
        assert!(animated(&png(6, &[b"acTL"])));
        assert!(!animated(&png(6, &[])));
        assert!(!animated(&[0xff, 0xd8, 0xff, 0xe0]));
        assert!(!animated(b"OggS"));
    }

    #[test]
    fn the_deadline_grows_with_the_duration_and_is_capped() {
        assert_eq!(deadline(None), Duration::from_secs(40));
        assert_eq!(deadline(Some(5_000)), Duration::from_secs(40));
        assert_eq!(deadline(Some(20_000)), Duration::from_secs(60));
        assert_eq!(deadline(Some(60 * 60 * 1000)), Duration::from_secs(3 * 60 * 60));
        assert_eq!(deadline(Some(u64::MAX)), Duration::from_secs(3 * 60 * 60));
    }

    #[test]
    fn every_kind_and_mode_has_a_plan() {
        let plan = |mode, kind, container, alpha, animated| plan_for(mode, kind, container, alpha, animated);
        assert_eq!(plan(Mode::Strip, Image, Jpeg, false, false), Some(Action::StripImage));
        assert_eq!(plan(Mode::Strip, Image, Gif, false, true), Some(Action::StripImage));
        assert_eq!(plan(Mode::Compress, Image, Jpeg, false, false), Some(Action::CompressImage { png: false }));
        assert_eq!(plan(Mode::Compress, Image, Png, false, false), Some(Action::CompressImage { png: false }));
        assert_eq!(plan(Mode::Compress, Image, Png, true, false), Some(Action::CompressImage { png: true }));
        assert_eq!(plan(Mode::Compress, Image, Webp, true, false), Some(Action::CompressImage { png: true }));
        assert_eq!(plan(Mode::Compress, Image, Gif, false, true), Some(Action::StripImage), "GIF is sent as original");
        assert_eq!(plan(Mode::Compress, Image, Webp, true, true), Some(Action::StripImage), "animated WebP");
        assert_eq!(plan(Mode::Compress, Image, Png, false, true), Some(Action::StripImage), "APNG");
        assert_eq!(plan(Mode::Strip, Video, Mp4, false, false), Some(Action::Remux));
        assert_eq!(plan(Mode::Strip, Video, Matroska, false, false), Some(Action::Remux));
        assert_eq!(plan(Mode::Compress, Video, Matroska, false, false), Some(Action::CompressVideo));
        assert_eq!(plan(Mode::Strip, Audio, Mp4, false, false), Some(Action::Remux));
        for container in [Mp3, Flac, Wav, Ogg] {
            assert_eq!(plan(Mode::Strip, Audio, container, false, false), Some(Action::StripAudioBytes));
            assert_eq!(plan(Mode::Compress, Audio, container, false, false), Some(Action::CompressAudio));
        }
        assert_eq!(plan(Mode::Compress, Audio, Mp4, false, false), Some(Action::CompressAudio));
        // Kinds and containers that do not belong together.
        assert_eq!(plan(Mode::Strip, Image, Mp3, false, false), None);
        assert_eq!(plan(Mode::Compress, Image, Mp3, false, true), None);
        assert_eq!(plan(Mode::Strip, Video, Jpeg, false, false), None);
        assert_eq!(plan(Mode::Compress, Video, Ogg, false, false), None);
        assert_eq!(plan(Mode::Strip, Audio, Matroska, false, false), None);
    }

    #[test]
    fn outputs_are_named_after_what_is_written() {
        assert_eq!(output_name(Action::CompressImage { png: false }, Image, Png).unwrap().0, "result.jpg");
        assert_eq!(output_name(Action::CompressImage { png: true }, Image, Webp).unwrap().2, "image/png");
        assert_eq!(output_name(Action::StripImage, Image, Gif).unwrap().1, "gif");
        assert_eq!(output_name(Action::Remux, Audio, Mp4).unwrap().1, "m4a");
        assert_eq!(output_name(Action::Remux, Video, Mp4).unwrap().1, "mp4");
        assert_eq!(output_name(Action::CompressAudio, Audio, Ogg).unwrap(), ("result.m4a", "m4a", "audio/mp4"));
        assert_eq!(output_name(Action::StripAudioBytes, Audio, Mp4), None);
        assert_eq!(output_name(Action::StripImage, Audio, Mp3), None);
        assert_eq!(webm_type(true), ("webm", "video/webm"));
        assert_eq!(webm_type(false), ("webm", "audio/webm"));
    }

    #[test]
    fn pictures_shrink_to_the_long_edge_and_never_grow() {
        assert_eq!(fit(3000, 2000, 2560), (2560, 1707));
        assert_eq!(fit(2000, 3000, 2560), (1707, 2560));
        assert_eq!(fit(100, 50, 2560), (100, 50));
        assert_eq!(fit(100_000, 1, 2560), (2560, 1));
    }

    #[test]
    fn quality_defaults_to_the_original_limits() {
        let quality = Quality::default();
        assert_eq!(quality, Quality { video: VideoQuality::P720, picture: PictureSize::High, audio: AudioQuality::K128 });
        assert_eq!(
            (quality.video_max_edge(), quality.video_kbps(), quality.picture_max_edge(), quality.audio_kbps()),
            (1280, 2500, 2560, 128)
        );
    }

    #[test]
    fn quality_tables() {
        let video = |video| Quality { video, ..Quality::default() };
        assert_eq!((video(VideoQuality::P480).video_max_edge(), video(VideoQuality::P480).video_kbps()), (854, 1200));
        assert_eq!((video(VideoQuality::P720).video_max_edge(), video(VideoQuality::P720).video_kbps()), (1280, 2500));
        assert_eq!((video(VideoQuality::P1080).video_max_edge(), video(VideoQuality::P1080).video_kbps()), (1920, 4500));
        let picture = |picture| Quality { picture, ..Quality::default() }.picture_max_edge();
        assert_eq!((picture(PictureSize::Standard), picture(PictureSize::High)), (1280, 2560));
        let audio = |audio| Quality { audio, ..Quality::default() }.audio_kbps();
        assert_eq!(
            [AudioQuality::K64, AudioQuality::K96, AudioQuality::K128, AudioQuality::K192].map(audio),
            [64, 96, 128, 192]
        );
    }

    #[test]
    fn quality_is_read_from_preferences() {
        assert_eq!(
            Quality::from_prefs("480", "standard", "64"),
            Quality { video: VideoQuality::P480, picture: PictureSize::Standard, audio: AudioQuality::K64 }
        );
        assert_eq!(
            Quality::from_prefs("1080", "high", "192"),
            Quality { video: VideoQuality::P1080, picture: PictureSize::High, audio: AudioQuality::K192 }
        );
        assert_eq!(Quality::from_prefs("720", "high", "128"), Quality::default());
        assert_eq!(Quality::from_prefs("96", "x", "96").audio, AudioQuality::K96);
        assert_eq!(Quality::from_prefs("", "", ""), Quality::default());
        assert_eq!(Quality::from_prefs("4320", "HIGH", "320"), Quality::default(), "unknown values fall back");
        assert_eq!(Quality::from_prefs("480", "bogus", "999"), Quality { video: VideoQuality::P480, ..Quality::default() });
    }

    #[test]
    fn json_with_unknown_fields_or_values_is_refused() {
        let request = Request { mode: Mode::Strip, kind: Audio, container: Mp3, duration_ms: Some(5), quality: Quality::default() };
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(
            json,
            r#"{"mode":"strip","kind":"audio","container":"mp3","duration_ms":5,"quality":{"video":"p720","picture":"high","audio":"k128"}}"#
        );
        assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), request);
        let older: Request = serde_json::from_str(r#"{"mode":"strip","kind":"audio","container":"mp3","duration_ms":5}"#).unwrap();
        assert_eq!(older, request, "a request without quality gets the default");
        assert!(serde_json::from_str::<Request>(
            r#"{"mode":"strip","kind":"audio","container":"mp3","duration_ms":5,"quality":{"video":"p4k","picture":"high","audio":"k128"}}"#
        )
        .is_err());
        assert!(serde_json::from_str::<Request>(
            r#"{"mode":"strip","kind":"audio","container":"mp3","duration_ms":5,"quality":{"video":"p720","picture":"high","audio":"k128","kbps":9000}}"#
        )
        .is_err());
        assert!(serde_json::from_str::<Request>(
            r#"{"mode":"strip","kind":"audio","container":"mp3","duration_ms":5,"quality":{"video":"p720"}}"#
        )
        .is_err(), "a partial quality is refused");
        assert!(serde_json::from_str::<Request>(r#"{"mode":"strip","kind":"audio","container":"mp3","duration_ms":5,"x":1}"#).is_err());
        assert!(serde_json::from_str::<Request>(r#"{"mode":"shrink","kind":"audio","container":"mp3","duration_ms":5}"#).is_err());
        let probe: Probe = serde_json::from_str(r#"{"kind":"image","container":"gif","alpha":false,"animated":true}"#).unwrap();
        assert_eq!((probe.width, probe.duration_ms), (None, None));
    }
}
