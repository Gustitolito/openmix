//! OMT framed-chunk wire format.
//!
//! Every chunk starts with an 8-byte header (`u32 LE payload_len`, `u32 LE frame_type`) followed
//! by a typed payload. Lengths and dimensions are validated before any buffer grows, so a
//! malformed or hostile peer cannot trigger unbounded allocation.

use crate::PixelFormat;
use std::io::{self, Read};

pub const HEADER_LEN: usize = 8;
pub const FRAME_VIDEO: u32 = 1;
pub const FRAME_AUDIO: u32 = 2;
pub const FRAME_METADATA: u32 = 3;
/// Largest accepted chunk payload (fits 4K RGBA/BGRA with headroom).
pub const MAX_PAYLOAD: usize = 64 * 1024 * 1024;
pub const MAX_METADATA: usize = 64 * 1024;
pub const VIDEO_HEADER_LEN: usize = 36;
pub const AUDIO_HEADER_LEN: usize = 20;
pub const MAX_DIMENSION: u32 = 8192;
/// Upper bound for one audio chunk, in sample frames per channel.
pub const MAX_AUDIO_FRAMES: u32 = 192_000;
pub const MAX_AUDIO_CHANNELS: u16 = 16;

pub const FLAG_ALPHA: u32 = 1;
pub const FLAG_PREMULTIPLIED: u32 = 2;
pub const FLAG_BT709: u32 = 4;
pub const FLAG_SILENT: u16 = 1;
/// Samples whose magnitude stays below -120 dBFS are sent as silence.
pub const SILENCE_THRESHOLD: f32 = 1.0e-6;

#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error("connection: {0}")]
    Io(#[from] io::Error),
    #[error("chunk payload of {0} bytes exceeds the limit")]
    Oversized(u64),
    #[error("unknown chunk type {0}")]
    UnknownType(u32),
    #[error("malformed chunk: {0}")]
    Malformed(&'static str),
}

/// Uncompressed video codecs carried over OMT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    Bgra,
    Rgba,
    Uyvy,
    Nv12,
}

impl Codec {
    #[must_use]
    pub const fn fourcc(self) -> [u8; 4] {
        match self {
            Self::Bgra => *b"BGRA",
            Self::Rgba => *b"RGBA",
            Self::Uyvy => *b"UYVY",
            Self::Nv12 => *b"NV12",
        }
    }

    #[must_use]
    pub fn from_fourcc(fourcc: [u8; 4]) -> Option<Self> {
        [Self::Bgra, Self::Rgba, Self::Uyvy, Self::Nv12]
            .into_iter()
            .find(|codec| codec.fourcc() == fourcc)
    }

    #[must_use]
    pub const fn pixel_format(self) -> PixelFormat {
        match self {
            Self::Bgra => PixelFormat::Bgra8,
            Self::Rgba => PixelFormat::Rgba8,
            Self::Uyvy => PixelFormat::Uyvy,
            Self::Nv12 => PixelFormat::Nv12,
        }
    }

    #[must_use]
    pub const fn from_pixel_format(format: PixelFormat) -> Option<Self> {
        match format {
            PixelFormat::Bgra8 => Some(Self::Bgra),
            PixelFormat::Rgba8 => Some(Self::Rgba),
            PixelFormat::Uyvy => Some(Self::Uyvy),
            PixelFormat::Nv12 => Some(Self::Nv12),
            PixelFormat::Yuv420p | PixelFormat::Yuy2 | PixelFormat::P010Le => None,
        }
    }

    #[must_use]
    pub const fn has_alpha(self) -> bool {
        matches!(self, Self::Bgra | Self::Rgba)
    }

    /// Tight bytes in one row of the first plane.
    const fn row_bytes(self, width: u32) -> usize {
        match self {
            Self::Bgra | Self::Rgba => width as usize * 4,
            Self::Uyvy => width as usize * 2,
            Self::Nv12 => width as usize,
        }
    }

