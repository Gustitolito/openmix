//! RFC 6184 packetization mode 1 and Annex-B framing.
#![forbid(unsafe_code)]

use bytes::{Buf, BytesMut};
use webrtc::rtp::packet::Packet;

pub(super) const START: &[u8] = &[0, 0, 0, 1];
const MAX_UNIT: usize = 8 * 1024 * 1024;

#[derive(Debug, Default)]
pub(super) struct Depacketizer {
    unit: Vec<u8>,
    timestamp: Option<u32>,
    next_sequence: Option<u16>,
    gap_before_media: bool,
    fragment: Option<u8>,
    damaged: bool,
}

impl Depacketizer {
    pub(super) fn push(&mut self, packet: &Packet) -> Option<Vec<u8>> {
        let header = &packet.header;
        let ahead = self
            .next_sequence
            .map_or(0, |seq| header.sequence_number.wrapping_sub(seq));
        if ahead > u16::MAX / 2 {
            return None;
        }
        self.next_sequence = Some(header.sequence_number.wrapping_add(1));
        if header.padding && packet.payload.is_empty() {
            // Padding consumes a sequence number. A gap before it may still belong
            // to the access unit we are assembling, even if its timestamp differs.
            self.gap_before_media |= ahead != 0;
            return None;
        }
        if self.timestamp != Some(header.timestamp) {
            self.timestamp = Some(header.timestamp);
            self.unit.clear();
            self.fragment = None;
            self.damaged = false;
        }
        self.damaged |= std::mem::take(&mut self.gap_before_media)
            || ahead != 0
            || self.unit.len().saturating_add(packet.payload.len() * 3) > MAX_UNIT
            || (!self.damaged && !self.payload(&packet.payload));
        if !header.marker {
            return None;
        }
        self.timestamp = None;
        if self.damaged || self.fragment.is_some() || self.unit.is_empty() {
            return None;
        }
        Some(std::mem::take(&mut self.unit))
    }

    fn payload(&mut self, payload: &[u8]) -> bool {
        let Some((&header, rest)) = payload.split_first() else {
            return false;
        };
        if header & 0x80 != 0 {
            return false;
        }
        match header & 0x1f {
            1..=23 if self.fragment.is_none() => self.nal(payload),
            24 if self.fragment.is_none() => self.aggregate(rest),
            28 => self.fragment(header, rest),
            _ => false,
        }
    }

    fn nal(&mut self, nal: &[u8]) -> bool {
        if nal.is_empty() || nal[0] & 0x80 != 0 || !(1..=23).contains(&(nal[0] & 0x1f)) {
            return false;
        }
        self.unit.extend_from_slice(START);
        self.unit.extend_from_slice(nal);
        true
    }

    fn aggregate(&mut self, mut payload: &[u8]) -> bool {
        if payload.is_empty() {
            return false;
        }
        while let Some(size) = payload.first_chunk::<2>() {
            let size = usize::from(u16::from_be_bytes(*size));
            let Some((nal, rest)) = payload[2..].split_at_checked(size) else {
                return false;
            };
            if !self.nal(nal) {
                return false;
            }
            payload = rest;
        }
        payload.is_empty()
    }

    fn fragment(&mut self, indicator: u8, payload: &[u8]) -> bool {
        let Some((&header, data)) = payload.split_first() else {
            return false;
        };
        let start = header & 0x80 != 0;
        let end = header & 0x40 != 0;
        let kind = header & 0x1f;
        let nal = (indicator & 0x60) | kind;
        if header & 0x20 != 0 || start && end || !(1..=23).contains(&kind) {
            return false;
        }
        if start {
            if self.fragment.is_some() {
                return false;
            }
            self.unit.extend_from_slice(START);
            self.unit.push(nal);
            self.fragment = Some(nal);
        } else if self.fragment != Some(nal) {
            return false;
        }
        self.unit.extend_from_slice(data);
        if end {
            self.fragment = None;
        }
        true
    }
}

fn starts(data: &[u8], scan: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
    data[scan..]
        .windows(3)
        .enumerate()
        .filter(|(_, window)| *window == [0, 0, 1])
        .map(move |(offset, _)| {
            let i = offset + scan;
            if i > 0 && data[i - 1] == 0 {
                (i - 1, 4)
            } else {
                (i, 3)
            }
        })
}

pub(super) fn nals(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut positions = starts(data, 0).peekable();
    std::iter::from_fn(move || {
        let (start, prefix) = positions.next()?;
        let end = positions.peek().map_or(data.len(), |next| next.0);
        data.get(start + prefix..end)
    })
    .filter(|nal| !nal.is_empty())
}

pub(super) fn is_idr(unit: &[u8]) -> bool {
    nals(unit).any(|nal| nal[0] & 0x1f == 5)
}

/// The return encoder emits an AUD at the start of every access unit.
#[derive(Debug, Default)]
pub(super) struct AccessUnits {
    pending: BytesMut,
    scan: usize,
}

