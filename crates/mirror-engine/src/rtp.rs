//! RTP (RFC 3550) parsing and H.264 RTP depacketization (RFC 6184).
//!
//! Supports the packetization modes used by GStreamer's `rtph264pay` (which UxPlay's
//! `-vrtp` option uses): single NAL unit packets, STAP-A aggregates and FU-A
//! fragments. STAP-B / MTAP / FU-B (interleaved mode) are counted as unsupported.
//!
//! Loss handling: a sequence-number gap marks every access unit the missing packets
//! could belong to as damaged, and damaged access units are dropped rather than
//! handed to the decoder. Until the first keyframe (and after an SSRC change) only
//! keyframes are emitted, because a decoder cannot start from a delta frame.

use bytes::Bytes;

use crate::h264::{AccessUnit, MAX_UNIT_BYTES, NAL_IDR, START_CODE};

/// Fixed RTP header length.
pub const RTP_HEADER_LEN: usize = 12;

/// Parsed RTP fixed header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtpHeader {
    pub marker: bool,
    pub payload_type: u8,
    pub sequence: u16,
    pub timestamp: u32,
    pub ssrc: u32,
}

/// RTP packet parse errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RtpError {
    #[error("RTP packet too short ({0} bytes)")]
    TooShort(usize),
    #[error("unsupported RTP version {0}")]
    Version(u8),
    #[error("invalid RTP padding")]
    Padding,
    #[error("RTCP packet (payload type {0}) ignored")]
    Rtcp(u8),
}

/// Parse an RTP packet into its header and payload (CSRCs, extension and padding removed).
pub fn parse_rtp(packet: &[u8]) -> Result<(RtpHeader, &[u8]), RtpError> {
    if packet.len() < RTP_HEADER_LEN {
        return Err(RtpError::TooShort(packet.len()));
    }
    let b0 = packet[0];
    let b1 = packet[1];
    let version = b0 >> 6;
    if version != 2 {
        return Err(RtpError::Version(version));
    }
    // RTCP packet types 200..=204 share the port in rtcp-mux setups.
    if (200..=204).contains(&b1) {
        return Err(RtpError::Rtcp(b1));
    }
    let has_padding = b0 & 0x20 != 0;
    let has_extension = b0 & 0x10 != 0;
    let csrc_count = usize::from(b0 & 0x0f);
    let header = RtpHeader {
        marker: b1 & 0x80 != 0,
        payload_type: b1 & 0x7f,
        sequence: u16::from_be_bytes([packet[2], packet[3]]),
        timestamp: u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]),
        ssrc: u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]]),
    };
    let mut offset = RTP_HEADER_LEN + csrc_count * 4;
    if has_extension {
        let ext = packet
            .get(offset..offset + 4)
            .ok_or(RtpError::TooShort(packet.len()))?;
        let words = usize::from(u16::from_be_bytes([ext[2], ext[3]]));
        offset += 4 + words * 4;
    }
    let mut end = packet.len();
    if has_padding {
        let pad = usize::from(packet[end - 1]);
        if pad == 0 || pad > end.saturating_sub(offset) {
            return Err(RtpError::Padding);
        }
        end -= pad;
    }
    if offset > end {
        return Err(RtpError::TooShort(packet.len()));
    }
    Ok((header, &packet[offset..end]))
}

/// Counters exposed for diagnostics.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DepacketizerStats {
    /// Packets accepted.
    pub packets: u64,
    /// Packets inferred missing from sequence-number gaps.
    pub lost_packets: u64,
    /// Duplicate or late (reordered) packets ignored.
    pub stale_packets: u64,
    /// Access units dropped because they were damaged or preceded the first keyframe.
    pub dropped_units: u64,
    /// Packets using an unsupported packetization (STAP-B, MTAP, FU-B).
    pub unsupported_packets: u64,
}

/// RFC 6184 depacketizer producing Annex-B [`AccessUnit`]s.
#[derive(Debug)]
pub struct H264Depacketizer {
    ssrc: Option<u32>,
    last_seq: Option<u16>,
    /// RTP timestamp of the access unit being assembled.
    au_ts: Option<u32>,
    au_active: bool,
    au: Vec<u8>,
    au_keyframe: bool,
    au_damaged: bool,
    /// FU-A NAL being reassembled (header byte included).
    fu: Option<Vec<u8>>,
    /// Packets were lost since the last accepted packet.
    gap_pending: bool,
    /// Only emit keyframes until one has been delivered.
    awaiting_keyframe: bool,
    /// Also wait for a keyframe after any loss (strict decoders).
    resync_on_loss: bool,
    stats: DepacketizerStats,
}

