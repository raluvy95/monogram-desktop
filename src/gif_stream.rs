//! Finds how much of a partly downloaded GIF is made of whole frames.
//!
//! A GIF is a header, an optional global colour table, then blocks in order, so every complete
//! frame can be shown as soon as its bytes have arrived, with no tail request. This module only
//! walks block and sub-block lengths; it decodes nothing. The bytes up to `Scanner::end` plus a
//! trailer byte form a valid GIF that the sandboxed image decoder opens like any other file.
//!
//! The bytes are not authenticated yet (the GCM tag or SFS hash is checked when the download
//! ends), which is why only the confined decoder ever sees them.

/// Largest canvas side and pixel count a preview accepts.
pub const MAX_SIDE: u32 = 8192;
pub const MAX_PIXELS: u64 = 16_000_000;
/// A file with more frames than this is not previewed.
pub const MAX_FRAMES: u32 = 4096;
pub const TRAILER: u8 = 0x3B;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bad;

#[derive(Debug, Default)]
pub struct Scanner {
    header: bool,
    /// Absolute offset of the first byte of the buffer handed to `advance`.
    consumed: u64,
    frames: u32,
    width: u32,
    height: u32,
    done: bool,
}

/// Length of a run of data sub-blocks starting at `at`, terminator included.
/// `None` when more bytes are needed.
fn sub_blocks(buf: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let size = usize::from(*buf.get(at)?);
        at += 1 + size;
        if size == 0 {
            return (at <= buf.len()).then_some(at);
        }
        if at > buf.len() {
            return None;
        }
    }
}

