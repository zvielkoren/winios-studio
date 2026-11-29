//! H.264 bitstream helpers: Annex-B start-code splitting, access-unit assembly and
//! SPS parsing (for the picture dimensions).
//!
//! Everything here is pure and allocation-bounded so it can be fed straight from a
//! socket without risking unbounded memory growth.

use bytes::Bytes;

/// NAL unit type: coded slice of a non-IDR picture.
pub const NAL_SLICE: u8 = 1;
/// NAL unit type: coded slice data partition A.
pub const NAL_SLICE_DPA: u8 = 2;
/// NAL unit type: coded slice of an IDR picture (keyframe).
pub const NAL_IDR: u8 = 5;
/// NAL unit type: supplemental enhancement information.
pub const NAL_SEI: u8 = 6;
/// NAL unit type: sequence parameter set.
pub const NAL_SPS: u8 = 7;
/// NAL unit type: picture parameter set.
pub const NAL_PPS: u8 = 8;
/// NAL unit type: access unit delimiter.
pub const NAL_AUD: u8 = 9;

/// 4-byte Annex-B start code prepended to every emitted NAL unit.
pub const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// Upper bound for a single NAL unit / access unit (a 4K IDR frame is well below this).
pub const MAX_UNIT_BYTES: usize = 16 * 1024 * 1024;

/// NAL unit type of a NAL (first header byte), or `None` for an empty slice.
pub fn nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| b & 0x1f)
}

/// Whether `t` is a VCL (coded slice) NAL unit type.
pub fn is_vcl(t: u8) -> bool {
    (1..=5).contains(&t)
}

/// One complete H.264 access unit (one picture) in Annex-B format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessUnit {
    /// NAL units, each prefixed with `00 00 00 01`.
    pub data: Bytes,
    /// Contains an IDR slice.
    pub keyframe: bool,
    /// RTP timestamp (90 kHz) when the unit came from an RTP stream.
    pub rtp_timestamp: Option<u32>,
}

// ----------------------------------------------------------------------
// Annex-B splitting
// ----------------------------------------------------------------------

/// Find the next `00 00 01` start code at or after `from`; returns the index of its first byte.
fn find_start_code(buf: &[u8], from: usize) -> Option<usize> {
    let mut i = from.checked_add(2)?;
    while i < buf.len() {
        let b = buf[i];
        if b > 1 {
            // Can't be part of a start code; skip ahead.
            i += 3;
        } else if b == 1 && buf[i - 1] == 0 && buf[i - 2] == 0 {
            return Some(i - 2);
        } else {
            i += 1;
        }
    }
    None
}

fn trim_trailing_zeros(nal: &[u8]) -> &[u8] {
    let mut end = nal.len();
    while end > 0 && nal[end - 1] == 0 {
        end -= 1;
    }
    &nal[..end]
}

/// Split a complete Annex-B buffer into NAL units (without start codes).
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let Some(mut start) = find_start_code(data, 0).map(|p| p + 3) else {
        return out;
    };
    loop {
        match find_start_code(data, start) {
            Some(p) => {
                let nal = trim_trailing_zeros(&data[start..p]);
                if !nal.is_empty() {
                    out.push(nal);
                }
                start = p + 3;
            }
            None => {
                let nal = trim_trailing_zeros(&data[start..]);
                if !nal.is_empty() {
                    out.push(nal);
                }
                return out;
            }
        }
    }
}

/// Incremental Annex-B byte-stream splitter.
///
/// Feed arbitrary chunks with [`push`](Self::push); every NAL unit is returned once
/// the *next* start code has been seen. Bytes before the first start code are
/// discarded. A NAL that grows beyond [`MAX_UNIT_BYTES`] without a following start
/// code is dropped (and the splitter resynchronises on the next start code).
#[derive(Debug, Default)]
pub struct AnnexBSplitter {
    buf: Vec<u8>,
    /// Start of the current NAL payload inside `buf`.
    nal_start: Option<usize>,
    /// Position from which to resume scanning for start codes.
    scan_from: usize,
    dropped: u64,
}