impl Default for H264Depacketizer {
    fn default() -> Self {
        Self::new()
    }
}

impl H264Depacketizer {
    /// New depacketizer.
    pub fn new() -> Self {
        Self {
            ssrc: None,
            last_seq: None,
            au_ts: None,
            au_active: false,
            au: Vec::new(),
            au_keyframe: false,
            au_damaged: false,
            fu: None,
            gap_pending: false,
            awaiting_keyframe: true,
            resync_on_loss: false,
            stats: DepacketizerStats::default(),
        }
    }

    /// When `true`, drop all delta frames after packet loss until the next keyframe
    /// (avoids decoder artefacts at the cost of freezing). Default `false`: only the
    /// damaged access units themselves are dropped.
    pub fn with_resync_on_loss(mut self, resync: bool) -> Self {
        self.resync_on_loss = resync;
        self
    }

    /// Diagnostic counters.
    pub fn stats(&self) -> DepacketizerStats {
        self.stats
    }

    /// Feed one RTP packet; returns the access units it completed (usually 0 or 1).
    pub fn push(&mut self, packet: &[u8]) -> Result<Vec<AccessUnit>, RtpError> {
        let (header, payload) = parse_rtp(packet)?;
        let mut out = Vec::new();

        if self.ssrc != Some(header.ssrc) {
            if self.ssrc.is_some() {
                tracing::debug!(
                    ssrc = header.ssrc,
                    "RTP SSRC changed, resetting depacketizer"
                );
                self.reset_unit();
                self.last_seq = None;
                self.gap_pending = false;
                self.awaiting_keyframe = true;
            }
            self.ssrc = Some(header.ssrc);
        }

        if let Some(last) = self.last_seq {
            let diff = header.sequence.wrapping_sub(last) as i16;
            if diff <= 0 {
                self.stats.stale_packets += 1;
                return Ok(out);
            }
            if diff > 1 {
                self.stats.lost_packets += u64::from(diff.unsigned_abs() - 1);
                self.gap_pending = true;
                if self.resync_on_loss {
                    self.awaiting_keyframe = true;
                }
            }
        }
        self.last_seq = Some(header.sequence);
        self.stats.packets += 1;

        if self.au_active && self.au_ts != Some(header.timestamp) {
            // A new picture started without a marker on the previous one. If packets
            // were lost, they may have been the previous unit's tail.
            if self.gap_pending {
                self.au_damaged = true;
            }
            out.extend(self.flush_unit());
        }
        if !self.au_active {
            self.au_active = true;
            self.au_ts = Some(header.timestamp);
            // Lost packets may have been the beginning of this unit.
            self.au_damaged = self.gap_pending;
        } else if self.gap_pending {
            self.au_damaged = true;
        }
        self.gap_pending = false;

        self.process_payload(payload);

        if header.marker {
            out.extend(self.flush_unit());
        }
        Ok(out)
    }

    fn process_payload(&mut self, payload: &[u8]) {
        let Some(&indicator) = payload.first() else {
            return;
        };
        match indicator & 0x1f {
            1..=23 => self.append_nal(payload),
            24 => {
                // STAP-A: [indicator] ([size:16][NAL])+
                let mut rest = &payload[1..];
                while rest.len() >= 2 {
                    let size = usize::from(u16::from_be_bytes([rest[0], rest[1]]));
                    rest = &rest[2..];
                    if size == 0 || size > rest.len() {
                        self.au_damaged = true;
                        return;
                    }
                    self.append_nal(&rest[..size]);
                    rest = &rest[size..];
                }
            }
            28 => self.process_fu_a(payload),
            25..=27 | 29 => {
                self.stats.unsupported_packets += 1;
                self.au_damaged = true;
            }
            // 0, 30, 31: reserved / undefined — ignore.
            _ => {}
        }
    }

