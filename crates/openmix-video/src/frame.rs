use crate::{PooledFramePlanes, Rational, RationalTimestamp};
use serde::{Deserialize, Serialize};
/// Canonical uncompressed pixel memory layouts across `openmix-video` and `openmix-compositor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PixelFormat {
    /// Packed 8-bit R, G, B, A (`4` bytes/px, 1 plane).
    Rgba8,
    /// Packed 8-bit B, G, R, A (`4` bytes/px, 1 plane; native DXGI / WGC layout).
    Bgra8,
    /// Semi-planar 8-bit 4:2:0: Plane 0 = Y (`W x H`), Plane 1 = interleaved UV (`W x H/2`).
    /// Primary hardware decode/encode surface format (D3D11VA, NVDEC, QSV, VAAPI, AMF, NVENC).
    Nv12,
    /// Planar 8-bit 4:2:0 (`I420`): Plane 0 = Y (`W x H`), Plane 1 = U (`W/2 x H/2`), Plane 2 = V (`W/2 x H/2`).
    Yuv420p,
    /// Packed 8-bit 4:2:2 macro-pixel `U0 Y0 V0 Y1` (`2` bytes/px, 1 plane; SDI / capture cards).
    Uyvy,
    /// Packed 8-bit 4:2:2 macro-pixel `Y0 U0 Y1 V0` (`2` bytes/px, 1 plane; UVC / V4L2 webcams).
    Yuy2,
    /// Semi-planar 10-bit 4:2:0 in 16-bit little-endian words (MSB-aligned; HDR / 10-bit HEVC/ProRes bridge).
    P010Le,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ColorSpace {
    Bt601,
    #[default]
    Bt709,
    Bt2020,
    Srgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ColorRange {
    /// Broadcast studio swing: 8-bit Y in `16..=235`, Cb/Cr in `16..=240`.
    #[default]
    Limited,
    /// Full digital swing: 8-bit components in `0..=255` (default for `Rgba8`/`Bgra8`/`Srgb`).
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TransferCharacteristics {
    #[default]
    Bt709,
    Srgb,
    Linear,
    PqSt2084,
    HlgStdB67,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ChromaLocation {
    #[default]
    Left, // MPEG-2 / H.264 / HEVC standard
    Center, // JPEG / MPEG-1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Colorimetry {
    pub space: ColorSpace,
    pub range: ColorRange,
    pub transfer: TransferCharacteristics,
    pub chroma_location: ChromaLocation,
}

impl Colorimetry {
    pub const HD_BT709_LIMITED: Self = Self {
        space: ColorSpace::Bt709,
        range: ColorRange::Limited,
        transfer: TransferCharacteristics::Bt709,
        chroma_location: ChromaLocation::Left,
    };

    pub const SRGB_FULL: Self = Self {
        space: ColorSpace::Srgb,
        range: ColorRange::Full,
        transfer: TransferCharacteristics::Srgb,
        chroma_location: ChromaLocation::Center,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AlphaMode {
    #[default]
    Opaque,
    Straight,
    Premultiplied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FieldOrder {
    #[default]
    Progressive,
    TopFieldFirst,
    BottomFieldFirst,
}

use openmix_core::InputId;
use std::sync::Arc;
use std::time::Instant;

/// RAII lifecycle guard keeping an underlying OS GPU texture/FD alive until all `VideoFrame` clones drop.
pub trait GpuSurfaceLease: Send + Sync + std::fmt::Debug {}

/// Optional OS/GPU zero-copy surface descriptor paired with an RAII lease guard.
/// Note: Intentionally `Clone` (via `Arc<dyn GpuSurfaceLease>`) and NOT `Copy` so raw OS handles
/// (`HANDLE` / DMA-BUF `RawFd`) cannot outlive their owning resource or suffer use-after-close.
#[derive(Debug, Clone)]
pub enum GpuSurfaceHandle {
    /// Windows DXGI shared NT handle (`IDXGIResource1::CreateSharedHandle`) + D3D11 texture array subresource.
    DxgiSharedHandle {
        nt_handle: usize,
        array_slice: u32,
        keyed_mutex: bool,
        lease: Arc<dyn GpuSurfaceLease>,
    },
    /// Linux DMA-BUF file descriptor + DRM format modifier for Vulkan/VAAPI import.
    DmaBuf {
        fd: i32,
        drm_fourcc: u32,
        modifier: u64,
        offset: u32,
        pitch: u32,
        lease: Arc<dyn GpuSurfaceLease>,
    },
}

/// Backing pixel storage for a `VideoFrame`.
#[derive(Debug)]
pub enum FramePayload {
    /// Pre-allocated, 256-byte row-aligned CPU planes recycled into `FrameBufferPool` on drop.
    Cpu(PooledFramePlanes),
    /// Zero-copy GPU surface handle with an optional pre-mapped CPU fallback buffer.
    /// Contract: If `cpu_fallback` is `None` and a downstream consumer lacks matching GPU device
    /// affinity, the producer's surface-download adapter MUST materialize `Cpu` before crossing
    /// process or software-encoder boundaries.
    Gpu {
        handle: GpuSurfaceHandle,
        cpu_fallback: Option<PooledFramePlanes>,
    },
}

/// Immutable, reference-counted video frame descriptor passed zero-copy across queues,
/// compositor upload, and multi-sink encoding pipelines.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    /// Strictly increasing per-source sequence number (`0, 1, 2, ...`).
    pub sequence: u64,
    /// Owning input (`None` for composited Program / Mix / Multiview output frames).
    pub source_id: Option<InputId>,
    /// Presentation timestamp in source/production rational timebase.
    pub pts: RationalTimestamp,
    /// Optional decode timestamp (present when B-frame reordering applies prior to decode).
    pub dts: Option<RationalTimestamp>,
    /// Nominal display duration of this frame.
    pub duration: Rational,
    /// Monotonic host instant when the frame entered OpenMix.
    pub capture_instant: Instant,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub colorimetry: Colorimetry,
    pub alpha: AlphaMode,
    pub field_order: FieldOrder,
    pub payload: Arc<FramePayload>,
}

#[derive(Debug, Clone, Copy)]
pub struct FrameInfo {
    pub source_id: Option<InputId>,
    pub sequence: u64,
    pub pts: RationalTimestamp,
    pub duration: Rational,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub colorimetry: Colorimetry,
    pub alpha: AlphaMode,
}

impl FrameInfo {
    #[must_use]
    pub fn with_planes(self, planes: PooledFramePlanes) -> VideoFrame {
        VideoFrame {
            sequence: self.sequence,
            source_id: self.source_id,
            pts: self.pts,
            dts: None,
            duration: self.duration,
            capture_instant: Instant::now(),
            width: self.width,
            height: self.height,
            format: self.format,
            colorimetry: self.colorimetry,
            alpha: self.alpha,
            field_order: FieldOrder::Progressive,
            payload: Arc::new(FramePayload::Cpu(planes)),
        }
    }

    pub(crate) fn apply(self, frame: &mut VideoFrame) {
        frame.sequence = self.sequence;
        frame.source_id = self.source_id;
        frame.pts = self.pts;
        frame.dts = None;
        frame.duration = self.duration;
        frame.capture_instant = Instant::now();
        frame.colorimetry = self.colorimetry;
        frame.alpha = self.alpha;
    }
}

impl VideoFrame {
    #[must_use]
    pub fn cpu_planes(&self) -> Option<&PooledFramePlanes> {
        match &*self.payload {
            FramePayload::Cpu(planes) => Some(planes),
            FramePayload::Gpu { cpu_fallback, .. } => cpu_fallback.as_ref(),
        }
    }
}

impl PixelFormat {
    #[must_use]
    pub const fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::Rgba8 => "rgba",
            Self::Bgra8 => "bgra",
            Self::Nv12 => "nv12",
            Self::Yuv420p => "yuv420p",
            Self::Uyvy => "uyvy422",
            Self::Yuy2 => "yuyv422",
            Self::P010Le => "p010le",
        }
    }
}
