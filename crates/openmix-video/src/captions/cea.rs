#![forbid(unsafe_code)]
//! Pure Rust CEA-608 text and ATSC A/53 GA94 SEI encoding.
//!
//! This is deliberately independent of the encoder process.  The caller feeds
//! completed cues, then asks for the data appropriate for each video frame.

use std::collections::VecDeque;

/// CEA-608 caption channel (CC1 through CC4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cea608Channel {
    Cc1 = 1,
    Cc2 = 2,
    Cc3 = 3,
    Cc4 = 4,
}

impl TryFrom<u8> for Cea608Channel {
    type Error = &'static str;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Cc1),
            2 => Ok(Self::Cc2),
            3 => Ok(Self::Cc3),
            4 => Ok(Self::Cc4),
            _ => Err("CEA-608 channel must be 1..=4"),
        }
    }
}

/// Caption presentation style used by a CEA-608 encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cea608Mode {
    RollUp2,
    RollUp3,
    RollUp4,
    PopOn,
}

/// Add odd parity to the low seven bits as required by CTA-608-E.
#[must_use]
pub fn parity_byte(byte: u8) -> u8 {
    let value = byte & 0x7f;
    if value.count_ones().is_multiple_of(2) {
        value | 0x80
    } else {
        value
    }
}

/// Stateful CEA-608 pair generator. Pairs returned by [`Self::next_pair`] are
/// already parity protected and retain their field information.
#[derive(Debug)]
pub struct Cea608Encoder {
    channel: Cea608Channel,
    mode: Cea608Mode,
    digital: VecDeque<[u8; 3]>,
    sequence: u8,
    displayed: bool,
    pairs: VecDeque<(bool, [u8; 2])>,
}

impl Cea608Encoder {
    #[must_use]
    pub fn new(channel: Cea608Channel, mode: Cea608Mode) -> Self {
        Self {
            channel,
            mode,
            digital: VecDeque::new(),
            sequence: 0,
            displayed: false,
            pairs: VecDeque::new(),
        }
    }

    fn field_two(&self) -> bool {
        matches!(self.channel, Cea608Channel::Cc3 | Cea608Channel::Cc4)
    }
    fn control_prefix(&self) -> u8 {
        match self.channel {
            Cea608Channel::Cc1 | Cea608Channel::Cc3 => 0x14,
            Cea608Channel::Cc2 | Cea608Channel::Cc4 => 0x1c,
        }
    }
    fn repeat(&mut self, first: u8, second: u8) {
        let pair = (self.field_two(), [parity_byte(first), parity_byte(second)]);
        self.pairs.extend([pair, pair]);
    }
    fn push_control(&mut self, second: u8) {
        self.repeat(self.control_prefix() | u8::from(self.field_two()), second);
    }
    fn push_text_bytes(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(2) {
            self.pairs.push_back((
                self.field_two(),
                [
                    parity_byte(chunk[0]),
                    parity_byte(*chunk.get(1).unwrap_or(&0)),
                ],
            ));
        }
    }
    fn line(&mut self, text: &str) {
        let mut bytes = Vec::new();
        let channel = self.control_prefix() & 8;
        for ch in text.chars() {
            let basic = match ch {
                'á' => 0x2a,
                'é' => 0x5c,
                'í' => 0x5e,
                'ó' => 0x5f,
                'ú' => 0x60,
                'ç' => 0x7b,
                '÷' => 0x7c,
                'Ñ' => 0x7d,
                'ñ' => 0x7e,
                ' '..='~' if !"*\\^_`{|}~".contains(ch) => ch as u8,
                _ => {
                    // Extended characters replace the preceding fallback glyph on capable receivers.
                    let mut encoded = None;
                    for (code, table) in [
                        (0x11, "®°½¿™¢£♪à\u{a0}èâêîôû"),
                        (0x12, "ÁÉÓÚÜü‘¡*’—©℠•“”ÀÂÇÈÊËëÎÏïÔÙùÛ«»"),
                        (0x13, "ÃãÍÌìÒòÕõ{}\\^_|~ÄäÖöß¥¤│ÅåØø┌┐└┘"),
                    ] {
                        if let Some(index) = table.chars().position(|v| v == ch) {
                            encoded = Some((
                                code | channel,
                                u8::try_from(index).unwrap()
                                    + if code == 0x11 { 0x30 } else { 0x20 },
                            ));
                            break;
                        }
                    }
                    if let Some((prefix, code)) = encoded {
                        if prefix & 7 != 1 {
                            bytes.push(fallback(ch));
                        }
                        self.push_text_bytes(&bytes);
                        bytes.clear();
                        self.pairs.push_back((
                            self.field_two(),
                            [parity_byte(prefix), parity_byte(code)],
                        ));
                        continue;
                    }
                    fallback(ch)
                }
            };
            bytes.push(basic);
        }
        self.push_text_bytes(&bytes);
    }