    fn process_fu_a(&mut self, payload: &[u8]) {
        if payload.len() < 2 {
            self.au_damaged = true;
            return;
        }
        let indicator = payload[0];
        let fu_header = payload[1];
        let start = fu_header & 0x80 != 0;
        let end = fu_header & 0x40 != 0;
        let data = &payload[2..];
        if start {
            if self.fu.is_some() {
                // Previous fragment never finished.
                self.au_damaged = true;
            }
            let mut nal = Vec::with_capacity(data.len() + 1);
            nal.push((indicator & 0xe0) | (fu_header & 0x1f));
            nal.extend_from_slice(data);
            self.fu = Some(nal);
        } else {
            match self.fu.as_mut() {
                Some(nal) => {
                    if nal.len() + data.len() > MAX_UNIT_BYTES {
                        self.fu = None;
                        self.au_damaged = true;
                        return;
                    }
                    nal.extend_from_slice(data);
                }
                None => {
                    // Middle/end fragment without a start (start was lost).
                    self.au_damaged = true;
                    return;
                }
            }
        }
        if end {
            if let Some(nal) = self.fu.take() {
                self.append_nal(&nal);
            }
        }
    }

    fn append_nal(&mut self, nal: &[u8]) {
        if nal.is_empty() {
            return;
        }
        if self.au.len() + nal.len() + START_CODE.len() > MAX_UNIT_BYTES {
            self.au_damaged = true;
            return;
        }
        self.au.extend_from_slice(&START_CODE);
        self.au.extend_from_slice(nal);
        if nal[0] & 0x1f == NAL_IDR {
            self.au_keyframe = true;
        }
    }

    fn flush_unit(&mut self) -> Option<AccessUnit> {
        if !self.au_active {
            return None;
        }
        if self.fu.is_some() {
            // Incomplete fragmented NAL at the end of the unit.
            self.au_damaged = true;
        }
        let damaged = self.au_damaged || self.au.is_empty();
        let keyframe = self.au_keyframe;
        let ts = self.au_ts;
        let data = std::mem::take(&mut self.au);
        self.reset_unit();

        if damaged {
            self.stats.dropped_units += 1;
            if self.resync_on_loss {
                self.awaiting_keyframe = true;
            }
            return None;
        }
        if self.awaiting_keyframe && !keyframe {
            self.stats.dropped_units += 1;
            return None;
        }
        if keyframe {
            self.awaiting_keyframe = false;
        }
        Some(AccessUnit {
            data: Bytes::from(data),
            keyframe,
            rtp_timestamp: ts,
        })
    }

    fn reset_unit(&mut self) {
        self.au.clear();
        self.au_active = false;
        self.au_keyframe = false;
        self.au_damaged = false;
        self.fu = None;
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    /// Build an RTP packet (PT 96).
    pub fn rtp(seq: u16, ts: u32, marker: bool, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0x80, if marker { 0x80 | 96 } else { 96 }];
        p.extend_from_slice(&seq.to_be_bytes());
        p.extend_from_slice(&ts.to_be_bytes());
        p.extend_from_slice(&0x1234_5678u32.to_be_bytes());
        p.extend_from_slice(payload);
        p
    }

    /// Split a NAL into FU-A payloads of at most `chunk` data bytes.
    pub fn fu_a(nal: &[u8], chunk: usize) -> Vec<Vec<u8>> {
        let header = nal[0];
        let body = &nal[1..];
        let pieces: Vec<&[u8]> = body.chunks(chunk).collect();
        let n = pieces.len();
        pieces
            .into_iter()
            .enumerate()
            .map(|(i, piece)| {
                let mut fu_header = header & 0x1f;
                if i == 0 {
                    fu_header |= 0x80;
                }
                if i == n - 1 {
                    fu_header |= 0x40;
                }
                let mut v = vec![(header & 0xe0) | 28, fu_header];
                v.extend_from_slice(piece);
                v
            })
            .collect()
    }

