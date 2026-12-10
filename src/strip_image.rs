// SPDX-License-Identifier: GPL-3.0-or-later
//! Lossless picture metadata removal: JPEG, PNG, WebP and GIF are rewritten without their
//! metadata segments while every pixel byte is copied verbatim. Input is untrusted, so every
//! read is bounds-checked and nothing panics. This file is also `#[path]`-included into the
//! sandboxed media helper, so it uses `std` only.
#![allow(dead_code)]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Unsupported,
    Malformed,
}

pub const MAX_INPUT: usize = 128 * 1024 * 1024;

/// Returns the same image with metadata removed. Detects the format from magic bytes.
pub fn strip(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    if bytes.len() > MAX_INPUT {
        return Err(Error::Malformed);
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        strip_jpeg(bytes)
    } else if bytes.starts_with(PNG_SIGNATURE) {
        strip_png(bytes)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        strip_webp(bytes)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        strip_gif(bytes)
    } else {
        Err(Error::Unsupported)
    }
}

/// EXIF orientation (1..=8) of a JPEG, if any; 1 when absent.
pub fn jpeg_orientation(bytes: &[u8]) -> u16 {
    if bytes.len() > MAX_INPUT || !bytes.starts_with(&[0xff, 0xd8]) {
        return 1;
    }
    let mut found = None;
    let _ = walk_jpeg(bytes, |marker, segment| {
        if found.is_none() && marker == 0xe1 {
            found = exif_orientation(segment);
        }
    });
    found.unwrap_or(1)
}