impl AccessUnits {
    pub(super) fn push(&mut self, chunk: &[u8], mut emit: impl FnMut(&[u8])) {
        self.pending.extend_from_slice(chunk);
        if self.pending.len() > MAX_UNIT {
            self.pending.clear();
            self.scan = 0;
            return;
        }
        let mut start = 0;
        for (offset, prefix) in starts(&self.pending, self.scan) {
            if offset > 0
                && self
                    .pending
                    .get(offset + prefix)
                    .is_some_and(|nal| nal & 0x1f == 9)
            {
                emit(&self.pending[start..offset]);
                start = offset;
            }
        }
        self.pending.advance(start);
        self.scan = self.pending.len().saturating_sub(3);
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use webrtc::rtp::header::Header;

    use super::*;

    fn packet(sequence_number: u16, marker: bool, payload: &'static [u8]) -> Packet {
        Packet {
            header: Header {
                sequence_number,
                marker,
                ..Header::default()
            },
            payload: Bytes::from_static(payload),
        }
    }

    #[test]
    fn single_and_aggregated_nals() {
        let mut depacketizer = Depacketizer::default();
        assert_eq!(
            depacketizer.push(&packet(1, true, &[0x65, 5])).unwrap(),
            [0, 0, 0, 1, 0x65, 5]
        );
        assert_eq!(
            depacketizer
                .push(&packet(2, true, &[24, 0, 2, 0x67, 1, 0, 1, 0x68]))
                .unwrap(),
            [0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68]
        );
    }

    #[test]
    fn fragments_and_wraparound() {
        let mut depacketizer = Depacketizer::default();
        assert!(
            depacketizer
                .push(&packet(u16::MAX, false, &[0x7c, 0x85, 1]))
                .is_none()
        );
        assert!(
            depacketizer
                .push(&packet(0, false, &[0x7c, 5, 2]))
                .is_none()
        );
        assert_eq!(
            depacketizer
                .push(&packet(1, true, &[0x7c, 0x45, 3]))
                .unwrap(),
            [0, 0, 0, 1, 0x65, 1, 2, 3]
        );
    }

    #[test]
    fn rejects_corrupt_or_incomplete_units_and_recovers() {
        let mut depacketizer = Depacketizer::default();
        for (sequence, payload) in [
            &[][..],
            &[24, 0, 6, 0x67],
            &[28],
            &[28, 0xc5],
            &[28, 0x45, 2],
        ]
        .into_iter()
        .enumerate()
        {
            let payload = Bytes::copy_from_slice(payload);
            let mut packet = packet(u16::try_from(sequence).unwrap(), true, &[]);
            packet.payload = payload;
            assert!(depacketizer.push(&packet).is_none());
        }
        assert!(
            depacketizer
                .push(&packet(5, false, &[0x7c, 0x85, 1]))
                .is_none()
        );
        assert!(
            depacketizer
                .push(&packet(7, true, &[0x7c, 0x45, 3]))
                .is_none()
        );
        assert!(depacketizer.push(&packet(8, true, &[0x65, 5])).is_some());
    }

    #[test]
    fn gap_on_padding_discards_ambiguous_idr_and_recovers() {
        let mut depacketizer = Depacketizer::default();
        let mut frame1 = packet(10, false, &[0x41, 1]);
        frame1.header.timestamp = 90_000;
        assert!(depacketizer.push(&frame1).is_none());

        // Sequence gap from dropped packet 11 on frame 1 + empty RFC 3550 padding packet 12.
        let mut padding = packet(12, false, &[]);
        padding.header.padding = true;
        padding.header.timestamp = 90_000;
        assert!(depacketizer.push(&padding).is_none());

        // Padding alone cannot tell which access unit owned the missing packet.
        let mut idr = packet(13, true, &[0x65, 9]);
        idr.header.timestamp = 93_000;
        assert!(depacketizer.push(&idr).is_none());
        idr.header.sequence_number += 1;
        idr.header.timestamp += 3_000;
        assert_eq!(depacketizer.push(&idr).unwrap(), [0, 0, 0, 1, 0x65, 9]);
    }

    #[test]
    fn gap_at_frame_boundary_discards_potentially_incomplete_access_unit() {
        let mut depacketizer = Depacketizer::default();
        assert!(depacketizer.push(&packet(10, true, &[0x41, 1])).is_some());
        let mut tail = packet(12, true, &[0x65, 2]);
        tail.header.timestamp = 3_000;
        assert!(depacketizer.push(&tail).is_none());
        let mut next = packet(13, true, &[0x65, 3]);
        next.header.timestamp = 6_000;
        assert!(depacketizer.push(&next).is_some());
    }

    #[test]
    fn padding_between_fragments_preserves_gap_detection() {
        for (padding_sequence, complete) in [(11, true), (12, false)] {
            let mut depacketizer = Depacketizer::default();
            assert!(
                depacketizer
                    .push(&packet(10, false, &[0x7c, 0x85, 1]))
                    .is_none()
            );
            let mut padding = packet(padding_sequence, true, &[]);
            padding.header.padding = true;
            padding.header.timestamp = 9_000;
            assert!(depacketizer.push(&padding).is_none());
            let end = packet(padding_sequence + 1, true, &[0x7c, 0x45, 3]);
            assert_eq!(depacketizer.push(&end).is_some(), complete);
        }
    }

    #[test]
    fn annex_b_units_split_across_reads() {
        let data = [
            0, 0, 0, 1, 9, 16, 0, 0, 1, 0x65, 2, 0, 0, 0, 1, 9, 16, 0, 0, 1, 0x41, 3, 0, 0, 1, 9,
            16,
        ];
        for size in 1..=data.len() {
            let mut splitter = AccessUnits::default();
            let mut output = Vec::new();
            for chunk in data.chunks(size) {
                splitter.push(chunk, |unit| output.push(Bytes::copy_from_slice(unit)));
            }
            assert_eq!(
                output,
                [
                    Bytes::copy_from_slice(&data[..11]),
                    Bytes::copy_from_slice(&data[11..22])
                ]
            );
        }
    }
}