    /// STAP-A payload aggregating `nals`.
    pub fn stap_a(nals: &[&[u8]]) -> Vec<u8> {
        let nri = nals.iter().map(|n| n[0] & 0x60).max().unwrap_or(0);
        let mut v = vec![nri | 24];
        for n in nals {
            v.extend_from_slice(&(n.len() as u16).to_be_bytes());
            v.extend_from_slice(n);
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{fu_a, rtp, stap_a};
    use super::*;
    use crate::h264::split_annexb;

    const SPS: &[u8] = &[0x67, 0x42, 0x00, 0x1f, 0xaa];
    const PPS: &[u8] = &[0x68, 0xce, 0x3c, 0x80];

    fn idr() -> Vec<u8> {
        let mut v = vec![0x65, 0x88];
        v.extend((0..3000u32).map(|i| (i % 251) as u8 + 1));
        v
    }

    fn keyframe_packets(seq: u16, ts: u32) -> Vec<Vec<u8>> {
        let mut packets = vec![rtp(seq, ts, false, &stap_a(&[SPS, PPS]))];
        let frags = fu_a(&idr(), 1000);
        let n = frags.len();
        for (i, f) in frags.into_iter().enumerate() {
            packets.push(rtp(seq + 1 + i as u16, ts, i == n - 1, &f));
        }
        packets
    }

    #[test]
    fn parses_header_with_csrc_extension_and_padding() {
        let mut p = vec![0xB1, 0xE0]; // V=2 P=1 X=1 CC=1, M=1 PT=96
        p.extend_from_slice(&7u16.to_be_bytes());
        p.extend_from_slice(&90_000u32.to_be_bytes());
        p.extend_from_slice(&42u32.to_be_bytes());
        p.extend_from_slice(&[0, 0, 0, 9]); // CSRC
        p.extend_from_slice(&[0xBE, 0xDE, 0, 1, 1, 2, 3, 4]); // extension, 1 word
        p.extend_from_slice(&[0x41, 0xAA]); // payload
        p.extend_from_slice(&[0, 0, 3]); // padding (3 bytes)
        let (h, payload) = parse_rtp(&p).unwrap();
        assert!(h.marker);
        assert_eq!(h.payload_type, 96);
        assert_eq!(h.sequence, 7);
        assert_eq!(h.timestamp, 90_000);
        assert_eq!(h.ssrc, 42);
        assert_eq!(payload, &[0x41, 0xAA]);

        assert_eq!(parse_rtp(&[0x80; 5]), Err(RtpError::TooShort(5)));
        assert!(matches!(parse_rtp(&[0x40; 12]), Err(RtpError::Version(1))));
        let mut rtcp = vec![0x80, 200];
        rtcp.extend_from_slice(&[0; 10]);
        assert_eq!(parse_rtp(&rtcp), Err(RtpError::Rtcp(200)));
    }

    #[test]
    fn single_nal_packets() {
        let mut d = H264Depacketizer::new();
        // Delta frame before any keyframe is dropped.
        assert!(d
            .push(&rtp(1, 100, true, &[0x41, 0x9a]))
            .unwrap()
            .is_empty());
        assert_eq!(d.stats().dropped_units, 1);
        // Keyframe made of single NAL packets.
        assert!(d.push(&rtp(2, 200, false, SPS)).unwrap().is_empty());
        assert!(d.push(&rtp(3, 200, false, PPS)).unwrap().is_empty());
        let aus = d.push(&rtp(4, 200, true, &[0x65, 0x88, 1])).unwrap();
        assert_eq!(aus.len(), 1);
        assert!(aus[0].keyframe);
        assert_eq!(aus[0].rtp_timestamp, Some(200));
        assert_eq!(
            split_annexb(&aus[0].data),
            vec![SPS, PPS, &[0x65, 0x88, 1][..]]
        );
        // Delta frames now pass.
        let aus = d.push(&rtp(5, 300, true, &[0x41, 0x9a])).unwrap();
        assert_eq!(aus.len(), 1);
        assert!(!aus[0].keyframe);
    }

    #[test]
    fn stap_a_and_fu_a_reassembly() {
        let mut d = H264Depacketizer::new();
        let packets = keyframe_packets(10, 9000);
        assert!(packets.len() > 3);
        let mut out = Vec::new();
        for p in &packets {
            out.extend(d.push(p).unwrap());
        }
        assert_eq!(out.len(), 1);
        let nals = split_annexb(&out[0].data);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], SPS);
        assert_eq!(nals[1], PPS);
        assert_eq!(nals[2], idr().as_slice());
        assert!(out[0].keyframe);
    }

    #[test]
    fn timestamp_change_flushes_unit_without_marker() {
        let mut d = H264Depacketizer::new();
        assert!(d
            .push(&rtp(1, 100, false, &[0x65, 0x88]))
            .unwrap()
            .is_empty());
        let aus = d.push(&rtp(2, 200, true, &[0x41, 0x9a])).unwrap();
        assert_eq!(aus.len(), 2);
        assert!(aus[0].keyframe);
        assert_eq!(aus[1].rtp_timestamp, Some(200));
    }