    /// Rows of `stride` bytes in the payload (NV12 stacks the half-height UV plane).
    const fn stride_rows(self, height: u32) -> usize {
        match self {
            Self::Nv12 => height as usize + height as usize / 2,
            Self::Bgra | Self::Rgba | Self::Uyvy => height as usize,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoHeader {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub flags: u32,
    pub pts_ns: u64,
    pub stride: u32,
}

impl VideoHeader {
    /// A tightly packed header for `codec` at `width x height`.
    #[must_use]
    pub fn tight(codec: Codec, width: u32, height: u32) -> Self {
        Self {
            codec,
            width,
            height,
            fps_num: 0,
            fps_den: 1,
            flags: if codec.has_alpha() {
                FLAG_ALPHA
            } else {
                FLAG_BT709
            },
            pts_ns: 0,
            stride: u32::try_from(codec.row_bytes(width)).unwrap_or(u32::MAX),
        }
    }

    /// Validates the geometry and returns the pixel payload length it implies.
    pub fn payload_len(&self) -> Result<usize, WireError> {
        let (w, h) = (self.width, self.height);
        if w == 0 || h == 0 || w > MAX_DIMENSION || h > MAX_DIMENSION {
            return Err(WireError::Malformed("invalid video dimensions"));
        }
        let even_width = matches!(self.codec, Codec::Uyvy | Codec::Nv12);
        if (even_width && w % 2 != 0) || (self.codec == Codec::Nv12 && h % 2 != 0) {
            return Err(WireError::Malformed(
                "odd dimensions for a subsampled codec",
            ));
        }
        let stride = self.stride as usize;
        if stride < self.codec.row_bytes(w) {
            return Err(WireError::Malformed("stride shorter than a row"));
        }
        let len = stride
            .checked_mul(self.codec.stride_rows(h))
            .filter(|&len| len <= MAX_PAYLOAD - VIDEO_HEADER_LEN)
            .ok_or(WireError::Malformed("video frame too large"))?;
        Ok(len)
    }

    /// Bytes of the tightly packed frame delivered to the host.
    #[must_use]
    pub fn tight_len(&self) -> usize {
        self.codec.row_bytes(self.width) * self.codec.stride_rows(self.height)
    }

    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.codec.fourcc());
        for value in [
            self.width,
            self.height,
            self.fps_num,
            self.fps_den,
            self.flags,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&self.pts_ns.to_le_bytes());
        out.extend_from_slice(&self.stride.to_le_bytes());
    }

    fn decode(raw: &[u8; VIDEO_HEADER_LEN]) -> Result<Self, WireError> {
        let word = |at: usize| u32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]);
        let codec = Codec::from_fourcc([raw[0], raw[1], raw[2], raw[3]])
            .ok_or(WireError::Malformed("unsupported video codec"))?;
        let mut pts = [0; 8];
        pts.copy_from_slice(&raw[24..32]);
        Ok(Self {
            codec,
            width: word(4),
            height: word(8),
            fps_num: word(12),
            fps_den: word(16),
            flags: word(20),
            pts_ns: u64::from_le_bytes(pts),
            stride: word(32),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioHeader {
    pub sample_rate: u32,
    pub channels: u16,
    pub flags: u16,
    /// Sample frames per channel.
    pub frame_samples: u32,
    pub pts_ns: u64,
}

impl AudioHeader {
    #[must_use]
    pub const fn is_silent(&self) -> bool {
        self.flags & FLAG_SILENT != 0
    }

    fn sample_count(&self) -> Result<usize, WireError> {
        if !(8_000..=192_000).contains(&self.sample_rate)
            || self.channels == 0
            || self.channels > MAX_AUDIO_CHANNELS
            || self.frame_samples > MAX_AUDIO_FRAMES
        {
            return Err(WireError::Malformed("invalid audio format"));
        }
        Ok(self.frame_samples as usize * usize::from(self.channels))
    }

    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.sample_rate.to_le_bytes());
        out.extend_from_slice(&self.channels.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.frame_samples.to_le_bytes());
        out.extend_from_slice(&self.pts_ns.to_le_bytes());
    }

    fn decode(raw: &[u8; AUDIO_HEADER_LEN]) -> Self {
        let mut pts = [0; 8];
        pts.copy_from_slice(&raw[12..20]);
        Self {
            sample_rate: u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
            channels: u16::from_le_bytes([raw[4], raw[5]]),
            flags: u16::from_le_bytes([raw[6], raw[7]]),
            frame_samples: u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]),
            pts_ns: u64::from_le_bytes(pts),
        }
    }
}

/// A decoded chunk. Pixel and sample data live in the caller's [`Buffers`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// Tightly packed pixels in `Buffers::video`.
    Video(VideoHeader),
    /// Interleaved samples in `Buffers::audio` (zeros for a silent chunk).
    Audio(AudioHeader),
    Metadata(String),
}

/// Reusable decode buffers. Steady-state decoding performs no allocation.
#[derive(Debug, Default)]
pub struct Buffers {
    pub video: Vec<u8>,
    pub audio: Vec<f32>,
    scratch: Vec<u8>,
}