impl AnnexBSplitter {
    /// New, empty splitter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of oversized NAL units dropped so far.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Feed bytes; returns the NAL units completed by this chunk.
    pub fn push(&mut self, data: &[u8]) -> Vec<Bytes> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        let mut from = self.scan_from;
        while let Some(p) = find_start_code(&self.buf, from) {
            if let Some(s) = self.nal_start {
                let nal = trim_trailing_zeros(&self.buf[s..p]);
                if !nal.is_empty() {
                    out.push(Bytes::copy_from_slice(nal));
                }
            }
            self.nal_start = Some(p + 3);
            from = p + 3;
        }

        // Compact: keep only the in-progress NAL (or the last two bytes, which may be
        // the beginning of a start code split across chunks).
        let keep_from = match self.nal_start {
            Some(s) => s,
            None => self.buf.len().saturating_sub(2),
        };
        // Resume scanning two bytes back so straddling start codes are found.
        let resume = self.buf.len().saturating_sub(2).max(keep_from);
        self.buf.drain(..keep_from);
        self.scan_from = resume - keep_from;
        if let Some(s) = self.nal_start.as_mut() {
            *s -= keep_from;
        }

        if self.nal_start.is_some() && self.buf.len() > MAX_UNIT_BYTES {
            tracing::warn!(bytes = self.buf.len(), "dropping oversized H.264 NAL unit");
            self.dropped += 1;
            let tail = self.buf.len().saturating_sub(2);
            self.buf.drain(..tail);
            self.nal_start = None;
            self.scan_from = 0;
        }
        out
    }

    /// Return the trailing NAL unit (end of stream) and reset.
    pub fn flush(&mut self) -> Option<Bytes> {
        let nal = self
            .nal_start
            .take()
            .map(|s| Bytes::copy_from_slice(trim_trailing_zeros(&self.buf[s..])));
        self.buf.clear();
        self.scan_from = 0;
        nal.filter(|n| !n.is_empty())
    }
}

// ----------------------------------------------------------------------
// Access unit assembly (ITU-T H.264 §7.4.1.2.3)
// ----------------------------------------------------------------------

/// Groups a sequence of NAL units into access units.
///
/// A new access unit starts, once the current one contains a VCL NAL, at an AUD,
/// SPS, PPS, SEI or reserved 14..=18 NAL, or at a slice whose `first_mb_in_slice`
/// is 0.
#[derive(Debug, Default)]
pub struct AccessUnitAssembler {
    cur: Vec<u8>,
    has_vcl: bool,
    keyframe: bool,
}

impl AccessUnitAssembler {
    /// New, empty assembler.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one NAL unit (without start code). Returns the previous access unit when
    /// this NAL begins a new one.
    pub fn push(&mut self, nal: &[u8]) -> Option<AccessUnit> {
        let t = nal_type(nal)?;
        let first_slice_of_picture = matches!(t, NAL_SLICE | NAL_SLICE_DPA | NAL_IDR)
            && nal.get(1).is_some_and(|b| b & 0x80 != 0);
        let starts_new = self.has_vcl
            && (matches!(t, NAL_SEI | NAL_SPS | NAL_PPS | NAL_AUD | 14..=18)
                || first_slice_of_picture);
        let out = if starts_new { self.take() } else { None };

        if self.cur.len() + nal.len() + START_CODE.len() > MAX_UNIT_BYTES {
            tracing::warn!("dropping oversized H.264 access unit");
            self.reset();
            return out;
        }
        self.cur.extend_from_slice(&START_CODE);
        self.cur.extend_from_slice(nal);
        if is_vcl(t) {
            self.has_vcl = true;
        }
        if t == NAL_IDR {
            self.keyframe = true;
        }
        out
    }

    /// Return the buffered access unit (end of stream), if it contains a picture.
    pub fn flush(&mut self) -> Option<AccessUnit> {
        self.take()
    }

    fn take(&mut self) -> Option<AccessUnit> {
        let au = if self.has_vcl {
            Some(AccessUnit {
                data: Bytes::from(std::mem::take(&mut self.cur)),
                keyframe: self.keyframe,
                rtp_timestamp: None,
            })
        } else {
            None
        };
        self.reset();
        au
    }