impl Scanner {
    /// Absolute length of the valid prefix: header and whole frames, without the trailer.
    pub fn end(&self) -> u64 {
        self.consumed
    }
    pub fn frames(&self) -> u32 {
        self.frames
    }
    #[cfg(test)]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    /// The file's own trailer was reached: nothing more will come.
    pub fn finished(&self) -> bool {
        self.done
    }
    /// `buf` holds the file from `end()` on (the first call: from byte 0). Whole header and
    /// frame units are parsed and dropped from `buf`; an incomplete one stays for the next call.
    pub fn advance(&mut self, buf: &mut Vec<u8>) -> Result<(), Bad> {
        let mut at = 0;
        while !self.done {
            let Some(next) = self.unit(&buf[at..])? else { break };
            at += next;
            self.consumed += next as u64;
        }
        buf.drain(..at);
        Ok(())
    }
    /// One unit at the start of `buf`; its length, or `None` when it is not all here yet.
    fn unit(&mut self, buf: &[u8]) -> Result<Option<usize>, Bad> {
        if !self.header {
            if buf.len() < 13 {
                return Ok(None);
            }
            if &buf[..3] != b"GIF" || !matches!(&buf[3..6], b"87a" | b"89a") {
                return Err(Bad);
            }
            let width = u32::from(u16::from_le_bytes([buf[6], buf[7]]));
            let height = u32::from(u16::from_le_bytes([buf[8], buf[9]]));
            if width == 0
                || height == 0
                || width > MAX_SIDE
                || height > MAX_SIDE
                || u64::from(width) * u64::from(height) > MAX_PIXELS
            {
                return Err(Bad);
            }
            let table = if buf[10] & 0x80 != 0 { 3 << ((buf[10] & 7) + 1) } else { 0 };
            if buf.len() < 13 + table {
                return Ok(None);
            }
            (self.width, self.height, self.header) = (width, height, true);
            return Ok(Some(13 + table));
        }
        // Extensions that lead up to one image.
        let mut at = 0;
        loop {
            match buf.get(at) {
                None => return Ok(None),
                Some(&TRAILER) => {
                    self.done = true;
                    return Ok(None);
                }
                Some(0x21) => {
                    if buf.len() < at + 2 {
                        return Ok(None);
                    }
                    let Some(length) = sub_blocks(buf, at + 2) else { return Ok(None) };
                    at = length;
                }
                Some(0x2C) => break,
                Some(_) => return Err(Bad),
            }
        }
        // Image descriptor, optional local colour table, code size, data.
        if buf.len() < at + 10 {
            return Ok(None);
        }
        let table = if buf[at + 9] & 0x80 != 0 { 3 << ((buf[at + 9] & 7) + 1) } else { 0 };
        let code = at + 10 + table;
        let Some(&minimum) = buf.get(code) else { return Ok(None) };
        if !(2..=8).contains(&minimum) {
            return Err(Bad);
        }
        let Some(end) = sub_blocks(buf, code + 1) else { return Ok(None) };
        if self.frames >= MAX_FRAMES {
            return Err(Bad);
        }
        self.frames += 1;
        Ok(Some(end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(table: bool) -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend([4, 0, 3, 0, if table { 0x80 } else { 0 }, 0, 0]);
        if table {
            bytes.extend([0, 0, 0, 255, 255, 255]);
        }
        bytes
    }
    fn frame(data: usize) -> Vec<u8> {
        let mut bytes = vec![0x21, 0xF9, 4, 0, 10, 0, 0, 0, 0x2C, 0, 0, 0, 0, 4, 0, 3, 0, 0, 2];
        let mut left = data;
        while left > 0 {
            let size = left.min(255);
            bytes.push(size as u8);
            bytes.extend(std::iter::repeat_n(7, size));
            left -= size;
        }
        bytes.push(0);
        bytes
    }
    fn scan(bytes: &[u8]) -> Result<Scanner, Bad> {
        let mut scanner = Scanner::default();
        let mut buf = bytes.to_vec();
        scanner.advance(&mut buf)?;
        Ok(scanner)
    }

    #[test]
    fn counts_whole_frames_only() {
        let mut gif = header(true);
        let head = gif.len();
        gif.extend(frame(300));
        let one = gif.len();
        gif.extend(frame(10));
        for cut in head..gif.len() {
            let scanner = scan(&gif[..cut]).unwrap();
            let (frames, end) = if cut < one { (0, head) } else { (1, one) };
            assert_eq!((scanner.frames(), scanner.end()), (frames, end as u64), "cut {cut}");
        }
        let scanner = scan(&gif).unwrap();
        assert_eq!((scanner.frames(), scanner.end()), (2, gif.len() as u64));
        assert!(!scanner.finished());
        assert_eq!(scanner.size(), (4, 3));
    }

    #[test]
    fn resumes_in_pieces_and_reaches_the_trailer() {
        let mut gif = header(false);
        gif.extend(frame(1000));
        gif.extend(frame(5));
        gif.push(TRAILER);
        let mut scanner = Scanner::default();
        let mut buf = Vec::new();
        for byte in &gif {
            buf.push(*byte);
            scanner.advance(&mut buf).unwrap();
            assert!(buf.len() < 1100, "parsed bytes are dropped");
        }
        assert_eq!(scanner.frames(), 2);
        assert!(scanner.finished());
        assert_eq!(scanner.end(), gif.len() as u64 - 1);
    }

    #[test]
    fn a_dangling_extension_is_not_part_of_the_prefix() {
        let mut gif = header(false);
        gif.extend(frame(4));
        let end = gif.len();
        gif.extend([0x21, 0xF9, 4, 0, 10, 0, 0, 0]);
        let scanner = scan(&gif).unwrap();
        assert_eq!((scanner.frames(), scanner.end()), (1, end as u64));
    }

    #[test]
    fn refuses_what_is_not_a_gif_or_is_too_large() {
        assert_eq!(scan(b"GIF90a\x04\0\x03\0\0\0\0").err(), Some(Bad));
        assert_eq!(scan(b"PNG\r\n\x1a\n........").err(), Some(Bad));
        assert_eq!(scan(b"GIF89a\0\0\x03\0\0\0\0").err(), Some(Bad));
        assert_eq!(scan(b"GIF89a\xff\xff\xff\xff\0\0\0").err(), Some(Bad));
        let mut gif = header(false);
        gif.push(0x99);
        assert_eq!(scan(&gif).err(), Some(Bad));
        let mut gif = header(false);
        gif.extend(frame(4));
        let at = gif.len() - 7;
        gif[at] = 1;
        assert_eq!(scan(&gif).err(), Some(Bad), "code size 1 is not a GIF");
    }

    #[test]
    fn caps_the_frame_count() {
        let mut gif = header(false);
        for _ in 0..=MAX_FRAMES {
            gif.extend(frame(1));
        }
        assert_eq!(scan(&gif).err(), Some(Bad));
    }
}
