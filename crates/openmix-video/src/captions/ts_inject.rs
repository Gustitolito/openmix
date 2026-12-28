//! Streaming MPEG-TS access-unit rewriter for the local FFmpeg encoder.
#![forbid(unsafe_code)]
use std::{
    io::{self, Read},
    sync::Arc,
};

use parking_lot::Mutex;

use super::cea::{Cea608Channel, Cea608Encoder, Cea608Mode, SeiCodec, build_atsc_a53_sei_nalu};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CaptionFeedConfig {
    pub channel: Cea608Channel,
    pub mode: Cea608Mode,
    pub fps_at_least_50: bool,
}
impl CaptionFeedConfig {
    pub(crate) fn new(channel: Cea608Channel, mode: Cea608Mode, fps_at_least_50: bool) -> Self {
        Self {
            channel,
            mode,
            fps_at_least_50,
        }
    }
    pub(crate) fn feed(self) -> CaptionFeed {
        Arc::new(Mutex::new(TsCaptionInjectorState::new(
            self.channel,
            self.mode,
            self.fps_at_least_50,
        )))
    }
}
pub(crate) type CaptionFeed = Arc<Mutex<TsCaptionInjectorState>>;

#[derive(Debug)]
pub(crate) struct TsCaptionInjectorState {
    packets: u64,
    encoder: Cea608Encoder,
    fps_at_least_50: bool,
}

impl TsCaptionInjectorState {
    #[must_use]
    pub(crate) fn new(channel: Cea608Channel, mode: Cea608Mode, fps_at_least_50: bool) -> Self {
        Self {
            packets: 0,
            encoder: Cea608Encoder::new(channel, mode),
            fps_at_least_50,
        }
    }
    pub(crate) fn configure(&mut self, config: CaptionFeedConfig) {
        self.encoder = Cea608Encoder::new(config.channel, config.mode);
        self.fps_at_least_50 = config.fps_at_least_50;
        self.encoder.clear();
    }
    pub(crate) fn push_cue(&mut self, text: &str) {
        self.encoder.push_text(text);
    }
    pub(crate) fn clear(&mut self) {
        self.encoder.clear();
    }
    pub(crate) fn take_packets(&mut self) -> u64 {
        std::mem::take(&mut self.packets)
    }
    fn triplets(&mut self) -> Vec<[u8; 3]> {
        let count = if self.fps_at_least_50 { 1 } else { 2 };
        self.packets += count;
        self.encoder.frame_triplets(usize::try_from(count).unwrap())
    }
}

fn pid(packet: &[u8; 188]) -> u16 {
    u16::from_be_bytes([packet[1] & 31, packet[2]])
}