    #[test]
    fn lost_middle_fragment_drops_unit() {
        let mut d = H264Depacketizer::new();
        let packets = keyframe_packets(100, 1000);
        for (i, p) in packets.iter().enumerate() {
            if i == 2 {
                continue; // lose a middle FU-A fragment
            }
            assert!(d.push(p).unwrap().is_empty());
        }
        assert_eq!(d.stats().lost_packets, 1);
        assert_eq!(d.stats().dropped_units, 1);
        // The next complete keyframe is delivered.
        let next_seq = 100 + packets.len() as u16;
        let mut out = Vec::new();
        for p in keyframe_packets(next_seq, 2000) {
            out.extend(d.push(&p).unwrap());
        }
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn lost_start_fragment_and_lost_end_fragment() {
        // Lost FU-A start: following fragments are orphaned → unit dropped.
        let mut d = H264Depacketizer::new();
        let frags = fu_a(&idr(), 1000);
        assert!(frags.len() >= 3);
        d.push(&rtp(1, 10, false, &frags[1])).unwrap();
        let out = d.push(&rtp(2, 10, true, &frags[2])).unwrap();
        assert!(out.is_empty());
        assert_eq!(d.stats().dropped_units, 1);

        // Lost FU-A end (with marker): the unit is flushed as damaged when the next
        // timestamp arrives.
        let mut d = H264Depacketizer::new();
        d.push(&rtp(1, 10, false, &frags[0])).unwrap();
        d.push(&rtp(2, 10, false, &frags[1])).unwrap();
        let out = d.push(&rtp(4, 20, true, &[0x65, 0x88])).unwrap();
        // The damaged unit is dropped, and so is the new one (its start may be lost).
        assert!(out.is_empty());
        assert_eq!(d.stats().dropped_units, 2);
        assert_eq!(d.stats().lost_packets, 1);
    }

    #[test]
    fn sequence_wraparound_and_duplicates() {
        let mut d = H264Depacketizer::new();
        let out = d.push(&rtp(65535, 1, true, &[0x65, 0x88])).unwrap();
        assert_eq!(out.len(), 1);
        let out = d.push(&rtp(0, 2, true, &[0x41, 0x9a])).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(d.stats().lost_packets, 0);
        // Duplicate / late packet ignored.
        assert!(d.push(&rtp(0, 2, true, &[0x41, 0x9a])).unwrap().is_empty());
        assert!(d
            .push(&rtp(65534, 0, true, &[0x41, 0x9a]))
            .unwrap()
            .is_empty());
        assert_eq!(d.stats().stale_packets, 2);
    }

    #[test]
    fn gap_between_units_drops_following_unit_only() {
        let mut d = H264Depacketizer::new();
        assert_eq!(d.push(&rtp(1, 1, true, &[0x65, 0x88])).unwrap().len(), 1);
        // Packets 2..=3 lost; packet 4 may be the tail of a unit whose head was lost.
        assert!(d.push(&rtp(4, 3, true, &[0x41, 0x9a])).unwrap().is_empty());
        // Back to normal.
        assert_eq!(d.push(&rtp(5, 4, true, &[0x41, 0x9b])).unwrap().len(), 1);
        assert_eq!(d.stats().lost_packets, 2);
    }

    #[test]
    fn resync_on_loss_waits_for_keyframe() {
        let mut d = H264Depacketizer::new().with_resync_on_loss(true);
        assert_eq!(d.push(&rtp(1, 1, true, &[0x65, 0x88])).unwrap().len(), 1);
        assert!(d.push(&rtp(3, 2, true, &[0x41, 0x9a])).unwrap().is_empty());
        assert!(d.push(&rtp(4, 3, true, &[0x41, 0x9a])).unwrap().is_empty());
        assert_eq!(d.push(&rtp(5, 4, true, &[0x65, 0x88])).unwrap().len(), 1);
    }

    #[test]
    fn ssrc_change_resets_state() {
        let mut d = H264Depacketizer::new();
        assert_eq!(d.push(&rtp(1, 1, true, &[0x65, 0x88])).unwrap().len(), 1);
        let mut other = rtp(500, 9, true, &[0x41, 0x9a]);
        other[8..12].copy_from_slice(&1u32.to_be_bytes());
        // New stream: delta frame before its first keyframe is dropped, no loss counted.
        assert!(d.push(&other).unwrap().is_empty());
        assert_eq!(d.stats().lost_packets, 0);
    }

    #[test]
    fn unsupported_and_malformed_payloads() {
        let mut d = H264Depacketizer::new();
        // FU-B (type 29) is unsupported.
        assert!(d
            .push(&rtp(1, 1, true, &[0x7d, 0x85, 1]))
            .unwrap()
            .is_empty());
        assert_eq!(d.stats().unsupported_packets, 1);
        // Truncated STAP-A.
        assert!(d
            .push(&rtp(2, 2, true, &[0x78, 0x00, 0x10, 0x65]))
            .unwrap()
            .is_empty());
        assert_eq!(d.stats().dropped_units, 2);
    }
}