    /// Queue a finalized utterance on both the selected analog channel and digital Service 1.
    pub fn push_text(&mut self, text: &str) {
        if self.pairs.len() > 1024 || self.digital.len() > 2048 {
            self.clear();
        }
        let rows = match self.mode {
            Cea608Mode::RollUp2 => 2,
            Cea608Mode::RollUp3 => 3,
            Cea608Mode::RollUp4 | Cea608Mode::PopOn => 4,
        };
        let lines = openmix_core::wrap_caption_lines(text, 32, rows);
        if lines.is_empty() {
            return;
        }
        let pop = self.mode == Cea608Mode::PopOn;
        if pop {
            self.push_control(0x20);
            self.push_control(0x2e);
        } else {
            self.push_control(0x23 + u8::try_from(rows).unwrap());
            if self.displayed {
                self.push_control(0x2d);
            }
        }
        for (i, line) in lines.iter().enumerate() {
            if !pop && i > 0 {
                self.push_control(0x2d);
            }
            let (a, b) = if pop {
                [(0x14, 0x60), (0x14, 0x40), (0x13, 0x60), (0x13, 0x40)][lines.len() - 1 - i]
            } else {
                (0x14, 0x60)
            };
            self.repeat(a | (self.control_prefix() & 8), b);
            self.line(line);
        }
        if pop {
            self.push_control(0x2f);
        }
        self.displayed = true;
        // Delete old window, define visible bottom-centred window 0 (4 rows, 32 columns).
        let mut service = vec![0x8c, 1, 0x98, 0x38, 70, 105, 0x73, 31, 0x09];
        for (i, line) in lines.iter().enumerate() {
            if i != 0 {
                service.push(0x0d);
            }
            service.extend(
                line.chars()
                    .map(|c| u8::try_from(c).unwrap_or_else(|_| fallback(c))),
            );
        }
        for block in service.chunks(31) {
            self.packet(block);
        }
    }

    /// One complete DTVCC packet, containing a single Service 1 block.
    /// Size counts pairs including the header. A null service pads odd lengths.
    fn packet(&mut self, block: &[u8]) {
        let size = u8::try_from(block.len() + 2).unwrap().div_ceil(2);
        let mut bytes = vec![
            (self.sequence << 6) | size,
            0x20 | u8::try_from(block.len()).unwrap(),
        ];
        self.sequence = (self.sequence + 1) & 3;
        bytes.extend(block);
        if bytes.len() % 2 == 1 {
            bytes.push(0);
        }
        for (i, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
            self.digital
                .push_back([if i == 0 { 0xff } else { 0xfe }, pair[0], pair[1]]);
        }
    }

    pub fn clear(&mut self) {
        self.pairs.clear();
        self.digital.clear();
        self.displayed = false;
        self.push_control(0x2c);
        self.packet(&[0x8c, 1]);
    }

    pub fn frame_triplets(&mut self, triplets_per_frame: usize) -> Vec<[u8; 3]> {
        let count = triplets_per_frame.clamp(1, 2);
        let mut result = Vec::with_capacity(10);
        for _ in 0..count {
            let (field, [a, b]) = self.next_pair().unwrap_or((self.field_two(), [0x80, 0x80]));
            result.push([0xfc | u8::from(field), a, b]);
        }
        // Reserve the remaining A/53 frame budget for digital packet fragments.
        result.extend(self.digital.drain(..self.digital.len().min(count * 4)));
        result
    }
    #[must_use]
    pub fn next_pair(&mut self) -> Option<(bool, [u8; 2])> {
        self.pairs.pop_front()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }
}

fn fallback(ch: char) -> u8 {
    match ch {
        'Á' | 'À' | 'Â' | 'Ã' | 'Ä' | 'Å' => b'A',
        'ã' | 'ä' | 'å' => b'a',
        'É' | 'È' | 'Ê' | 'Ë' => b'E',
        'ë' => b'e',
        'Í' | 'Ì' | 'Î' | 'Ï' => b'I',
        'ì' | 'ï' => b'i',
        'Ó' | 'Ò' | 'Ô' | 'Õ' | 'Ö' | 'Ø' => b'O',
        'ò' | 'õ' | 'ö' | 'ø' => b'o',
        'Ú' | 'Ù' | 'Û' | 'Ü' => b'U',
        'ù' | 'ü' => b'u',
        'Ç' => b'C',
        '¡' => b'!',
        '—' | '–' => b'-',
        '‘' | '’' => b'\'',
        '“' | '”' => b'"',
        _ => b'?',
    }
}