/// Preserve the encoder's packet order and adaptation fields (including PCR and
/// random access flags). Only the overflow from adding the SEI needs new packets.
#[derive(Debug)]
pub(crate) struct TsCaptionInjector<R> {
    inner: R,
    feed: CaptionFeed,
    pmt: Option<u16>,
    video: Option<(u16, SeiCodec)>,
    packets: Vec<[u8; 188]>,
    pes: Vec<u8>,
    output: Vec<u8>,
    offset: usize,
    cc: Option<u8>,
    eof: bool,
}
impl<R: Read> TsCaptionInjector<R> {
    pub(crate) fn new(inner: R, feed: CaptionFeed) -> Self {
        Self {
            inner,
            feed,
            pmt: None,
            video: None,
            packets: vec![],
            pes: vec![],
            output: vec![],
            offset: 0,
            cc: None,
            eof: false,
        }
    }
    fn packet(&mut self) -> io::Result<()> {
        let mut p = [0u8; 188];
        if self.inner.read(&mut p[..1])? == 0 {
            self.eof = true;
            self.flush_au();
            return Ok(());
        }
        self.inner.read_exact(&mut p[1..])?;
        if p[0] != 0x47 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "TS sync byte"));
        }
        let id = pid(&p);
        if id == 0 {
            self.pmt = pat_pmt_pid(&p).or(self.pmt);
        }
        if Some(id) == self.pmt
            && let Some(video) = pmt_video_pid(&p)
            && self.video != Some(video)
        {
            self.flush_au();
            self.video = Some(video);
            self.cc = None;
        }
        let start = self.video.is_some_and(|(v, _)| v == id) && p[1] & 0x40 != 0;
        if start {
            self.flush_au();
        }
        if start || !self.packets.is_empty() {
            if self.packets.len() >= 180_000 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "oversized TS access unit",
                ));
            }
            self.packets.push(p);
        } else {
            self.output.extend(p);
        }
        Ok(())
    }
    fn flush_au(&mut self) {
        let Some((video, codec)) = self.video else {
            return;
        };
        if self.packets.is_empty() {
            return;
        }
        self.pes.clear();
        let mut last = 0;
        for (index, p) in self.packets.iter().enumerate() {
            if pid(p) == video
                && let Some(start) = payload_offset(p)
            {
                self.pes.extend_from_slice(&p[start..]);
                last = index;
            }
        }
        if self.pes.starts_with(&[0, 0, 1]) && self.pes.len() >= 9 {
            let header = 9 + usize::from(self.pes[8]);
            if let Some(data) = self.pes.get(header..)
                && let Some(pos) = first_vcl(data, codec)
            {
                let triplets = self.feed.lock().triplets();
                let sei = build_atsc_a53_sei_nalu(codec, &triplets);
                self.pes[4..6].fill(0);
                self.pes.splice(header + pos..header + pos, sei);
            }
        }
        let mut remaining = self.pes.as_slice();
        for (index, mut p) in self.packets.drain(..).enumerate() {
            if pid(&p) != video {
                self.output.extend(p);
                continue;
            }
            let cc = self.cc.get_or_insert(p[3] & 15);
            if let Some(start) = payload_offset(&p) {
                let (chunk, rest) = remaining.split_at(188 - start);
                remaining = rest;
                p[start..].copy_from_slice(chunk);
                p[3] = (p[3] & 0xf0) | *cc;
                *cc = (*cc + 1) & 15;
            } else {
                p[3] = (p[3] & 0xf0) | cc.wrapping_sub(1) & 15;
            }
            self.output.extend(p);
            if index == last {
                for chunk in remaining.chunks(184) {
                    let mut extra = [0xff; 188];
                    let [high, low] = video.to_be_bytes();
                    extra[..4].copy_from_slice(&[0x47, high, low, 0x10 | *cc]);
                    *cc = (*cc + 1) & 15;
                    let stuffing = 184 - chunk.len();
                    if stuffing > 0 {
                        extra[3] |= 0x20;
                        extra[4] = u8::try_from(stuffing - 1).unwrap();
                        if stuffing > 1 {
                            extra[5] = 0;
                        }
                    }
                    extra[4 + stuffing..].copy_from_slice(chunk);
                    self.output.extend(extra);
                }
            }
        }
    }
}
impl<R: Read> Read for TsCaptionInjector<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.offset == self.output.len() && !self.eof {
            self.output.clear();
            self.offset = 0;
            self.packet()?;
        }
        let n = buf.len().min(self.output.len() - self.offset);
        buf[..n].copy_from_slice(&self.output[self.offset..self.offset + n]);
        self.offset += n;
        Ok(n)
    }
}
/// Stop scanning as soon as the first slice header is found. Do not walk the
/// (potentially multi-megabyte) coded picture to find later NAL boundaries.
fn first_vcl(data: &[u8], codec: SeiCodec) -> Option<usize> {
    for (pos, bytes) in data.windows(4).enumerate() {
        if bytes[..3] != [0, 0, 1] {
            continue;
        }
        let header = bytes[3];
        let vcl = match codec {
            SeiCodec::H264 => matches!(header & 31, 1..=5),
            SeiCodec::Hevc => ((header >> 1) & 63) <= 31,
        };
        if vcl {
            return Some(if pos > 0 && data[pos - 1] == 0 {
                pos - 1
            } else {
                pos
            });
        }
    }
    None
}

/// Inserts a GA94 SEI NAL before the first VCL NAL, after AUD and parameter
/// sets. The original access unit is not mutated when it has no VCL NAL.
#[must_use]
pub fn inject_a53_into_annex_b(
    access_unit: &[u8],
    codec: SeiCodec,
    triplets: &[[u8; 3]],
) -> Vec<u8> {
    let insertion = first_vcl(access_unit, codec);
    let Some(at) = insertion else {
        return access_unit.to_vec();
    };
    let sei = build_atsc_a53_sei_nalu(codec, triplets);
    let mut output = Vec::with_capacity(access_unit.len() + sei.len());
    output.extend_from_slice(&access_unit[..at]);
    output.extend_from_slice(&sei);
    output.extend_from_slice(&access_unit[at..]);
    output
}

fn section_end(section: &[u8]) -> Option<usize> {
    let size = usize::from(u16::from_be_bytes([section[1] & 15, section[2]]));
    (size + 3).checked_sub(4)
}

/// Parses a single-packet PAT section and returns its PMT PID.
#[must_use]
pub fn pat_pmt_pid(packet: &[u8; 188]) -> Option<u16> {
    if packet[0] != 0x47 || packet[1] & 0x40 == 0 {
        return None;
    }
    let offset = payload_offset(packet)?;
    let pointer = usize::from(*packet.get(offset)?);
    let section = packet.get(offset + 1 + pointer..)?;
    if section.first() != Some(&0) || section.len() < 12 {
        return None;
    }
    let end = section_end(section)?;
    let program = section
        .get(8..end)?
        .as_chunks::<4>()
        .0
        .iter()
        .find(|entry| entry[..2] != [0, 0])?;
    Some(u16::from_be_bytes([program[2] & 31, program[3]]))
}

