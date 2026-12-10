#![allow(dead_code)]
//! Framed records written by the sandboxed video helper to its stdout.
//!
//! Each record is `[kind: u8][pts_ns: u64][len: u32][payload: len bytes]`,
//! little-endian. This module only uses `std` because the helper binary
//! compiles it directly through `#[path]`.

use std::io::{ErrorKind, Read};

pub const MAX_WIDTH: u32 = 1920;
pub const MAX_HEIGHT: u32 = 1920;
pub const MAX_PIXELS: u32 = 1920 * 1080;
/// 100 ms of S16LE 48 kHz stereo.
pub const MAX_PCM: u32 = 48_000 * 4 / 10;

const PREFIX_LEN: usize = 13;
const HEADER_PAYLOAD_LEN: u32 = 17;
const U64_PAYLOAD_LEN: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub width: u32,
    pub height: u32,
    pub has_audio: bool,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    /// Kind `H`, pts 0, payload: width u32, height u32, has_audio u8, duration_ms u64.
    Header(Header),
    /// Kind `V`, payload: one I420 frame of `width * height * 3 / 2` bytes.
    Video { pts_ns: u64, frame: Vec<u8> },
    /// Kind `A`, payload: S16LE PCM, a multiple of 4 bytes, at most `MAX_PCM`.
    Audio { pts_ns: u64, pcm: Vec<u8> },
    /// Kind `P`, pts 0, payload: playable up to this many milliseconds.
    Playable { ms: u64 },
    /// Kind `W`, pts 0, payload: waiting for this byte offset.
    Waiting { offset: u64 },
}

/// Serializes a record into its wire form. Does not validate the record.
pub fn encode(record: &Record) -> Vec<u8> {
    let mut header_bytes = [0u8; HEADER_PAYLOAD_LEN as usize];
    let scalar: [u8; U64_PAYLOAD_LEN as usize];
    let (kind, pts_ns, payload): (u8, u64, &[u8]) = match record {
        Record::Header(h) => {
            header_bytes[0..4].copy_from_slice(&h.width.to_le_bytes());
            header_bytes[4..8].copy_from_slice(&h.height.to_le_bytes());
            header_bytes[8] = u8::from(h.has_audio);
            header_bytes[9..17].copy_from_slice(&h.duration_ms.to_le_bytes());
            (b'H', 0, &header_bytes[..])
        }
        Record::Video { pts_ns, frame } => (b'V', *pts_ns, frame.as_slice()),
        Record::Audio { pts_ns, pcm } => (b'A', *pts_ns, pcm.as_slice()),
        Record::Playable { ms } => {
            scalar = ms.to_le_bytes();
            (b'P', 0, &scalar[..])
        }
        Record::Waiting { offset } => {
            scalar = offset.to_le_bytes();
            (b'W', 0, &scalar[..])
        }
    };

    let mut out = Vec::with_capacity(PREFIX_LEN + payload.len());
    out.push(kind);
    out.extend_from_slice(&pts_ns.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// The underlying reader failed.
    Io,
    /// The stream violates the record format or the limits.
    Malformed,
}

/// Reads and validates records. Every record is checked against the header
/// and the limits before its payload is allocated.
pub struct Reader<R> {
    inner: R,
    header: Option<Header>,
}

impl<R: Read> Reader<R> {
    pub fn new(inner: R) -> Self {
        Reader {
            inner,
            header: None,
        }
    }

    /// The header, once the first record has been read.
    pub fn header(&self) -> Option<Header> {
        self.header
    }

    /// Returns the next record, `Ok(None)` at a clean end of stream, or an error.
    /// A stream that ends with no records at all also yields `Ok(None)`, with
    /// `header()` still `None`.
    pub fn next(&mut self) -> Result<Option<Record>, Error> {
        let mut prefix = [0u8; PREFIX_LEN];
        match fill(&mut self.inner, &mut prefix)? {
            0 => return Ok(None),
            PREFIX_LEN => {}
            _ => return Err(Error::Malformed),
        }
        let kind = prefix[0];
        let pts_ns = le_u64(&prefix[1..9]);
        let len = le_u32(&prefix[9..13]);

        match kind {
            b'H' => {
                if self.header.is_some() || pts_ns != 0 || len != HEADER_PAYLOAD_LEN {
                    return Err(Error::Malformed);
                }
                let payload = self.payload(len)?;
                let header = parse_header(&payload)?;
                self.header = Some(header);
                Ok(Some(Record::Header(header)))
            }
            b'V' => {
                let header = self.require_header()?;
                if u64::from(len) != frame_len(&header) {
                    return Err(Error::Malformed);
                }
                let frame = self.payload(len)?;
                Ok(Some(Record::Video { pts_ns, frame }))
            }
            b'A' => {
                let header = self.require_header()?;
                if !header.has_audio || len == 0 || len % 4 != 0 || len > MAX_PCM {
                    return Err(Error::Malformed);
                }
                let pcm = self.payload(len)?;
                Ok(Some(Record::Audio { pts_ns, pcm }))
            }
            b'P' | b'W' => {
                self.require_header()?;
                if pts_ns != 0 || len != U64_PAYLOAD_LEN {
                    return Err(Error::Malformed);
                }
                let value = le_u64(&self.payload(len)?);
                if kind == b'P' {
                    Ok(Some(Record::Playable { ms: value }))
                } else {
                    Ok(Some(Record::Waiting { offset: value }))
                }
            }
            _ => Err(Error::Malformed),
        }
    }

    fn require_header(&self) -> Result<Header, Error> {
        self.header.ok_or(Error::Malformed)
    }

    /// Reads exactly `len` bytes. The caller must have checked `len` already.
    fn payload(&mut self, len: u32) -> Result<Vec<u8>, Error> {
        let mut buf = vec![0u8; len as usize];
        if fill(&mut self.inner, &mut buf)? != buf.len() {
            return Err(Error::Malformed);
        }
        Ok(buf)
    }
}

/// Fills `buf` as far as the stream allows and returns the number of bytes read.
/// Less than `buf.len()` means end of stream.
fn fill<R: Read>(inner: &mut R, buf: &mut [u8]) -> Result<usize, Error> {
    let mut filled = 0;
    while filled < buf.len() {
        match inner.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Err(Error::Io),
        }
    }
    Ok(filled)
}