/// H.264 or HEVC Annex-B codec syntax for an injected SEI NAL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeiCodec {
    H264,
    Hevc,
}

fn push_escaped(dst: &mut Vec<u8>, source: &[u8]) {
    let mut zeros = 0usize;
    for &byte in source {
        if zeros >= 2 && byte <= 3 {
            dst.push(3);
            zeros = 0;
        }
        dst.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
}

/// Build one registered ITU-T T.35 A/53 GA94 SEI NAL. `triplets` are complete
/// `cc_valid/cc_type, data_1, data_2` entries.
#[must_use]
pub fn build_atsc_a53_sei_nalu(codec: SeiCodec, triplets: &[[u8; 3]]) -> Vec<u8> {
    let count = u8::try_from(triplets.len().min(31)).unwrap();
    let mut registered = vec![
        0xb5,
        0x00,
        0x31,
        b'G',
        b'A',
        b'9',
        b'4',
        0x03,
        0x40 | count,
        0xff,
    ];
    for triplet in triplets.iter().take(usize::from(count)) {
        registered.extend_from_slice(triplet);
    }
    registered.push(0xff); // marker bits
    let mut rbsp = vec![4, u8::try_from(registered.len()).unwrap()];
    rbsp.extend_from_slice(&registered);
    rbsp.push(0x80); // rbsp_trailing_bits
    let mut output = vec![0, 0, 0, 1];
    match codec {
        SeiCodec::H264 => output.push(0x06),
        SeiCodec::Hevc => output.extend_from_slice(&[0x4e, 0x01]),
    }
    push_escaped(&mut output, &rbsp);
    output
}

/// Converts queued 608 data into a GA94 payload for one frame. Empty valid
/// triplets maintain decoder synchronization when no cue is pending.
#[must_use]
pub fn next_a53_sei(
    encoder: &mut Cea608Encoder,
    codec: SeiCodec,
    triplets_per_frame: usize,
) -> Vec<u8> {
    build_atsc_a53_sei_nalu(codec, &encoder.frame_triplets(triplets_per_frame))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parity_is_always_odd() {
        for b in 0..=127 {
            assert_eq!(parity_byte(b).count_ones() % 2, 1);
        }
    }
    #[test]
    fn emits_a53_annex_b_with_escaped_rbsp() {
        for (codec, header) in [
            (SeiCodec::H264, &[0, 0, 0, 1, 6, 4][..]),
            (SeiCodec::Hevc, &[0, 0, 0, 1, 0x4e, 1, 4][..]),
        ] {
            let sei = build_atsc_a53_sei_nalu(codec, &[[4, 0, 0], [1, 2, 3]]);
            assert!(sei.starts_with(header));
            assert!(sei.windows(4).any(|x| x == [0, 0, 3, 1]));
            assert_eq!(sei.last(), Some(&0x80));
        }
    }
    #[test]
    fn channels_modes_latin_and_dtvcc() {
        for (mode, control) in [
            (Cea608Mode::RollUp2, 0x25),
            (Cea608Mode::RollUp3, 0x26),
            (Cea608Mode::RollUp4, 0x27),
            (Cea608Mode::PopOn, 0x20),
        ] {
            let mut e = Cea608Encoder::new(Cea608Channel::Cc4, mode);
            e.push_text("áéçñ¡¿");
            let first = e.frame_triplets(2);
            assert_eq!(first[0], [0xfd, parity_byte(0x1d), parity_byte(control)]);
            assert_eq!(first[0], first[1]);
            assert_eq!(first[2][0], 0xff);
            assert_eq!(first[2][2] >> 5, 1);
            assert_eq!(first[3][0], 0xfe);
            assert!(
                e.pairs
                    .iter()
                    .any(|(_, pair)| *pair == [parity_byte(0x2a), parity_byte(0x5c)])
            );
            assert!(
                e.pairs
                    .iter()
                    .any(|(_, pair)| *pair == [parity_byte(0x19), parity_byte(0x33)])
            );
            e.clear();
            assert_eq!(e.frame_triplets(1)[0][2], parity_byte(0x2c));
        }
    }
    #[test]
    fn pop_on_has_text_and_eoc() {
        let mut e = Cea608Encoder::new(Cea608Channel::Cc1, Cea608Mode::PopOn);
        e.push_text("hello");
        let all: Vec<_> = std::iter::from_fn(|| e.next_pair()).collect();
        assert!(all.iter().any(|(_, p)| p[1] == parity_byte(0x2f)));
        assert!(all.iter().any(|(_, p)| p[0] == parity_byte(b'h')));
    }
}