/// Returns the video elementary PID from a PMT carrying AVC or HEVC.
#[must_use]
pub fn pmt_video_pid(packet: &[u8; 188]) -> Option<(u16, SeiCodec)> {
    if packet[0] != 0x47 || packet[1] & 0x40 == 0 {
        return None;
    }
    let offset = payload_offset(packet)?;
    let pointer = usize::from(*packet.get(offset)?);
    let section = packet.get(offset + 1 + pointer..)?;
    if section.first() != Some(&2) || section.len() < 12 {
        return None;
    }
    let program_info = (usize::from(section[10] & 0x0f) << 8) | usize::from(section[11]);
    let mut pos = 12 + program_info;
    while pos + 5 <= section_end(section)?.min(section.len()) {
        let stream_type = section[pos];
        let pid = (u16::from(section[pos + 1] & 0x1f) << 8) | u16::from(section[pos + 2]);
        let es_info = (usize::from(section[pos + 3] & 0x0f) << 8) | usize::from(section[pos + 4]);
        match stream_type {
            0x1b => return Some((pid, SeiCodec::H264)),
            0x24 => return Some((pid, SeiCodec::Hevc)),
            _ => {}
        }
        pos = pos.saturating_add(5 + es_info);
    }
    None
}

fn payload_offset(packet: &[u8; 188]) -> Option<usize> {
    if packet[3] & 0x10 == 0 {
        return None;
    }
    let offset = if packet[3] & 0x20 != 0 {
        5 + usize::from(*packet.get(4)?)
    } else {
        4
    };
    (offset <= 188).then_some(offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inserts_before_avc_vcl_after_parameter_sets() {
        let au = [
            0, 0, 0, 1, 9, 0xf0, 0, 0, 0, 1, 7, 1, 0, 0, 0, 1, 8, 1, 0, 0, 0, 1, 5, 1,
        ];
        let out = inject_a53_into_annex_b(&au, SeiCodec::H264, &[[4, 0x94, 0x20]]);
        let vcl = out
            .windows(5)
            .position(|part| part == [0, 0, 0, 1, 5])
            .unwrap();
        let sei = out
            .windows(5)
            .position(|part| part == [0, 0, 0, 1, 6])
            .unwrap();
        assert!(sei < vcl);
    }
    #[test]
    fn eof_continuity_and_adaptation_fields_survive_injection() {
        let mut pat = [0xff; 188];
        pat[..17].copy_from_slice(&[
            0x47, 0x40, 0, 0x10, 0, 0, 0xb0, 13, 0, 1, 0xc1, 0, 0, 0, 1, 0xe0, 32,
        ]);
        for stream in [0x1b, 0x24] {
            let mut pmt = [0xff; 188];
            pmt[..22].copy_from_slice(&[
                0x47, 0x40, 32, 0x10, 0, 2, 0xb0, 18, 0, 1, 0xc1, 0, 0, 0xe1, 1, 0xf0, 0, stream,
                0xe1, 1, 0xf0, 0,
            ]);
            let mut input = Vec::from(pat);
            input.extend(pmt);
            let mut au = [0x55; 188];
            au[..12].copy_from_slice(&[0x47, 0x41, 1, 0x30, 7, 0x50, 0, 1, 2, 3, 4, 5]);
            au[12..26].copy_from_slice(&[
                0,
                0,
                1,
                0xe0,
                0,
                170,
                0x80,
                0,
                0,
                0,
                0,
                0,
                1,
                if stream == 0x1b { 0x65 } else { 0x26 },
            ]);
            for i in 0..20 {
                au[3] = 0x30 | (i & 15);
                input.extend(au);
            }
            let feed = Arc::new(Mutex::new(TsCaptionInjectorState::new(
                Cea608Channel::Cc1,
                Cea608Mode::RollUp2,
                false,
            )));
            feed.lock().push_cue("LIVE");
            let mut injector = TsCaptionInjector::new(&input[..], feed.clone());
            let mut output = vec![];
            injector.read_to_end(&mut output).unwrap();
            assert_eq!(output.len(), 42 * 188);
            assert_eq!(feed.lock().take_packets(), 40);
            for (index, p) in output.as_chunks::<188>().0.iter().skip(2).enumerate() {
                assert_eq!(usize::from(p[3] & 15), index % 16);
                if index % 2 == 0 {
                    assert_eq!(&p[4..12], &au[4..12]);
                    assert_eq!(&p[16..18], &[0, 0]);
                    assert!(p.windows(4).any(|w| w == b"GA94"));
                }
            }
        }
    }
    #[test]
    fn pmt_finds_avc_stream_type() {
        let mut packet = [0xff; 188];
        packet[..4].copy_from_slice(&[0x47, 0x40, 0x20, 0x10]);
        packet[4] = 0;
        let p = &mut packet[5..];
        p[..17].copy_from_slice(&[
            2, 0xb0, 0x12, 0, 1, 0xc1, 0, 0, 0xe1, 0, 0xf0, 0, 0x1b, 0xe1, 0x01, 0xf0, 0,
        ]);
        assert_eq!(pmt_video_pid(&packet), Some((257, SeiCodec::H264)));
    }
}
