// SPDX-License-Identifier: GPL-3.0-or-later
//! Lossless removal of tags and embedded pictures from audio files.
//!
//! The audio itself is never decoded or re-encoded: MP3 loses its ID3v1, ID3v2 and APEv2 tags,
//! FLAC keeps only its STREAMINFO and SEEKTABLE blocks, WAV keeps only its `fmt `, `fact` and
//! `data` chunks, and Ogg Vorbis/Opus get an empty comment header that keeps the vendor string
//! (the format requires one). MP4/M4A and Matroska/WebM are handled elsewhere.
//!
//! The input is untrusted and this file is also compiled into the sandboxed helper (`#[path]`),
//! so it uses only `std`, never panics and never writes more than the input plus 4 KiB.
#![allow(dead_code)]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Unsupported,
    Malformed,
}

pub const MAX_INPUT: usize = 512 * 1024 * 1024;
/// How much larger than the input the output may ever be.
const MAX_GROWTH: usize = 4096;

/// Same audio with tags and embedded pictures removed. Detects the format from magic bytes.
/// MP4/M4A, Matroska/WebM and anything else return Unsupported (handled elsewhere).
pub fn strip(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    if bytes.len() > MAX_INPUT {
        return Err(Error::Unsupported);
    }
    let out = if bytes.starts_with(b"fLaC") {
        flac(bytes)?
    } else if bytes.starts_with(b"OggS") {
        ogg(bytes)?
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(&b"WAVE"[..]) {
        wav(bytes)?
    } else if bytes.starts_with(b"ID3") || bytes.starts_with(b"APETAGEX") || is_mpeg_audio(bytes) {
        mp3(bytes)?
    } else {
        return Err(Error::Unsupported);
    };
    if out.len() > bytes.len().saturating_add(MAX_GROWTH) {
        return Err(Error::Malformed);
    }
    Ok(out)
}

fn u32_le(b: &[u8], at: usize) -> Result<u32, Error> {
    let s = b.get(at..at.checked_add(4).ok_or(Error::Malformed)?).ok_or(Error::Malformed)?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn end_of(start: usize, len: usize, limit: usize) -> Result<usize, Error> {
    match start.checked_add(len) {
        Some(end) if end <= limit => Ok(end),
        _ => Err(Error::Malformed),
    }
}

// ---------------------------------------------------------------------------------------------
// MP3

/// MPEG audio frame sync: 0xFF, then the top three bits of the next byte set.
fn is_mpeg_sync(b: &[u8]) -> bool {
    matches!(b, [0xFF, x, ..] if x & 0xE0 == 0xE0)
}

/// Frame sync with a layer other than the reserved 0 (which is what AAC ADTS uses).
fn is_mpeg_audio(b: &[u8]) -> bool {
    matches!(b, [0xFF, x, ..] if x & 0xE0 == 0xE0 && x & 0x06 != 0)
}

fn mp3(b: &[u8]) -> Result<Vec<u8>, Error> {
    let mut start = 0usize;
    loop {
        let r = b.get(start..).ok_or(Error::Malformed)?;
        if r.starts_with(b"ID3") {
            let h = r.get(..10).ok_or(Error::Malformed)?;
            if !(2..=4).contains(&h[3]) {
                return Err(Error::Malformed);
            }
            let mut size = 0usize;
            for &x in &h[6..10] {
                if x & 0x80 != 0 {
                    return Err(Error::Malformed);
                }
                size = size << 7 | x as usize;
            }
            let footer = if h[5] & 0x10 != 0 { 10 } else { 0 };
            start = end_of(start, 10 + size + footer, b.len())?;
        } else if r.starts_with(b"APETAGEX") {
            // A leading APEv2 header: its size counts the items and the footer.
            let size = u32_le(r, 12)? as usize;
            if size < 32 {
                return Err(Error::Malformed);
            }
            start = end_of(start, 32 + size, b.len())?;
        } else {
            break;
        }
    }
    let mut end = b.len();
    loop {
        let r = b.get(start..end).ok_or(Error::Malformed)?;
        let n = r.len();
        if n >= 128 && r[n - 128..].starts_with(b"TAG") {
            end -= 128;
        } else if n >= 32 && r[n - 32..].starts_with(b"APETAGEX") {
            let size = u32_le(r, n - 32 + 12)? as usize;
            let flags = u32_le(r, n - 32 + 20)?;
            if size < 32 {
                return Err(Error::Malformed);
            }
            let total = size + if flags & 0x8000_0000 != 0 { 32 } else { 0 };
            if total > n {
                return Err(Error::Malformed);
            }
            end -= total;
        } else {
            break;
        }
    }
    let audio = b.get(start..end).ok_or(Error::Malformed)?;
    if !is_mpeg_sync(audio) {
        return Err(Error::Malformed);
    }
    Ok(audio.to_vec())
}

// ---------------------------------------------------------------------------------------------
// FLAC

const FLAC_STREAMINFO: u8 = 0;
const FLAC_SEEKTABLE: u8 = 3;

fn flac(b: &[u8]) -> Result<Vec<u8>, Error> {
    let mut pos = 4usize;
    // (type, start of the block header, end of the block)
    let mut kept: Vec<(u8, usize, usize)> = Vec::new();
    let mut first = true;
    loop {
        let h = b.get(pos..pos + 4).ok_or(Error::Malformed)?;
        let last = h[0] & 0x80 != 0;
        let typ = h[0] & 0x7F;
        let len = (h[1] as usize) << 16 | (h[2] as usize) << 8 | h[3] as usize;
        let end = end_of(pos + 4, len, b.len())?;
        if (typ == FLAC_STREAMINFO) != first || typ == 127 {
            return Err(Error::Malformed);
        }
        if typ == FLAC_STREAMINFO && len != 34 {
            return Err(Error::Malformed);
        }
        if typ == FLAC_STREAMINFO || typ == FLAC_SEEKTABLE {
            kept.push((typ, pos, end));
        }
        first = false;
        pos = end;
        if last {
            break;
        }
    }
    let frames = b.get(pos..).ok_or(Error::Malformed)?;
    if !frames.is_empty() && !matches!(frames, [0xFF, x, ..] if x & 0xFE == 0xF8) {
        return Err(Error::Malformed);
    }
    let mut out = Vec::with_capacity(b.len());
    out.extend_from_slice(b"fLaC");
    for (i, &(typ, start, end)) in kept.iter().enumerate() {
        let last = if i + 1 == kept.len() { 0x80 } else { 0 };
        out.push(typ | last);
        out.extend_from_slice(b.get(start + 1..end).ok_or(Error::Malformed)?);
    }
    out.extend_from_slice(frames);
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// WAV

fn wav(b: &[u8]) -> Result<Vec<u8>, Error> {
    let riff = u32_le(b, 4)? as usize;
    if riff < 4 {
        return Err(Error::Malformed);
    }
    let end = riff.saturating_add(8).min(b.len());
    let mut out = Vec::with_capacity(end);
    out.extend_from_slice(b"RIFF\0\0\0\0WAVE");
    let (mut have_fmt, mut have_data) = (false, false);
    let mut pos = 12usize;
    while pos < end {
        let id = b.get(pos..pos + 4).ok_or(Error::Malformed)?;
        if pos + 8 > end {
            return Err(Error::Malformed);
        }
        let size = u32_le(b, pos + 4)? as usize;
        let data_end = end_of(pos + 8, size, end)?;
        match id {
            b"fmt " | b"fact" | b"data" => {
                have_fmt |= id == b"fmt ";
                have_data |= id == b"data";
                out.extend_from_slice(&b[pos..data_end]);
                if size & 1 != 0 {
                    out.push(0);
                }
            }
            _ => {}
        }
        // The pad byte of the very last chunk is sometimes missing; that is tolerated.
        pos = data_end + (size & 1);
    }
    if !have_fmt || !have_data {
        return Err(Error::Malformed);
    }
    let size = u32::try_from(out.len() - 8).map_err(|_| Error::Malformed)?;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Ogg

const OGG_CONTINUED: u8 = 0x01;
const OGG_BOS: u8 = 0x02;
const OGG_EOS: u8 = 0x04;
const OGG_HEADER: usize = 27;

const CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut r = (i as u32) << 24;
        let mut j = 0;
        while j < 8 {
            r = if r & 0x8000_0000 != 0 { (r << 1) ^ 0x04C1_1DB7 } else { r << 1 };
            j += 1;
        }
        t[i] = r;
        i += 1;
    }
    t
};

/// Ogg CRC-32 of a whole page, computed as if its CRC field (bytes 22..26) were zero.
fn ogg_crc(page: &[u8]) -> u32 {
    let mut crc = 0u32;
    for (i, &byte) in page.iter().enumerate() {
        let byte = if (22..26).contains(&i) { 0 } else { byte };
        crc = (crc << 8) ^ CRC_TABLE[((crc >> 24) as u8 ^ byte) as usize];
    }
    crc
}

#[derive(Debug, Clone, Copy)]
struct Page {
    start: usize,
    flags: u8,
    serial: u32,
    /// Start of the page body; the segment table is `start + 27 .. body`.
    body: usize,
    end: usize,
}

fn parse_page(b: &[u8], start: usize) -> Result<Page, Error> {
    let h = b.get(start..start.checked_add(OGG_HEADER).ok_or(Error::Malformed)?).ok_or(Error::Malformed)?;
    if &h[0..4] != b"OggS" || h[4] != 0 {
        return Err(Error::Malformed);
    }
    let flags = h[5];
    if flags & !(OGG_CONTINUED | OGG_BOS | OGG_EOS) != 0 {
        return Err(Error::Malformed);
    }
    let serial = u32::from_le_bytes([h[14], h[15], h[16], h[17]]);
    let crc = u32::from_le_bytes([h[22], h[23], h[24], h[25]]);
    let body = end_of(start + OGG_HEADER, h[26] as usize, b.len())?;
    let body_len: usize = b[start + OGG_HEADER..body].iter().map(|&s| s as usize).sum();
    let end = end_of(body, body_len, b.len())?;
    if ogg_crc(&b[start..end]) != crc {
        return Err(Error::Malformed);
    }
    Ok(Page { start, flags, serial, body, end })
}

/// Sets the sequence number of the page that starts at `start` and runs to the end of `out`,
/// then writes its CRC.
fn finish_page(out: &mut [u8], start: usize, seq: u32) {
    if let Some(page) = out.get_mut(start..) {
        if page.len() < OGG_HEADER {
            return;
        }
        page[18..22].copy_from_slice(&seq.to_le_bytes());
        let crc = ogg_crc(page);
        page[22..26].copy_from_slice(&crc.to_le_bytes());
    }
}

fn ogg(b: &[u8]) -> Result<Vec<u8>, Error> {
    let mut pages = Vec::new();
    let mut pos = 0usize;
    while pos < b.len() {
        let page = parse_page(b, pos)?;
        pos = page.end;
        pages.push(page);
    }
    let first = *pages.first().ok_or(Error::Malformed)?;
    if pages.iter().any(|p| p.serial != first.serial) {
        return Err(Error::Unsupported);
    }
    if first.flags & OGG_BOS == 0 || pages[1..].iter().any(|p| p.flags & OGG_BOS != 0) {
        return Err(Error::Malformed);
    }

    // Page 0 holds exactly the identification packet.
    let segs0 = &b[first.start + OGG_HEADER..first.body];
    match segs0.split_last() {
        Some((&last, rest)) if last < 255 && rest.iter().all(|&s| s == 255) => {}
        _ => return Err(Error::Malformed),
    }
    if first.flags & OGG_CONTINUED != 0 {
        return Err(Error::Malformed);
    }
    let ident = &b[first.body..first.end];
    let vorbis = if ident.starts_with(b"\x01vorbis") {
        true
    } else if ident.starts_with(b"OpusHead") {
        false
    } else {
        return Err(Error::Unsupported);
    };
    let wanted = if vorbis { 2 } else { 1 };

    // The remaining header packets, which must end exactly at a page boundary.
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut partial = false;
    let mut idx = 1usize;
    while packets.len() < wanted {
        let page = *pages.get(idx).ok_or(Error::Malformed)?;
        if (page.flags & OGG_CONTINUED != 0) != partial {
            return Err(Error::Malformed);
        }
        let mut off = page.body;
        for &s in &b[page.start + OGG_HEADER..page.body] {
            if packets.len() == wanted {
                return Err(Error::Unsupported);
            }
            let s = s as usize;
            cur.extend_from_slice(&b[off..off + s]);
            off += s;
            if s < 255 {
                packets.push(std::mem::take(&mut cur));
                partial = false;
            } else {
                partial = true;
            }
        }
        idx += 1;
    }
    if pages.get(idx).is_some_and(|p| p.flags & OGG_CONTINUED != 0) {
        return Err(Error::Malformed);
    }

    // Replace the comment packet with one that keeps only the vendor string.
    let magic: &[u8] = if vorbis { b"\x03vorbis" } else { b"OpusTags" };
    let comment = &packets[0];
    if !comment.starts_with(magic) {
        return Err(Error::Malformed);
    }
    let vendor_len = u32_le(comment, magic.len())?;
    let vendor_start = magic.len() + 4;
    let vendor = comment
        .get(vendor_start..end_of(vendor_start, vendor_len as usize, comment.len())?)
        .ok_or(Error::Malformed)?;
    let mut minimal = magic.to_vec();
    minimal.extend_from_slice(&vendor_len.to_le_bytes());
    minimal.extend_from_slice(vendor);
    minimal.extend_from_slice(&0u32.to_le_bytes());
    if vorbis {
        minimal.push(1);
        if !packets[1].starts_with(b"\x05vorbis") {
            return Err(Error::Malformed);
        }
    }
    packets[0] = minimal;

    let mut out = Vec::with_capacity(b.len());
    out.extend_from_slice(&b[first.start..first.end]);
    finish_page(&mut out, 0, 0);
    let mut seq = 1u32;

    // Re-paginate the header packets: (lacing value, starts a packet).
    let mut lacing: Vec<(u8, bool)> = Vec::new();
    for p in &packets {
        let mut starts = true;
        for _ in 0..p.len() / 255 {
            lacing.push((255, starts));
            starts = false;
        }
        lacing.push(((p.len() % 255) as u8, starts));
    }
    let data = packets.concat();
    let eos = pages[idx - 1].flags & OGG_EOS;
    let mut off = 0usize;
    let chunks: Vec<&[(u8, bool)]> = lacing.chunks(255).collect();
    for (i, chunk) in chunks.iter().enumerate() {
        let start = out.len();
        let mut flags = if chunk[0].1 { 0 } else { OGG_CONTINUED };
        if i + 1 == chunks.len() {
            flags |= eos;
        }
        out.extend_from_slice(b"OggS\0");
        out.push(flags);
        // Header packets have granule 0; a page on which no packet ends must say -1.
        let ends_packet = chunk.iter().any(|&(s, _)| s < 255);
        out.extend_from_slice(&if ends_packet { 0u64 } else { u64::MAX }.to_le_bytes());
        out.extend_from_slice(&first.serial.to_le_bytes());
        out.extend_from_slice(&[0; 8]);
        out.push(chunk.len() as u8);
        out.extend(chunk.iter().map(|&(s, _)| s));
        let len: usize = chunk.iter().map(|&(s, _)| s as usize).sum();
        out.extend_from_slice(data.get(off..off + len).ok_or(Error::Malformed)?);
        off += len;
        finish_page(&mut out, start, seq);
        seq = seq.wrapping_add(1);
    }

    for page in &pages[idx..] {
        let start = out.len();
        out.extend_from_slice(&b[page.start..page.end]);
        finish_page(&mut out, start, seq);
        seq = seq.wrapping_add(1);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- MP3 ----------------------------------------------------------------------------

    fn syncsafe(n: usize) -> [u8; 4] {
        [(n >> 21) as u8 & 0x7F, (n >> 14) as u8 & 0x7F, (n >> 7) as u8 & 0x7F, n as u8 & 0x7F]
    }

    fn id3v24() -> Vec<u8> {
        let mut apic = b"image/jpeg\0\x03\0".to_vec();
        apic.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
        apic.extend_from_slice(&[0xAB; 300]);
        let mut frame = b"APIC".to_vec();
        frame.extend_from_slice(&syncsafe(apic.len()));
        frame.extend_from_slice(&[0, 0]);
        frame.extend_from_slice(&apic);
        let mut tit = b"TPE1".to_vec();
        tit.extend_from_slice(&syncsafe(7));
        tit.extend_from_slice(&[0, 0, 3]);
        tit.extend_from_slice(b"Secret");
        let body = [tit, frame].concat();
        let mut tag = b"ID3\x04\x00\x00".to_vec();
        tag.extend_from_slice(&syncsafe(body.len()));
        tag.extend_from_slice(&body);
        tag
    }

    fn ape(with_header: bool) -> Vec<u8> {
        let mut item = 6u32.to_le_bytes().to_vec();
        item.extend_from_slice(&0u32.to_le_bytes());
        item.extend_from_slice(b"Artist\0Secret");
        let size = (item.len() + 32) as u32;
        let block = |flags: u32| {
            let mut v = b"APETAGEX".to_vec();
            v.extend_from_slice(&2000u32.to_le_bytes());
            v.extend_from_slice(&size.to_le_bytes());
            v.extend_from_slice(&1u32.to_le_bytes());
            v.extend_from_slice(&flags.to_le_bytes());
            v.extend_from_slice(&[0; 8]);
            v
        };
        let mut out = Vec::new();
        if with_header {
            out.extend(block(0xA000_0000));
        }
        out.extend(item);
        out.extend(block(if with_header { 0x8000_0000 } else { 0 }));
        out
    }

    fn id3v1() -> Vec<u8> {
        let mut t = b"TAGSecret".to_vec();
        t.resize(128, 0);
        t
    }

    fn mp3_frames() -> Vec<u8> {
        let mut f = Vec::new();
        for _ in 0..2 {
            f.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
            f.extend_from_slice(&[0x55; 100]);
        }
        f
    }

    fn mp3_fixture() -> Vec<u8> {
        [id3v24(), mp3_frames(), ape(true), id3v1()].concat()
    }

    #[test]
    fn mp3_keeps_only_frames() {
        assert_eq!(strip(&mp3_fixture()).unwrap(), mp3_frames());
        let other_order = [id3v24(), id3v24(), mp3_frames(), id3v1(), ape(false)].concat();
        assert_eq!(strip(&other_order).unwrap(), mp3_frames());
        let leading_ape = [ape(true), mp3_frames()].concat();
        assert_eq!(strip(&leading_ape).unwrap(), mp3_frames());
        assert_eq!(strip(&mp3_frames()).unwrap(), mp3_frames());
    }

    #[test]
    fn mp3_rejects_garbage_after_tags() {
        let bad = [id3v24(), b"junk".to_vec()].concat();
        assert_eq!(strip(&bad), Err(Error::Malformed));
        let mut huge = id3v24();
        huge[6..10].copy_from_slice(&[0x7F; 4]);
        assert_eq!(strip(&huge), Err(Error::Malformed));
        let mut ape_huge = [mp3_frames(), ape(false)].concat();
        let n = ape_huge.len();
        ape_huge[n - 20..n - 16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(strip(&ape_huge), Err(Error::Malformed));
    }

    // ---- FLAC ---------------------------------------------------------------------------

    fn flac_block(typ: u8, body: &[u8]) -> Vec<u8> {
        let n = body.len();
        let mut v = vec![typ, (n >> 16) as u8, (n >> 8) as u8, n as u8];
        v.extend_from_slice(body);
        v
    }

    fn flac_frames() -> Vec<u8> {
        let mut f = vec![0xFF, 0xF8, 0x69, 0x08];
        f.extend((0..100u8).map(|i| i.wrapping_mul(7)));
        f
    }

    fn flac_fixture() -> Vec<u8> {
        let mut comment = 4u32.to_le_bytes().to_vec();
        comment.extend_from_slice(b"test");
        comment.extend_from_slice(&1u32.to_le_bytes());
        comment.extend_from_slice(&13u32.to_le_bytes());
        comment.extend_from_slice(b"ARTIST=Secret");
        [
            b"fLaC".to_vec(),
            flac_block(0, &[0x11; 34]),
            flac_block(4, &comment),
            flac_block(6, &[0xCC; 200]),
            flac_block(1, &[0; 50]),
            flac_block(0x80 | 3, &[0x22; 18]),
            flac_frames(),
        ]
        .concat()
    }

    #[test]
    fn flac_keeps_streaminfo_and_seektable() {
        let want = [
            b"fLaC".to_vec(),
            flac_block(0, &[0x11; 34]),
            flac_block(0x80 | 3, &[0x22; 18]),
            flac_frames(),
        ]
        .concat();
        assert_eq!(strip(&flac_fixture()).unwrap(), want);
        let only_info = [b"fLaC".to_vec(), flac_block(0, &[0x11; 34]), flac_block(0x80 | 4, b"xx"), flac_frames()].concat();
        let want = [b"fLaC".to_vec(), flac_block(0x80, &[0x11; 34]), flac_frames()].concat();
        assert_eq!(strip(&only_info).unwrap(), want);
    }

    #[test]
    fn flac_rejects_bad_blocks() {
        let mut past_eof = [b"fLaC".to_vec(), flac_block(0, &[0x11; 34])].concat();
        past_eof.extend_from_slice(&[0x84, 0xFF, 0xFF, 0xFF, 1, 2]);
        assert_eq!(strip(&past_eof), Err(Error::Malformed));
        let no_info = [b"fLaC".to_vec(), flac_block(0x84, b"xx"), flac_frames()].concat();
        assert_eq!(strip(&no_info), Err(Error::Malformed));
    }

    // ---- WAV ----------------------------------------------------------------------------

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = id.to_vec();
        v.extend_from_slice(&(body.len() as u32).to_le_bytes());
        v.extend_from_slice(body);
        if body.len() % 2 == 1 {
            v.push(0);
        }
        v
    }

    fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body = chunks.concat();
        let mut v = b"RIFF".to_vec();
        v.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        v.extend_from_slice(b"WAVE");
        v.extend(body);
        v
    }

    fn fmt_chunk() -> Vec<u8> {
        chunk(b"fmt ", &[1, 0, 1, 0, 0x40, 0x1F, 0, 0, 0x80, 0x3E, 0, 0, 2, 0, 16, 0])
    }

    fn wav_fixture() -> Vec<u8> {
        riff(&[
            fmt_chunk(),
            chunk(b"LIST", b"INFOIART\x07\0\0\0Secret\0"),
            chunk(b"id3 ", b"ID3\x04\0\0\0\0\0\0\0"),
            chunk(b"data", &[1, 2, 3, 4, 5, 6, 7]),
        ])
    }

    #[test]
    fn wav_keeps_only_fmt_and_data() {
        let out = strip(&wav_fixture()).unwrap();
        assert_eq!(out, riff(&[fmt_chunk(), chunk(b"data", &[1, 2, 3, 4, 5, 6, 7])]));
        assert_eq!(u32_le(&out, 4).unwrap() as usize, out.len() - 8);
        assert!(!out.windows(6).any(|w| w == b"Secret"));
    }

    #[test]
    fn wav_rejects_bad_chunks() {
        let mut past_eof = riff(&[fmt_chunk(), chunk(b"data", &[1, 2])]);
        let n = past_eof.len();
        past_eof[n - 6..n - 2].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        assert_eq!(strip(&past_eof), Err(Error::Malformed));
        assert_eq!(strip(&riff(&[fmt_chunk()])), Err(Error::Malformed));
        assert_eq!(strip(&riff(&[chunk(b"data", &[0; 4])])), Err(Error::Malformed));
    }

    // ---- Ogg ----------------------------------------------------------------------------

    fn page(flags: u8, granule: u64, serial: u32, seq: u32, segs: &[u8], body: &[u8]) -> Vec<u8> {
        let mut p = b"OggS\0".to_vec();
        p.push(flags);
        p.extend_from_slice(&granule.to_le_bytes());
        p.extend_from_slice(&serial.to_le_bytes());
        p.extend_from_slice(&seq.to_le_bytes());
        p.extend_from_slice(&[0; 4]);
        p.push(segs.len() as u8);
        p.extend_from_slice(segs);
        p.extend_from_slice(body);
        let crc = ogg_crc(&p);
        p[22..26].copy_from_slice(&crc.to_le_bytes());
        p
    }

    /// Laces packets into pages of at most `max_segs` segments: (continued, segments, body).
    fn lay(packets: &[&[u8]], max_segs: usize) -> Vec<(bool, Vec<u8>, Vec<u8>)> {
        let mut segs: Vec<(u8, bool)> = Vec::new();
        let mut data = Vec::new();
        for p in packets {
            data.extend_from_slice(p);
            let mut starts = true;
            for _ in 0..p.len() / 255 {
                segs.push((255, starts));
                starts = false;
            }
            segs.push(((p.len() % 255) as u8, starts));
        }
        let mut off = 0;
        segs.chunks(max_segs)
            .map(|c| {
                let n: usize = c.iter().map(|s| s.0 as usize).sum();
                let body = data[off..off + n].to_vec();
                off += n;
                (!c[0].1, c.iter().map(|s| s.0).collect(), body)
            })
            .collect()
    }

    const SERIAL: u32 = 0x1234_5678;

    fn ogg_file(ident: &[u8], headers: &[&[u8]], header_max_segs: usize, audio: &[Vec<Vec<u8>>]) -> Vec<u8> {
        let (_, segs, body) = lay(&[ident], 255).remove(0);
        let mut f = page(OGG_BOS, 0, SERIAL, 0, &segs, &body);
        let mut seq = 1;
        for (cont, segs, body) in lay(headers, header_max_segs) {
            f.extend(page(cont as u8, 0, SERIAL, seq, &segs, &body));
            seq += 1;
        }
        for (i, packets) in audio.iter().enumerate() {
            let refs: Vec<&[u8]> = packets.iter().map(|p| p.as_slice()).collect();
            let mut laid = lay(&refs, 255);
            assert_eq!(laid.len(), 1);
            let (_, segs, body) = laid.remove(0);
            let flags = if i + 1 == audio.len() { OGG_EOS } else { 0 };
            f.extend(page(flags, (i as u64 + 1) * 1000, SERIAL, seq, &segs, &body));
            seq += 1;
        }
        f
    }

    /// Every page's sequence number and every packet; panics on a bad page or CRC.
    fn read_ogg(b: &[u8]) -> (Vec<u32>, Vec<Vec<u8>>) {
        let (mut seqs, mut packets, mut cur) = (Vec::new(), Vec::new(), Vec::new());
        let mut pos = 0;
        while pos < b.len() {
            let p = parse_page(b, pos).expect("valid page with a valid CRC");
            seqs.push(u32_le(b, p.start + 18).unwrap());
            let mut off = p.body;
            for &s in &b[p.start + OGG_HEADER..p.body] {
                cur.extend_from_slice(&b[off..off + s as usize]);
                off += s as usize;
                if s < 255 {
                    packets.push(std::mem::take(&mut cur));
                }
            }
            pos = p.end;
        }
        (seqs, packets)
    }

    fn comment(magic: &[u8], vendor: &[u8], comments: &[&[u8]], framing: bool) -> Vec<u8> {
        let mut c = magic.to_vec();
        c.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        c.extend_from_slice(vendor);
        c.extend_from_slice(&(comments.len() as u32).to_le_bytes());
        for x in comments {
            c.extend_from_slice(&(x.len() as u32).to_le_bytes());
            c.extend_from_slice(x);
        }
        if framing {
            c.push(1);
        }
        c
    }

    fn audio_packets() -> Vec<Vec<Vec<u8>>> {
        vec![vec![vec![1; 50], vec![2; 300]], vec![vec![3; 10]]]
    }

    const VORBIS_VENDOR: &[u8] = b"Xiph.Org libVorbis I 20200704";

    fn vorbis_parts() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let mut ident = b"\x01vorbis".to_vec();
        ident.resize(30, 0x42);
        let cover = [b"COVER=".to_vec(), vec![b'A'; 520]].concat();
        let comment = comment(b"\x03vorbis", VORBIS_VENDOR, &[b"ARTIST=Secret", &cover], true);
        let mut setup = b"\x05vorbis".to_vec();
        setup.resize(100, 0x77);
        (ident, comment, setup)
    }

    fn vorbis_fixture() -> Vec<u8> {
        let (ident, comment, setup) = vorbis_parts();
        // Comment is 592 bytes (255, 255, 82): with two segments per page it spans two pages
        // and its tail shares the second page with the setup packet.
        assert!((511..765).contains(&comment.len()));
        ogg_file(&ident, &[&comment, &setup], 2, &audio_packets())
    }

    const OPUS_VENDOR: &[u8] = b"libopus 1.4";

    fn opus_parts() -> (Vec<u8>, Vec<u8>) {
        let mut ident = b"OpusHead".to_vec();
        ident.extend_from_slice(&[1, 2, 0x38, 1, 0x80, 0xBB, 0, 0, 0, 0, 0]);
        (ident, comment(b"OpusTags", OPUS_VENDOR, &[b"ARTIST=Secret"], false))
    }

    fn opus_fixture() -> Vec<u8> {
        let (ident, tags) = opus_parts();
        ogg_file(&ident, &[&tags], 255, &audio_packets())
    }

    fn check_ogg(input: &[u8], out: &[u8], expected: Vec<Vec<u8>>, vendor: &[u8]) {
        assert!(!out.windows(6).any(|w| w == b"Secret"));
        assert!(out.windows(vendor.len()).any(|w| w == vendor));
        let (seqs, packets) = read_ogg(out);
        assert_eq!(seqs, (0..seqs.len() as u32).collect::<Vec<_>>());
        assert_eq!(packets, expected);
        // The identification page is unchanged.
        let first = parse_page(input, 0).unwrap();
        assert_eq!(&out[..first.end], &input[..first.end]);
        assert!(out.len() < input.len());
    }

    #[test]
    fn vorbis_comment_is_emptied() {
        let input = vorbis_fixture();
        let out = strip(&input).unwrap();
        let (ident, _, setup) = vorbis_parts();
        let empty = comment(b"\x03vorbis", VORBIS_VENDOR, &[], true);
        let mut expected = vec![ident, empty, setup];
        expected.extend(audio_packets().into_iter().flatten());
        check_ogg(&input, &out, expected, VORBIS_VENDOR);
        // Input had 5 pages (ident, 2 header, 2 audio); output packs the headers on one.
        assert_eq!(read_ogg(&out).0.len(), 4);
    }

    #[test]
    fn opus_tags_are_emptied() {
        let input = opus_fixture();
        let out = strip(&input).unwrap();
        let (ident, _) = opus_parts();
        let empty = comment(b"OpusTags", OPUS_VENDOR, &[], false);
        let mut expected = vec![ident, empty];
        expected.extend(audio_packets().into_iter().flatten());
        check_ogg(&input, &out, expected, OPUS_VENDOR);
    }

    #[test]
    fn ogg_large_header_is_repaginated() {
        // A setup packet longer than 255 segments must be split over continued pages.
        let (ident, comment, _) = vorbis_parts();
        let mut setup = b"\x05vorbis".to_vec();
        setup.resize(255 * 300 + 7, 0x66);
        let input = ogg_file(&ident, &[&comment, &setup], 255, &audio_packets());
        let out = strip(&input).unwrap();
        let empty = super::tests::comment(b"\x03vorbis", VORBIS_VENDOR, &[], true);
        let mut expected = vec![ident, empty, setup];
        expected.extend(audio_packets().into_iter().flatten());
        check_ogg(&input, &out, expected, VORBIS_VENDOR);
        let second = parse_page(&out, parse_page(&out, 0).unwrap().end).unwrap();
        let third = parse_page(&out, second.end).unwrap();
        assert_eq!(second.flags & OGG_CONTINUED, 0);
        assert_eq!(third.flags & OGG_CONTINUED, OGG_CONTINUED);
    }

    #[test]
    fn ogg_rejects_second_stream_and_bad_crc() {
        let input = vorbis_fixture();
        let first = parse_page(&input, 0).unwrap();
        let other = page(OGG_BOS, 0, SERIAL + 1, 0, &[30], &[0x42; 30]);
        let two = [&input[..first.end], &other, &input[first.end..]].concat();
        assert_eq!(strip(&two), Err(Error::Unsupported));

        let mut bad = opus_fixture();
        let n = bad.len();
        bad[n - 1] ^= 0x01;
        assert_eq!(strip(&bad), Err(Error::Malformed));

        // Audio data sharing a page with the last header packet.
        let (ident, tags) = opus_parts();
        let shared = ogg_file(&ident, &[&tags, &[9; 20]], 255, &[]);
        assert_eq!(strip(&shared), Err(Error::Unsupported));

        let flac_in_ogg = ogg_file(b"\x7fFLAC\x01\x00", &[b"x"], 255, &[]);
        assert_eq!(strip(&flac_in_ogg), Err(Error::Unsupported));
    }

    // ---- Hostile input ------------------------------------------------------------------

    #[test]
    fn unsupported_and_empty() {
        assert!(strip(&[]).is_err());
        assert_eq!(strip(b"\0\0\0\x20ftypM4A \0\0\0\0"), Err(Error::Unsupported));
        assert_eq!(strip(&[0x1A, 0x45, 0xDF, 0xA3, 0, 0, 0, 0]), Err(Error::Unsupported));
        assert_eq!(strip(&[0xFF, 0xF1, 0x50, 0x80]), Err(Error::Unsupported));
    }

    #[test]
    fn truncated_prefixes_never_panic() {
        for f in [mp3_fixture(), flac_fixture(), wav_fixture(), vorbis_fixture(), opus_fixture()] {
            for n in 0..f.len() {
                let _ = strip(&f[..n]);
            }
        }
    }
}