fn header(len: usize, kind: u32, out: &mut Vec<u8>) {
    out.extend_from_slice(&u32::try_from(len).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
}

/// Appends a video chunk. `pixels` must match `header.stride` and geometry exactly.
pub fn encode_video(
    out: &mut Vec<u8>,
    header_info: &VideoHeader,
    pixels: &[u8],
) -> Result<(), WireError> {
    if header_info.payload_len()? != pixels.len() {
        return Err(WireError::Malformed("pixel length does not match geometry"));
    }
    out.reserve(HEADER_LEN + VIDEO_HEADER_LEN + pixels.len());
    header(VIDEO_HEADER_LEN + pixels.len(), FRAME_VIDEO, out);
    header_info.encode(out);
    out.extend_from_slice(pixels);
    Ok(())
}

/// Whether every sample is below -120 dBFS.
#[must_use]
pub fn is_silent(samples: &[f32]) -> bool {
    samples.iter().all(|s| s.abs() < SILENCE_THRESHOLD)
}

/// Appends an audio chunk, omitting the sample payload for silence. Returns whether it was silent.
pub fn encode_audio(
    out: &mut Vec<u8>,
    sample_rate: u32,
    channels: u16,
    pts_ns: u64,
    samples: &[f32],
) -> Result<bool, WireError> {
    if channels == 0 || !samples.len().is_multiple_of(usize::from(channels)) {
        return Err(WireError::Malformed("partial audio frame"));
    }
    let frames = u32::try_from(samples.len() / usize::from(channels))
        .map_err(|_| WireError::Malformed("audio chunk too long"))?;
    let silent = is_silent(samples);
    let info = AudioHeader {
        sample_rate,
        channels,
        flags: if silent { FLAG_SILENT } else { 0 },
        frame_samples: frames,
        pts_ns,
    };
    info.sample_count()?;
    let body = if silent { 0 } else { samples.len() * 4 };
    header(AUDIO_HEADER_LEN + body, FRAME_AUDIO, out);
    info.encode(out);
    if !silent {
        for sample in samples {
            out.extend_from_slice(&sample.to_le_bytes());
        }
    }
    Ok(silent)
}

/// Appends a UTF-8 XML metadata chunk.
pub fn encode_metadata(out: &mut Vec<u8>, xml: &str) -> Result<(), WireError> {
    if xml.len() > MAX_METADATA {
        return Err(WireError::Oversized(xml.len() as u64));
    }
    header(xml.len(), FRAME_METADATA, out);
    out.extend_from_slice(xml.as_bytes());
    Ok(())
}

/// Reads one chunk header, rejecting oversized payloads and unknown chunk types.
pub fn read_header(reader: &mut impl Read) -> Result<(usize, u32), WireError> {
    let mut raw = [0; HEADER_LEN];
    reader.read_exact(&mut raw)?;
    let len = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let kind = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
    let len = usize::try_from(len).map_err(|_| WireError::Oversized(u64::from(len)))?;
    let limit = match kind {
        FRAME_VIDEO => MAX_PAYLOAD,
        FRAME_AUDIO => {
            AUDIO_HEADER_LEN + MAX_AUDIO_FRAMES as usize * usize::from(MAX_AUDIO_CHANNELS) * 4
        }
        FRAME_METADATA => MAX_METADATA,
        other => return Err(WireError::UnknownType(other)),
    };
    if len > limit {
        return Err(WireError::Oversized(len as u64));
    }
    Ok((len, kind))
}

/// Reads and validates one chunk.
pub fn read_frame(reader: &mut impl Read, buffers: &mut Buffers) -> Result<Frame, WireError> {
    let (len, kind) = read_header(reader)?;
    read_body(reader, len, kind, buffers)
}

/// Reads the payload announced by [`read_header`].
pub fn read_body(
    reader: &mut impl Read,
    len: usize,
    kind: u32,
    buffers: &mut Buffers,
) -> Result<Frame, WireError> {
    match kind {
        FRAME_VIDEO => read_video(reader, len, buffers),
        FRAME_AUDIO => read_audio(reader, len, buffers),
        _ => {
            fill(reader, &mut buffers.scratch, len)?;
            let text = std::str::from_utf8(&buffers.scratch)
                .map_err(|_| WireError::Malformed("metadata is not UTF-8"))?;
            Ok(Frame::Metadata(text.to_owned()))
        }
    }
}

fn fill(reader: &mut impl Read, buffer: &mut Vec<u8>, len: usize) -> Result<(), WireError> {
    buffer.clear();
    buffer.resize(len, 0);
    reader.read_exact(buffer)?;
    Ok(())
}

fn read_video(
    reader: &mut impl Read,
    len: usize,
    buffers: &mut Buffers,
) -> Result<Frame, WireError> {
    let mut raw = [0; VIDEO_HEADER_LEN];
    if len < VIDEO_HEADER_LEN {
        return Err(WireError::Malformed("truncated video header"));
    }
    reader.read_exact(&mut raw)?;
    let mut info = VideoHeader::decode(&raw)?;
    if info.payload_len()? != len - VIDEO_HEADER_LEN {
        return Err(WireError::Malformed(
            "video payload does not match geometry",
        ));
    }
    let row = info.codec.row_bytes(info.width);
    let stride = info.stride as usize;
    if stride == row {
        fill(reader, &mut buffers.video, len - VIDEO_HEADER_LEN)?;
    } else {
        fill(reader, &mut buffers.scratch, len - VIDEO_HEADER_LEN)?;
        buffers.video.clear();
        for line in buffers.scratch.chunks_exact(stride) {
            buffers.video.extend_from_slice(&line[..row]);
        }
        info.stride = u32::try_from(row).unwrap_or(u32::MAX);
    }
    Ok(Frame::Video(info))
}

fn read_audio(
    reader: &mut impl Read,
    len: usize,
    buffers: &mut Buffers,
) -> Result<Frame, WireError> {
    let mut raw = [0; AUDIO_HEADER_LEN];
    if len < AUDIO_HEADER_LEN {
        return Err(WireError::Malformed("truncated audio header"));
    }
    reader.read_exact(&mut raw)?;
    let info = AudioHeader::decode(&raw);
    let count = info.sample_count()?;
    let body = len - AUDIO_HEADER_LEN;
    buffers.audio.clear();
    if info.is_silent() {
        if body != 0 {
            return Err(WireError::Malformed("silent audio carries samples"));
        }
        buffers.audio.resize(count, 0.0);
        return Ok(Frame::Audio(info));
    }
    if body != count * 4 {
        return Err(WireError::Malformed("audio payload does not match header"));
    }
    fill(reader, &mut buffers.scratch, body)?;
    buffers
        .audio
        .extend(buffers.scratch.as_chunks::<4>().0.iter().map(|b| {
            let sample = f32::from_le_bytes(*b);
            // Non-finite samples would poison the mixer.
            if sample.is_finite() { sample } else { 0.0 }
        }));
    Ok(Frame::Audio(info))
}

/// Parsed OMT XML metadata. Unknown elements are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    /// `(program, preview)` from `<OMTTally Program="0|1" Preview="0|1" />`.
    pub tally: Option<(bool, bool)>,
    /// Text of `<OMTGroup>`.
    pub group: Option<String>,
    /// `Url` attribute of `<OMTWeb Url="..." />`.
    pub web: Option<String>,
}

