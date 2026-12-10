#![allow(dead_code)]

//! Decides from the first bytes of an MP4/MOV download whether its `moov` box
//! comes after `mdat`, and where the tail starts.

/// Bytes of the head walked at most.
pub const WALK_LIMIT: usize = 64 * 1024;
/// Largest tail fetched.
pub const MAX_TAIL: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// `moov` (or `moof`) comes before any `mdat`: plays from the start, no tail.
    MoovFirst,
    /// `mdat` comes first; the tail to fetch starts at this byte offset.
    Tail(u64),
    /// More head bytes are needed to decide.
    NeedMore,
    /// No tail request: not MP4, malformed, mdat runs to EOF, nothing after mdat, tail too big.
    NoTail,
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

/// Walks the top-level boxes of `head` (a prefix of a file of `total` bytes).
pub fn layout(head: &[u8], total: u64) -> Layout {
    // Only the first WALK_LIMIT bytes are ever considered.
    let walk = &head[..head.len().min(WALK_LIMIT)];
    let limit = WALK_LIMIT as u64;
    let mut offset: u64 = 0;
    loop {
        if offset >= limit || offset >= total {
            return Layout::NoTail;
        }
        let off = offset as usize;

        // Basic 8-byte header.
        if off + 8 > WALK_LIMIT {
            return Layout::NoTail;
        }
        if off + 8 > walk.len() {
            return Layout::NeedMore;
        }
        let size32 = be32(&walk[off..off + 4]);
        let typ = &walk[off + 4..off + 8];

        // Box size: 0 means "to end of file", 1 means a 64-bit largesize follows.
        let box_size: u64 = if size32 == 1 {
            if off + 16 > WALK_LIMIT {
                return Layout::NoTail;
            }
            if off + 16 > walk.len() {
                return Layout::NeedMore;
            }
            let largesize = be64(&walk[off + 8..off + 16]);
            if largesize < 16 {
                return Layout::NoTail;
            }
            largesize
        } else if size32 == 0 {
            0
        } else if size32 < 8 {
            return Layout::NoTail;
        } else {
            size32 as u64
        };

        if typ == b"moov" || typ == b"moof" {
            return Layout::MoovFirst;
        }

        if typ == b"mdat" {
            if size32 == 0 {
                return Layout::NoTail;
            }
            let end = match offset.checked_add(box_size) {
                Some(end) => end,
                None => return Layout::NoTail,
            };
            if end >= total {
                return Layout::NoTail;
            }
            if total - end > MAX_TAIL {
                return Layout::NoTail;
            }
            return Layout::Tail(end);
        }

        if !matches!(typ, b"ftyp" | b"wide" | b"free" | b"skip" | b"uuid" | b"pnot") {
            return Layout::NoTail;
        }
        if size32 == 0 {
            return Layout::NoTail;
        }
        let end = match offset.checked_add(box_size) {
            Some(end) => end,
            None => return Layout::NoTail,
        };
        if end > total {
            return Layout::NoTail;
        }
        offset = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a box with a 32-bit size field.
    fn boxed(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((8 + body.len()) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(typ);
        v.extend_from_slice(body);
        v
    }

    /// Builds a box with a 64-bit largesize field.
    fn boxed_large(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = 1u32.to_be_bytes().to_vec();
        v.extend_from_slice(typ);
        v.extend_from_slice(&((16 + body.len()) as u64).to_be_bytes());
        v.extend_from_slice(body);
        v
    }

    /// A bare header with an arbitrary size field.
    fn raw_header(size: u32, typ: &[u8; 4]) -> Vec<u8> {
        let mut v = size.to_be_bytes().to_vec();
        v.extend_from_slice(typ);
        v
    }

    fn ftyp() -> Vec<u8> {
        boxed(b"ftyp", &[0u8; 8])
    }

    fn cat(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    #[test]
    fn mp4_tail_ftyp_mdat_moov_gives_tail() {
        let f = ftyp();
        let m = boxed(b"mdat", &[0u8; 100]);
        let mv = boxed(b"moov", &[0u8; 50]);
        let head = cat(&[&f, &m, &mv]);
        let total = head.len() as u64;
        assert_eq!(layout(&head, total), Layout::Tail((f.len() + m.len()) as u64));
    }

    #[test]
    fn mp4_tail_moov_before_mdat_is_moov_first() {
        let f = ftyp();
        let mv = boxed(b"moov", &[0u8; 50]);
        let m = boxed(b"mdat", &[0u8; 100]);
        let head = cat(&[&f, &mv, &m]);
        assert_eq!(layout(&head, head.len() as u64), Layout::MoovFirst);
    }

    #[test]
    fn mp4_tail_fragmented_moof_is_moov_first() {
        let f = ftyp();
        let mf = boxed(b"moof", &[0u8; 16]);
        let head = cat(&[&f, &mf]);
        assert_eq!(layout(&head, 100_000), Layout::MoovFirst);
    }

    #[test]
    fn mp4_tail_wide_and_free_before_mdat_gives_tail() {
        let f = ftyp();
        let w = boxed(b"wide", &[]);
        let fr = boxed(b"free", &[0u8; 8]);
        let m = boxed(b"mdat", &[0u8; 10]);
        let mv = boxed(b"moov", &[0u8; 20]);
        let head = cat(&[&f, &w, &fr, &m, &mv]);
        let expect = (f.len() + w.len() + fr.len() + m.len()) as u64;
        assert_eq!(layout(&head, head.len() as u64), Layout::Tail(expect));
    }

    #[test]
    fn mp4_tail_largesize_mdat_gives_tail_at_correct_offset() {
        let f = ftyp();
        let m = boxed_large(b"mdat", &[0u8; 40]);
        let mv = boxed(b"moov", &[]);
        let head = cat(&[&f, &m, &mv]);
        let total = (f.len() + m.len() + mv.len()) as u64;
        assert_eq!(layout(&head, total), Layout::Tail((f.len() + m.len()) as u64));
    }

    #[test]
    fn mp4_tail_mdat_size_zero_is_no_tail() {
        let mut head = ftyp();
        head.extend_from_slice(&raw_header(0, b"mdat"));
        assert_eq!(layout(&head, 1000), Layout::NoTail);
    }

    #[test]
    fn mp4_tail_mdat_end_past_total_is_no_tail() {
        let f = ftyp();
        let m = boxed(b"mdat", &[0u8; 100]);
        let head = cat(&[&f, &m]);
        let total = (f.len() + m.len() - 1) as u64;
        assert_eq!(layout(&head, total), Layout::NoTail);
    }

    #[test]
    fn mp4_tail_mdat_end_equal_total_is_no_tail() {
        let f = ftyp();
        let m = boxed(b"mdat", &[0u8; 100]);
        let head = cat(&[&f, &m]);
        let total = (f.len() + m.len()) as u64;
        assert_eq!(layout(&head, total), Layout::NoTail);
    }

    #[test]
    fn mp4_tail_larger_than_max_is_no_tail() {
        let f = ftyp();
        let m = boxed(b"mdat", &[]);
        let head = cat(&[&f, &m]);
        let end = (f.len() + m.len()) as u64;
        assert_eq!(layout(&head, end + MAX_TAIL + 1), Layout::NoTail);
        assert_eq!(layout(&head, end + MAX_TAIL), Layout::Tail(end));
    }

    #[test]
    fn mp4_tail_size_three_is_no_tail() {
        let mut head = ftyp();
        head.extend_from_slice(&raw_header(3, b"mdat"));
        head.extend_from_slice(&[0u8; 8]);
        assert_eq!(layout(&head, 1000), Layout::NoTail);
    }

    #[test]
    fn mp4_tail_largesize_below_16_is_no_tail() {
        let mut head = ftyp();
        head.extend_from_slice(&1u32.to_be_bytes());
        head.extend_from_slice(b"mdat");
        head.extend_from_slice(&15u64.to_be_bytes());
        assert_eq!(layout(&head, 1000), Layout::NoTail);
    }

    #[test]
    fn mp4_tail_unknown_first_type_is_no_tail() {
        let head = boxed(b"RIFF", &[0u8; 8]);
        assert_eq!(layout(&head, 1000), Layout::NoTail);
    }

    #[test]
    fn mp4_tail_head_cut_inside_second_header_needs_more() {
        let f = ftyp();
        let mv = boxed(b"moov", &[0u8; 20]);
        let head = cat(&[&f, &mv]);
        assert_eq!(layout(&head[..f.len() + 4], 1000), Layout::NeedMore);
    }

    #[test]
    fn mp4_tail_empty_head_needs_more() {
        assert_eq!(layout(&[], 1000), Layout::NeedMore);
    }

    #[test]
    fn mp4_tail_stepped_box_body_not_needed_in_head() {
        // The free box's body lies beyond the head, so the next header is
        // not visible yet: more bytes are needed, not a verdict.
        let mut head = ftyp();
        head.extend_from_slice(&1000u32.to_be_bytes());
        head.extend_from_slice(b"free");
        assert_eq!(layout(&head, 100_000), Layout::NeedMore);
    }

    #[test]
    fn mp4_tail_offset_overflow_is_no_tail() {
        let mut head = ftyp();
        head.extend_from_slice(&1u32.to_be_bytes());
        head.extend_from_slice(b"mdat");
        head.extend_from_slice(&(u64::MAX - 4).to_be_bytes());
        assert_eq!(layout(&head, u64::MAX), Layout::NoTail);
    }
}