    fn reset(&mut self) {
        self.cur.clear();
        self.has_vcl = false;
        self.keyframe = false;
    }
}

// ----------------------------------------------------------------------
// SPS parsing
// ----------------------------------------------------------------------

/// Big-endian bit reader over an RBSP (emulation prevention bytes already removed).
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.pos / 8)?;
        let bit = (byte >> (7 - (self.pos % 8))) & 1;
        self.pos += 1;
        Some(u32::from(bit))
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }

    fn flag(&mut self) -> Option<bool> {
        self.bit().map(|b| b == 1)
    }

    /// Unsigned Exp-Golomb.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0u32;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = self.bits(zeros)?;
        let v = (1u64 << zeros) - 1 + u64::from(rest);
        u32::try_from(v).ok()
    }

    /// Signed Exp-Golomb.
    fn se(&mut self) -> Option<i32> {
        let k = i64::from(self.ue()?);
        let v = if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) };
        i32::try_from(v).ok()
    }
}

/// Remove `00 00 03` emulation prevention bytes.
pub fn nal_to_rbsp(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

fn skip_scaling_list(r: &mut BitReader<'_>, size: usize) -> Option<()> {
    let mut last = 8i32;
    let mut next = 8i32;
    for _ in 0..size {
        if next != 0 {
            let delta = r.se()?;
            next = (last + delta + 256).rem_euclid(256);
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

/// Parse an SPS NAL unit (including its header byte) and return the cropped picture
/// size `(width, height)` in pixels.
pub fn parse_sps_dimensions(nal: &[u8]) -> Option<(u32, u32)> {
    if nal_type(nal)? != NAL_SPS {
        return None;
    }
    let rbsp = nal_to_rbsp(nal.get(1..)?);
    let mut r = BitReader::new(&rbsp);
    let profile_idc = r.bits(8)?;
    let _constraints = r.bits(8)?;
    let _level = r.bits(8)?;
    let _sps_id = r.ue()?;

    let mut chroma_format_idc = 1u32;
    let mut separate_colour_plane = false;
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format_idc = r.ue()?;
        if chroma_format_idc > 3 {
            return None;
        }
        if chroma_format_idc == 3 {
            separate_colour_plane = r.flag()?;
        }
        let _bit_depth_luma = r.ue()?;
        let _bit_depth_chroma = r.ue()?;
        let _qpprime_bypass = r.flag()?;
        if r.flag()? {
            let lists = if chroma_format_idc == 3 { 12 } else { 8 };
            for i in 0..lists {
                if r.flag()? {
                    skip_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }

    let _log2_max_frame_num = r.ue()?;
    match r.ue()? {
        0 => {
            let _log2_max_poc_lsb = r.ue()?;
        }
        1 => {
            let _delta_always_zero = r.flag()?;
            let _offset_non_ref = r.se()?;
            let _offset_top_bottom = r.se()?;
            let cycle = r.ue()?;
            if cycle > 255 {
                return None;
            }
            for _ in 0..cycle {
                let _ = r.se()?;
            }
        }
        2 => {}
        _ => return None,
    }
    let _max_ref_frames = r.ue()?;
    let _gaps_allowed = r.flag()?;
    let width_mbs = u64::from(r.ue()?) + 1;
    let height_map_units = u64::from(r.ue()?) + 1;
    let frame_mbs_only = r.flag()?;
    if !frame_mbs_only {
        let _mb_adaptive = r.flag()?;
    }
    let _direct_8x8 = r.flag()?;

    let field_factor = if frame_mbs_only { 1 } else { 2 };
    let mut width = width_mbs * 16;
    let mut height = height_map_units * 16 * field_factor;

    if r.flag()? {
        let left = u64::from(r.ue()?);
        let right = u64::from(r.ue()?);
        let top = u64::from(r.ue()?);
        let bottom = u64::from(r.ue()?);
        let chroma_array_type = if separate_colour_plane {
            0
        } else {
            chroma_format_idc
        };
        let (crop_x, crop_y) = if chroma_array_type == 0 {
            (1, field_factor)
        } else {
            let sub_w = if chroma_format_idc == 3 { 1 } else { 2 };
            let sub_h = if chroma_format_idc == 1 { 2 } else { 1 };
            (sub_w, sub_h * field_factor)
        };
        width = width.checked_sub((left + right) * crop_x)?;
        height = height.checked_sub((top + bottom) * crop_y)?;
    }
    if width == 0 || height == 0 {
        return None;
    }
    Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?))
}

/// Scan an Annex-B buffer for an SPS and return its picture size.
pub fn find_sps_dimensions(annexb: &[u8]) -> Option<(u32, u32)> {
    split_annexb(annexb)
        .into_iter()
        .filter(|n| nal_type(n) == Some(NAL_SPS))
        .find_map(parse_sps_dimensions)
}

#[cfg(test)]
pub(crate) mod test_support {
    /// Bit writer used to synthesise SPS NAL units in tests.
    #[derive(Default)]
    pub struct BitWriter {
        bytes: Vec<u8>,
        bit: u8,
    }

    impl BitWriter {
        pub fn put(&mut self, v: u32, n: u32) {
            for i in (0..n).rev() {
                if self.bit == 0 {
                    self.bytes.push(0);
                }
                let b = ((v >> i) & 1) as u8;
                let last = self.bytes.len() - 1;
                self.bytes[last] |= b << (7 - self.bit);
                self.bit = (self.bit + 1) % 8;
            }
        }
        pub fn ue(&mut self, v: u32) {
            let x = u64::from(v) + 1;
            let len = 64 - x.leading_zeros();
            self.put(0, len - 1);
            self.put(x as u32, len);
        }
        pub fn finish(mut self) -> Vec<u8> {
            self.put(1, 1); // rbsp_stop_one_bit
            while self.bit != 0 {
                self.put(0, 1);
            }
            self.bytes
        }
    }

    /// Build a baseline/high SPS NAL (with header byte 0x67) for a 4:2:0 progressive stream.
    pub fn make_sps(profile: u32, width: u32, height: u32) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.put(profile, 8);
        w.put(0, 8);
        w.put(31, 8);
        w.ue(0); // sps id
        if profile == 100 {
            w.ue(1); // chroma 4:2:0
            w.ue(0);
            w.ue(0);
            w.put(0, 1);
            w.put(0, 1); // no scaling matrix
        }
        w.ue(0); // log2_max_frame_num_minus4
        w.ue(0); // poc type 0
        w.ue(2); // log2_max_poc_lsb_minus4
        w.ue(1); // max ref frames
        w.put(0, 1);
        let mbs_w = width.div_ceil(16);
        let mbs_h = height.div_ceil(16);
        w.ue(mbs_w - 1);
        w.ue(mbs_h - 1);
        w.put(1, 1); // frame_mbs_only
        w.put(1, 1); // direct_8x8
        let crop_r = (mbs_w * 16 - width) / 2;
        let crop_b = (mbs_h * 16 - height) / 2;
        if crop_r > 0 || crop_b > 0 {
            w.put(1, 1);
            w.ue(0);
            w.ue(crop_r);
            w.ue(0);
            w.ue(crop_b);
        } else {
            w.put(0, 1);
        }
        w.put(0, 1); // no VUI
        let mut nal = vec![0x67];
        // Insert emulation prevention where needed.
        let mut zeros = 0;
        for b in w.finish() {
            if zeros >= 2 && b <= 3 {
                nal.push(3);
                zeros = 0;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            nal.push(b);
        }
        nal
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::make_sps;
    use super::*;

    fn annexb(nals: &[&[u8]]) -> Vec<u8> {
        let mut v = Vec::new();
        for n in nals {
            v.extend_from_slice(&START_CODE);
            v.extend_from_slice(n);
        }
        v
    }

    #[test]
    fn splits_three_and_four_byte_start_codes() {
        let data = [
            0xAA, 0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 9,
        ];
        let nals = split_annexb(&data);
        assert_eq!(
            nals,
            vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 9, 9][..]]
        );
        assert!(split_annexb(&[1, 2, 3]).is_empty());
    }

    #[test]
    fn incremental_splitter_handles_any_chunking() {
        let nals: Vec<Vec<u8>> = vec![
            vec![0x67, 0x42, 0x00, 0x1f],
            vec![0x68, 0xce],
            vec![0x65, 0x88, 0x84, 0x00, 0x33],
            vec![0x41, 0x9a, 0x02],
        ];
        let refs: Vec<&[u8]> = nals.iter().map(Vec::as_slice).collect();
        let stream = annexb(&refs);
        for chunk in 1..=stream.len() {
            let mut s = AnnexBSplitter::new();
            let mut got: Vec<Vec<u8>> = Vec::new();
            for c in stream.chunks(chunk) {
                got.extend(s.push(c).into_iter().map(|b| b.to_vec()));
            }
            got.extend(s.flush().map(|b| b.to_vec()));
            assert_eq!(got, nals, "chunk size {chunk}");
        }
    }

    #[test]
    fn splitter_emits_on_next_start_code_only() {
        let mut s = AnnexBSplitter::new();
        assert!(s.push(&[0, 0, 0, 1, 0x65, 1, 2]).is_empty());
        let out = s.push(&[0, 0, 1, 0x41]);
        assert_eq!(out, vec![Bytes::from_static(&[0x65, 1, 2])]);
        assert_eq!(s.flush(), Some(Bytes::from_static(&[0x41])));
        assert_eq!(s.flush(), None);
    }

    #[test]
    fn assembler_groups_access_units() {
        let mut a = AccessUnitAssembler::new();
        let sps = [0x67, 1];
        let pps = [0x68, 2];
        let idr = [0x65, 0x88]; // first_mb_in_slice = 0
        let idr_second_slice = [0x65, 0x40]; // first_mb != 0
        let p1 = [0x41, 0x9a];
        let p2 = [0x41, 0x9b];
        assert!(a.push(&[0x09, 0xf0]).is_none()); // AUD
        assert!(a.push(&sps).is_none());
        assert!(a.push(&pps).is_none());
        assert!(a.push(&idr).is_none());
        assert!(a.push(&idr_second_slice).is_none());
        let au1 = a.push(&p1).unwrap();
        assert!(au1.keyframe);
        assert_eq!(
            split_annexb(&au1.data),
            vec![
                &[0x09, 0xf0][..],
                &sps[..],
                &pps[..],
                &idr[..],
                &idr_second_slice[..]
            ]
        );
        let au2 = a.push(&p2).unwrap();
        assert!(!au2.keyframe);
        assert_eq!(split_annexb(&au2.data), vec![&p1[..]]);
        let au3 = a.flush().unwrap();
        assert_eq!(split_annexb(&au3.data), vec![&p2[..]]);
        assert!(a.flush().is_none());
    }

    #[test]
    fn parses_sps_dimensions() {
        for (profile, w, h) in [
            (66, 1280, 720),
            (100, 1920, 1080),
            (100, 1170, 2532),
            (66, 886, 1920),
            (100, 640, 480),
        ] {
            let sps = make_sps(profile, w, h);
            assert_eq!(
                parse_sps_dimensions(&sps),
                Some((w, h)),
                "{profile} {w}x{h}"
            );
            let stream = annexb(&[&[0x09, 0xf0], &sps, &[0x68, 1]]);
            assert_eq!(find_sps_dimensions(&stream), Some((w, h)));
        }
        assert_eq!(parse_sps_dimensions(&[0x68, 1, 2]), None);
        assert_eq!(parse_sps_dimensions(&[0x67]), None);
    }

    #[test]
    fn parses_real_x264_sps() {
        // SPS of a 1280x720 x264 High profile stream (with VUI).
        let sps = [
            0x67, 0x64, 0x00, 0x1f, 0xac, 0xd9, 0x40, 0x50, 0x05, 0xbb, 0x01, 0x10, 0x00, 0x00,
            0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0xc0, 0xf1, 0x83, 0x19, 0x60,
        ];
        assert_eq!(parse_sps_dimensions(&sps), Some((1280, 720)));
    }

    #[test]
    fn removes_emulation_prevention() {
        assert_eq!(
            nal_to_rbsp(&[0, 0, 3, 1, 0, 0, 3, 0]),
            vec![0, 0, 1, 0, 0, 0]
        );
    }
}