fn flag(node: roxmltree::Node<'_, '_>, name: &str) -> Result<bool, WireError> {
    match node.attribute(name).map(str::trim) {
        None | Some("0" | "false") => Ok(false),
        Some("1" | "true") => Ok(true),
        Some(_) => Err(WireError::Malformed("invalid tally flag")),
    }
}

/// Parses an OMT metadata document. DTDs are rejected, so entity expansion is impossible.
pub fn parse_metadata(xml: &str) -> Result<Metadata, WireError> {
    if xml.len() > MAX_METADATA {
        return Err(WireError::Oversized(xml.len() as u64));
    }
    let document =
        roxmltree::Document::parse(xml).map_err(|_| WireError::Malformed("invalid XML"))?;
    let mut metadata = Metadata::default();
    for node in document.descendants().filter(roxmltree::Node::is_element) {
        match node.tag_name().name() {
            "OMTTally" => metadata.tally = Some((flag(node, "Program")?, flag(node, "Preview")?)),
            "OMTGroup" => {
                metadata.group = Some(node.text().unwrap_or_default().trim().to_owned());
            }
            "OMTWeb" => metadata.web = node.attribute("Url").map(str::to_owned),
            _ => {}
        }
    }
    Ok(metadata)
}

#[must_use]
pub fn tally_xml(program: bool, preview: bool) -> String {
    format!(
        r#"<OMTTally Program="{}" Preview="{}" />"#,
        u8::from(program),
        u8::from(preview)
    )
}