fn get_u16(bytes: &[u8], at: usize, little: bool) -> Option<u16> {
    let b: [u8; 2] = bytes.get(at..at.checked_add(2)?)?.try_into().ok()?;
    Some(if little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
}

fn get_u32(bytes: &[u8], at: usize, little: bool) -> Option<u32> {
    let b: [u8; 4] = bytes.get(at..at.checked_add(4)?)?.try_into().ok()?;
    Some(if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
}

// ---------------------------------------------------------------------------------------------
// JPEG

/// Walk the marker segments of a JPEG up to the first SOS. `f` gets each marker and the whole
/// segment (from its 0xFF up to the end of its payload). Returns the offset of the SOS marker,
/// or `None` when an EOI came first.
fn walk_jpeg(bytes: &[u8], mut f: impl FnMut(u8, &[u8])) -> Result<Option<usize>, Error> {
    let mut at = 2usize;
    loop {
        if *bytes.get(at).ok_or(Error::Malformed)? != 0xff {
            return Err(Error::Malformed);
        }
        // Fill bytes: any run of 0xFF before the marker byte.
        while bytes.get(at + 1) == Some(&0xff) {
            at += 1;
        }
        let marker = *bytes.get(at + 1).ok_or(Error::Malformed)?;
        match marker {
            0x00 => return Err(Error::Malformed),
            0xda => return Ok(Some(at)),
            0xd9 => {
                f(marker, &bytes[at..at + 2]);
                return Ok(None);
            }
            // Standalone markers without a length field.
            0x01 | 0xd0..=0xd7 => {
                f(marker, &bytes[at..at + 2]);
                at += 2;
            }
            _ => {
                let len = get_u16(bytes, at + 2, false).ok_or(Error::Malformed)? as usize;
                if len < 2 {
                    return Err(Error::Malformed);
                }
                let end = at + 2 + len;
                let segment = bytes.get(at..end).ok_or(Error::Malformed)?;
                f(marker, segment);
                at = end;
            }
        }
    }
}

fn keep_jpeg_segment(marker: u8, segment: &[u8]) -> bool {
    let payload = segment.get(4..).unwrap_or(&[]);
    match marker {
        0xe0 => payload.starts_with(b"JFIF\0"),
        0xe2 => payload.starts_with(b"ICC_PROFILE\0"),
        0xee => payload.starts_with(b"Adobe"),
        0xe1 | 0xe3..=0xed | 0xef => false,
        0xfe => false,
        _ => true,
    }
}

/// Orientation from an APP1 segment (marker and length included), read from IFD0 only.
fn exif_orientation(segment: &[u8]) -> Option<u16> {
    let payload = segment.get(4..)?;
    let tiff = payload.strip_prefix(b"Exif\0\0")?;
    let little = match tiff.get(0..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    if get_u16(tiff, 2, little)? != 42 {
        return None;
    }
    let ifd = get_u32(tiff, 4, little)? as usize;
    let count = get_u16(tiff, ifd, little)? as usize;
    for i in 0..count {
        let entry = ifd.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
        let tag = get_u16(tiff, entry, little)?;
        if tag == 0x0112 {
            if get_u16(tiff, entry + 2, little)? != 3 {
                return None;
            }
            let value = get_u16(tiff, entry + 8, little)?;
            return (1..=8).contains(&value).then_some(value);
        }
    }
    None
}

fn minimal_orientation_app1(orientation: u16) -> Vec<u8> {
    let mut v = vec![0xff, 0xe1, 0x00, 0x22];
    v.extend_from_slice(b"Exif\0\0");
    v.extend_from_slice(b"MM\0\x2a\0\0\0\x08");
    v.extend_from_slice(&[0x00, 0x01]); // one entry
    v.extend_from_slice(&[0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01]);
    v.extend_from_slice(&orientation.to_be_bytes());
    v.extend_from_slice(&[0x00, 0x00]);
    v.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // no next IFD
    v
}

fn strip_jpeg(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&[0xff, 0xd8]);
    let mut orientation = None;
    let mut insert_at = 2usize;
    let mut first = true;
    let sos = walk_jpeg(bytes, |marker, segment| {
        let keep = keep_jpeg_segment(marker, segment);
        if marker == 0xe1 && orientation.is_none() {
            orientation = exif_orientation(segment);
        }
        if keep {
            out.extend_from_slice(segment);
        }
        if first && keep && marker == 0xe0 {
            insert_at = out.len();
        }
        first = false;
    })?;
    if let Some(sos) = sos {
        copy_jpeg_scans(bytes, sos, &mut out)?;
    }
    if let Some(o) = orientation.filter(|o| (2..=8).contains(o)) {
        let app1 = minimal_orientation_app1(o);
        out.splice(insert_at..insert_at, app1);
    }
    Ok(out)
}

/// Copy from the first SOS marker (at `at`) up to and including EOI. Entropy-coded data is
/// copied as is; segments between scans follow `keep_jpeg_segment`, and anything after EOI
/// (motion-photo videos, vendor trailers) is dropped. No EOI means a truncated file.
fn copy_jpeg_scans(bytes: &[u8], mut at: usize, out: &mut Vec<u8>) -> Result<(), Error> {
    // `at` always points at the 0xFF of a marker here.
    loop {
        let marker = *bytes.get(at + 1).ok_or(Error::Malformed)?;
        match marker {
            0xd9 => {
                out.extend_from_slice(&[0xff, 0xd9]);
                return Ok(());
            }
            0x00 => return Err(Error::Malformed),
            0x01 | 0xd0..=0xd7 => {
                out.extend_from_slice(&bytes[at..at + 2]);
                at += 2;
            }
            _ => {
                let len = get_u16(bytes, at + 2, false).ok_or(Error::Malformed)? as usize;
                if len < 2 {
                    return Err(Error::Malformed);
                }
                let end = at + 2 + len;
                let segment = bytes.get(at..end).ok_or(Error::Malformed)?;
                if keep_jpeg_segment(marker, segment) {
                    out.extend_from_slice(segment);
                }
                at = end;
            }
        }
        // Entropy-coded data up to the next real marker.
        let start = at;
        loop {
            let ff = bytes
                .get(at..)
                .and_then(|rest| rest.iter().position(|&b| b == 0xff))
                .ok_or(Error::Malformed)?;
            let mut j = at + ff + 1;
            while bytes.get(j) == Some(&0xff) {
                j += 1;
            }
            let next = *bytes.get(j).ok_or(Error::Malformed)?;
            if next == 0x00 || (0xd0..=0xd7).contains(&next) {
                at = j + 1;
            } else {
                // Copy the data, drop fill bytes, and handle the marker at `j - 1`.
                out.extend_from_slice(&bytes[start..at + ff]);
                at = j - 1;
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// PNG

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

fn strip_png(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(PNG_SIGNATURE);
    let mut at = PNG_SIGNATURE.len();
    while at < bytes.len() {
        let len = get_u32(bytes, at, false).ok_or(Error::Malformed)? as usize;
        let kind = bytes.get(at + 4..at + 8).ok_or(Error::Malformed)?;
        let end = len
            .checked_add(12)
            .and_then(|n| n.checked_add(at))
            .ok_or(Error::Malformed)?;
        let chunk = bytes.get(at..end).ok_or(Error::Malformed)?;
        if !matches!(kind, b"tEXt" | b"zTXt" | b"iTXt" | b"eXIf" | b"tIME") {
            out.extend_from_slice(chunk);
        }
        if kind == b"IEND" {
            return Ok(out);
        }
        at = end;
    }
    Err(Error::Malformed)
}

// ---------------------------------------------------------------------------------------------
// WebP

fn strip_webp(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let riff = get_u32(bytes, 4, true).ok_or(Error::Malformed)? as usize;
    let limit = riff.saturating_add(8).min(bytes.len());
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(b"RIFF\0\0\0\0WEBP");
    let mut at = 12usize;
    while at < limit {
        let fourcc = bytes.get(at..at + 4).ok_or(Error::Malformed)?;
        let size = get_u32(bytes, at + 4, true).ok_or(Error::Malformed)? as usize;
        let data_end = at
            .checked_add(8)
            .and_then(|n| n.checked_add(size))
            .ok_or(Error::Malformed)?;
        if data_end > limit {
            return Err(Error::Malformed);
        }
        // A missing pad byte on the last chunk is tolerated and written as zero.
        let padded_end = (data_end + (size & 1)).min(limit);
        if !matches!(fourcc, b"EXIF" | b"XMP ") {
            let start = out.len();
            out.extend_from_slice(&bytes[at..padded_end]);
            if size & 1 == 1 && padded_end == data_end {
                out.push(0);
            }
            if fourcc == b"VP8X" && size >= 1 {
                out[start + 8] &= !0x0c;
            }
        }
        at = data_end + (size & 1);
    }
    let riff_size = u32::try_from(out.len() - 8).map_err(|_| Error::Malformed)?;
    out[4..8].copy_from_slice(&riff_size.to_le_bytes());
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// GIF

/// Offset just past the terminator of the data sub-blocks starting at `at`.
fn skip_sub_blocks(bytes: &[u8], mut at: usize) -> Result<usize, Error> {
    loop {
        let size = *bytes.get(at).ok_or(Error::Malformed)? as usize;
        at += 1;
        if size == 0 {
            return Ok(at);
        }
        at += size;
        if at > bytes.len() {
            return Err(Error::Malformed);
        }
    }
}

fn color_table_len(packed: u8) -> usize {
    if packed & 0x80 != 0 {
        3 << ((packed & 0x07) + 1)
    } else {
        0
    }
}

fn strip_gif(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let packed = *bytes.get(10).ok_or(Error::Malformed)?;
    let mut at = 13 + color_table_len(packed);
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(bytes.get(..at).ok_or(Error::Malformed)?);
    loop {
        match *bytes.get(at).ok_or(Error::Malformed)? {
            0x21 => {
                let label = *bytes.get(at + 1).ok_or(Error::Malformed)?;
                let end = skip_sub_blocks(bytes, at + 2)?;
                let keep = match label {
                    0xfe => false,
                    0xff => {
                        bytes.get(at + 2) == Some(&11)
                            && matches!(
                                bytes.get(at + 3..at + 14),
                                Some(b"NETSCAPE2.0" | b"ANIMEXTS1.0" | b"ICCRGBG1012")
                            )
                    }
                    _ => true,
                };
                if keep {
                    out.extend_from_slice(&bytes[at..end]);
                }
                at = end;
            }
            0x2c => {
                let packed = *bytes.get(at + 9).ok_or(Error::Malformed)?;
                // Descriptor, local color table, LZW minimum code size, then the data.
                let data = at + 10 + color_table_len(packed) + 1;
                if data > bytes.len() {
                    return Err(Error::Malformed);
                }
                let end = skip_sub_blocks(bytes, data)?;
                out.extend_from_slice(&bytes[at..end]);
                at = end;
            }
            0x3b => {
                out.push(0x3b);
                return Ok(out);
            }
            _ => return Err(Error::Malformed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contains(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    fn seg(marker: u8, payload: &[u8]) -> Vec<u8> {
        let len = (payload.len() + 2) as u16;
        let mut v = vec![0xff, marker];
        v.extend_from_slice(&len.to_be_bytes());
        v.extend_from_slice(payload);
        v
    }

    fn exif_ii(orientation: u16) -> Vec<u8> {
        let mut p = b"Exif\0\0".to_vec();
        p.extend_from_slice(b"II*\0\x08\0\0\0");
        p.extend_from_slice(&2u16.to_le_bytes());
        // Orientation, SHORT, count 1.
        p.extend_from_slice(&[0x12, 0x01, 0x03, 0x00, 0x01, 0, 0, 0]);
        p.extend_from_slice(&orientation.to_le_bytes());
        p.extend_from_slice(&[0, 0]);
        // GPS IFD pointer, LONG, count 1, offset 38.
        p.extend_from_slice(&[0x25, 0x88, 0x04, 0x00, 0x01, 0, 0, 0, 38, 0, 0, 0]);
        p.extend_from_slice(&[0, 0, 0, 0]);
        p.extend_from_slice(b"GPSLatitude 48.8584N GPSLongitude 2.2945E");
        p
    }

    /// (file, offset of SOS)
    fn jpeg(orientation: u16) -> (Vec<u8>, usize) {
        let mut v = vec![0xff, 0xd8];
        v.extend(seg(0xe0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"));
        v.extend(seg(0xe1, &exif_ii(orientation)));
        v.extend(seg(
            0xe1,
            b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta xmlns:x='adobe:ns:meta/'>secret</x:xmpmeta>",
        ));
        v.extend(seg(0xed, b"Photoshop 3.0\08BIM\x04\x04caption secret"));
        v.extend(seg(0xfe, b"a comment by somebody"));
        let mut dqt = vec![0u8];
        dqt.extend([1u8; 64]);
        v.extend(seg(0xdb, &dqt));
        v.extend(seg(0xc0, &[8, 0, 16, 0, 16, 1, 1, 0x11, 0]));
        let mut dht = vec![0u8, 1];
        dht.extend([0u8; 15]);
        dht.push(0);
        v.extend(seg(0xc4, &dht));
        // Fill bytes before SOS.
        v.extend([0xff, 0xff]);
        let sos = v.len() + 1;
        v.extend(seg(0xda, &[1, 1, 0, 0, 0x3f, 0]));
        v.extend([0x12, 0x34, 0xff, 0x00, 0x56, 0xff, 0xd9]);
        (v, sos)
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut v = (data.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(data);
        v.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        v
    }

    fn png() -> (Vec<u8>, Vec<u8>) {
        let ihdr = png_chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0]);
        let iccp = png_chunk(b"iCCP", b"sRGB\0\0profile-bytes");
        let idat = png_chunk(b"IDAT", &[0x78, 0x9c, 1, 2, 3]);
        let iend = png_chunk(b"IEND", &[]);
        let mut input = PNG_SIGNATURE.to_vec();
        input.extend(&ihdr);
        input.extend(&iccp);
        input.extend(png_chunk(b"tEXt", b"Author\0secret person"));
        input.extend(png_chunk(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<x:xmpmeta>"));
        input.extend(png_chunk(b"eXIf", b"MM\0*GPSLatitude"));
        input.extend(png_chunk(b"tIME", &[7, 0xea, 12, 10, 1, 2, 3]));
        input.extend(&idat);
        input.extend(&iend);
        input.extend(b"trailing junk");
        let mut expected = PNG_SIGNATURE.to_vec();
        for c in [ihdr, iccp, idat, iend] {
            expected.extend(c);
        }
        (input, expected)
    }

    fn riff_chunk(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut v = fourcc.to_vec();
        v.extend_from_slice(&(data.len() as u32).to_le_bytes());
        v.extend_from_slice(data);
        if data.len() % 2 == 1 {
            v.push(0);
        }
        v
    }

    fn webp() -> Vec<u8> {
        let mut body = b"WEBP".to_vec();
        body.extend(riff_chunk(b"VP8X", &[0x3c, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        body.extend(riff_chunk(b"ICCP", b"icc"));
        body.extend(riff_chunk(b"VP8L", &[0x2f, 0, 0, 0, 0x10]));
        body.extend(riff_chunk(b"EXIF", b"MM\0*GPSLatitude"));
        body.extend(riff_chunk(b"XMP ", b"<x:xmpmeta>secret</x:xmpmeta>"));
        let mut v = b"RIFF".to_vec();
        v.extend_from_slice(&(body.len() as u32).to_le_bytes());
        v.extend(body);
        v
    }

    fn gif() -> (Vec<u8>, Vec<u8>) {
        let head: &[u8] = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff";
        let netscape: &[u8] = b"\x21\xff\x0bNETSCAPE2.0\x03\x01\0\0\0";
        let gce: &[u8] = &[0x21, 0xf9, 4, 0, 0, 0, 0, 0];
        let image: &[u8] = &[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x4c, 0x01, 0];
        let mut input = head.to_vec();
        input.extend(b"\x21\xfe\x0ba commenter\0");
        input.extend(b"\x21\xff\x0bXMP DataXMP\x0c<x:xmpmeta/>\0");
        input.extend(netscape);
        input.extend(gce);
        input.extend(image);
        input.push(0x3b);
        let mut expected = head.to_vec();
        expected.extend(netscape);
        expected.extend(gce);
        expected.extend(image);
        expected.push(0x3b);
        (input, expected)
    }

    #[test]
    fn jpeg_drops_metadata_and_keeps_orientation() {
        let (input, sos) = jpeg(6);
        assert_eq!(jpeg_orientation(&input), 6);
        let out = strip(&input).unwrap();
        for needle in [
            &b"GPSLatitude"[..],
            b"xmpmeta",
            b"http://ns.adobe.com",
            b"8BIM",
            b"Photoshop",
            b"a comment",
            b"II*\0",
        ] {
            assert!(!contains(&out, needle), "{:?} left", String::from_utf8_lossy(needle));
        }
        assert!(out.ends_with(&input[sos..]));
        assert!(contains(&out, b"JFIF\0"));
        // The minimal APP1 comes right after SOI + APP0.
        assert_eq!(&out[20..22], &[0xff, 0xe1]);
        assert_eq!(jpeg_orientation(&out), 6);
        assert!(out.len() <= input.len() + 64);
    }

    #[test]
    fn jpeg_upright_gets_no_app1() {
        let (input, sos) = jpeg(1);
        let out = strip(&input).unwrap();
        assert!(!contains(&out, b"Exif"));
        assert!(!contains(&out, &[0xff, 0xe1]));
        assert!(out.ends_with(&input[sos..]));
        assert_eq!(jpeg_orientation(&out), 1);
    }

    #[test]
    fn jpeg_drops_data_after_eoi() {
        let (clean, _) = jpeg(1);
        let expected = strip(&clean).unwrap();
        let mut input = clean.clone();
        input.extend(b"\0\0\0\x18ftypmp42\0\0\0\0isommp42\0\0\0\x08moov");
        input.extend(b"<x:xmpmeta><GCamera:MotionPhoto>1</GCamera:MotionPhoto></x:xmpmeta>");
        let out = strip(&input).unwrap();
        assert_eq!(out, expected);
        assert!(out.ends_with(&[0xff, 0xd9]));
        assert!(!contains(&out, b"ftyp"));
        assert!(!contains(&out, b"xmpmeta"));
    }

    #[test]
    fn jpeg_progressive_scans_keep_tables_drop_comments() {
        let mut head = vec![0xff, 0xd8];
        head.extend(seg(0xc2, &[8, 0, 16, 0, 16, 1, 1, 0x11, 0]));
        let sos1 = seg(0xda, &[1, 1, 0, 0, 0x3f, 0]);
        // Scan data with a stuffed byte and a restart marker.
        let scan1: &[u8] = &[0x12, 0xff, 0x00, 0x34, 0xff, 0xd3, 0x56];
        let mut dht = vec![0x10u8, 1];
        dht.extend([0u8; 15]);
        dht.push(0);
        let dht = seg(0xc4, &dht);
        let com = seg(0xfe, b"progressive comment");
        let sos2 = seg(0xda, &[1, 1, 0x10, 1, 0x3f, 0]);
        let scan2: &[u8] = &[0x78, 0xff, 0x00, 0x9a];
        let mut input = head.clone();
        for part in [&sos1[..], scan1, &dht, &com, &sos2, scan2, &[0xff, 0xd9]] {
            input.extend_from_slice(part);
        }
        let out = strip(&input).unwrap();
        let mut expected = head;
        for part in [&sos1[..], scan1, &dht, &sos2, scan2, &[0xff, 0xd9]] {
            expected.extend_from_slice(part);
        }
        assert_eq!(out, expected);
        assert!(!contains(&out, b"progressive comment"));
        // Without EOI the file is truncated.
        assert_eq!(strip(&input[..input.len() - 2]), Err(Error::Malformed));
    }

    #[test]
    fn png_drops_text_chunks() {
        let (input, expected) = png();
        assert_eq!(strip(&input).unwrap(), expected);
    }

    #[test]
    fn webp_drops_exif_and_xmp() {
        let out = strip(&webp()).unwrap();
        assert!(!contains(&out, b"EXIF"));
        assert!(!contains(&out, b"XMP "));
        assert!(!contains(&out, b"GPSLatitude"));
        assert!(!contains(&out, b"xmpmeta"));
        assert_eq!(out[20], 0x30);
        assert!(contains(&out, b"ICCP\x03\0\0\0icc\0"));
        assert!(contains(&out, b"VP8L"));
        assert_eq!(u32::from_le_bytes(out[4..8].try_into().unwrap()) as usize, out.len() - 8);
    }

    #[test]
    fn gif_keeps_only_loop_extension() {
        let (input, expected) = gif();
        assert_eq!(strip(&input).unwrap(), expected);
    }

    #[test]
    fn hostile_inputs_never_panic() {
        assert_eq!(strip(&[]), Err(Error::Unsupported));
        assert_eq!(jpeg_orientation(&[]), 1);
        let fixtures = [jpeg(6).0, jpeg(1).0, png().0, webp(), gif().0];
        for f in &fixtures {
            for n in 0..=f.len() {
                let _ = strip(&f[..n]);
                let _ = jpeg_orientation(&f[..n]);
            }
        }
        // Segment length past EOF.
        assert_eq!(strip(&[0xff, 0xd8, 0xff, 0xe1, 0xff, 0xff, 1, 2, 3]), Err(Error::Malformed));
        // PNG chunk length 0xFFFFFFFF.
        let mut p = PNG_SIGNATURE.to_vec();
        p.extend([0xff, 0xff, 0xff, 0xff]);
        p.extend(b"IDAT\0\0\0\0");
        assert_eq!(strip(&p), Err(Error::Malformed));
        // Missing IEND.
        let (png_in, _) = png();
        let cut = png_in.len() - b"trailing junk".len() - 12;
        assert_eq!(strip(&png_in[..cut]), Err(Error::Malformed));
        // WebP chunk size past EOF.
        let mut w = webp();
        w[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(strip(&w), Err(Error::Malformed));
    }
}