fn parse_header(p: &[u8]) -> Result<Header, Error> {
    let width = le_u32(&p[0..4]);
    let height = le_u32(&p[4..8]);
    let has_audio = match p[8] {
        0 => false,
        1 => true,
        _ => return Err(Error::Malformed),
    };
    let duration_ms = le_u64(&p[9..17]);

    let dim_ok = |v: u32, max: u32| (2..=max).contains(&v) && v % 2 == 0;
    if !dim_ok(width, MAX_WIDTH) || !dim_ok(height, MAX_HEIGHT) {
        return Err(Error::Malformed);
    }
    if u64::from(width) * u64::from(height) > u64::from(MAX_PIXELS) {
        return Err(Error::Malformed);
    }
    Ok(Header {
        width,
        height,
        has_audio,
        duration_ms,
    })
}

fn frame_len(header: &Header) -> u64 {
    u64::from(header.width) * u64::from(header.height) * 3 / 2
}

fn le_u32(b: &[u8]) -> u32 {
    let mut a = [0u8; 4];
    a.copy_from_slice(b);
    u32::from_le_bytes(a)
}

fn le_u64(b: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(b);
    u64::from_le_bytes(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn header_rec(width: u32, height: u32, has_audio: bool) -> Record {
        Record::Header(Header {
            width,
            height,
            has_audio,
            duration_ms: 1000,
        })
    }

    /// A record with arbitrary fields, for crafting malformed streams.
    fn raw(kind: u8, pts: u64, len: u32, payload: &[u8]) -> Vec<u8> {
        let mut v = vec![kind];
        v.extend_from_slice(&pts.to_le_bytes());
        v.extend_from_slice(&len.to_le_bytes());
        v.extend_from_slice(payload);
        v
    }

    fn reader(bytes: Vec<u8>) -> Reader<Cursor<Vec<u8>>> {
        Reader::new(Cursor::new(bytes))
    }

    /// A stream starting with a valid 4x2 header with audio.
    fn stream_with(rest: &[u8]) -> Vec<u8> {
        let mut bytes = encode(&header_rec(4, 2, true));
        bytes.extend_from_slice(rest);
        bytes
    }

    #[test]
    fn video_records_round_trip_every_kind() {
        let records = vec![
            header_rec(4, 2, true),
            Record::Video {
                pts_ns: 5,
                frame: vec![7; 12],
            },
            Record::Audio {
                pts_ns: 7,
                pcm: vec![1; 8],
            },
            Record::Playable { ms: 3 },
            Record::Waiting { offset: 99 },
        ];
        let bytes: Vec<u8> = records.iter().flat_map(encode).collect();
        let mut r = reader(bytes);
        for expected in &records {
            assert_eq!(r.next(), Ok(Some(expected.clone())));
        }
        assert_eq!(r.next(), Ok(None));
        assert_eq!(
            r.header(),
            Some(Header {
                width: 4,
                height: 2,
                has_audio: true,
                duration_ms: 1000,
            })
        );
    }

    #[test]
    fn video_records_clean_eof_at_boundary_is_none() {
        let mut r = reader(encode(&header_rec(4, 2, false)));
        assert!(matches!(r.next(), Ok(Some(Record::Header(_)))));
        assert_eq!(r.next(), Ok(None));
        assert_eq!(r.next(), Ok(None));
    }

    #[test]
    fn video_records_empty_stream_is_none_without_header() {
        let mut r = reader(Vec::new());
        assert_eq!(r.next(), Ok(None));
        assert_eq!(r.header(), None);
    }

    #[test]
    fn video_records_truncated_payload_is_malformed() {
        let mut bytes = encode(&header_rec(4, 2, true));
        let mut video = encode(&Record::Video {
            pts_ns: 0,
            frame: vec![0; 12],
        });
        video.pop();
        bytes.extend_from_slice(&video);
        let mut r = reader(bytes);
        assert!(r.next().is_ok());
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_truncated_prefix_is_malformed() {
        let mut r = reader(stream_with(&[b'P', 0, 0]));
        assert!(r.next().is_ok());
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_video_before_header_is_malformed() {
        let mut r = reader(encode(&Record::Video {
            pts_ns: 0,
            frame: vec![0; 12],
        }));
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_second_header_is_malformed() {
        let mut r = reader(stream_with(&encode(&header_rec(4, 2, true))));
        assert!(r.next().is_ok());
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_odd_width_is_malformed() {
        let mut r = reader(encode(&header_rec(3, 2, false)));
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_width_over_max_is_malformed() {
        let mut r = reader(encode(&header_rec(1922, 2, false)));
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_pixels_over_max_is_malformed() {
        let mut r = reader(encode(&header_rec(1920, 1920, false)));
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_bad_has_audio_byte_is_malformed() {
        let mut bytes = raw(b'H', 0, 17, &[0; 17]);
        bytes[13 + 8] = 2;
        let mut r = reader(bytes);
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_wrong_video_len_is_malformed() {
        for len in [11u32, 13] {
            let rest = raw(b'V', 0, len, &vec![0; len as usize]);
            let mut r = reader(stream_with(&rest));
            assert!(r.next().is_ok());
            assert_eq!(r.next(), Err(Error::Malformed));
        }
    }

    #[test]
    fn video_records_audio_len_six_is_malformed() {
        let rest = encode(&Record::Audio {
            pts_ns: 0,
            pcm: vec![0; 6],
        });
        let mut r = reader(stream_with(&rest));
        assert!(r.next().is_ok());
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_audio_over_max_pcm_is_malformed() {
        let rest = encode(&Record::Audio {
            pts_ns: 0,
            pcm: vec![0; MAX_PCM as usize + 4],
        });
        let mut r = reader(stream_with(&rest));
        assert!(r.next().is_ok());
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_audio_without_audio_track_is_malformed() {
        let mut bytes = encode(&header_rec(4, 2, false));
        bytes.extend(encode(&Record::Audio {
            pts_ns: 0,
            pcm: vec![0; 4],
        }));
        let mut r = reader(bytes);
        assert!(r.next().is_ok());
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_unknown_kind_is_malformed() {
        let mut r = reader(stream_with(&raw(b'X', 0, 0, &[])));
        assert!(r.next().is_ok());
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_huge_audio_len_refused_before_allocation() {
        let mut r = reader(stream_with(&raw(b'A', 0, u32::MAX, &[])));
        assert!(r.next().is_ok());
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_playable_wrong_len_is_malformed() {
        let mut r = reader(stream_with(&raw(b'P', 0, 9, &[0; 9])));
        assert!(r.next().is_ok());
        assert_eq!(r.next(), Err(Error::Malformed));
    }

    #[test]
    fn video_records_read_failure_is_io() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("boom"))
            }
        }
        let mut r = Reader::new(Broken);
        assert_eq!(r.next(), Err(Error::Io));
    }
}
