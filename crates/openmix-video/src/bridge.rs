use crate::{
    Colorimetry, FrameBufferPool, PixelFormat, VideoError, VideoFrame, VideoSink, VideoSource,
};
use openmix_core::{AudioBusId, FrameRate, InputId, OutputRoutingSource};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Non-blocking frame delivery boundary from `openmix-video` to `openmix-compositor` (`SPEC-03` §2.1).
pub trait CompositorFrameSink: Send + Sync + std::fmt::Debug {
    /// Publishes the frame scheduled for the current/upcoming Master Clock tick.
    fn submit_input_frame(&self, input_id: InputId, frame: Arc<VideoFrame>);
    /// Notifies the compositor that an input was removed so its cached GPU texture slab can be recycled.
    fn clear_input(&self, input_id: InputId);
}

/// Composited frame harvested from `openmix-compositor` (`SPEC-03` §6.1 `ReadbackFrame` or pooled `VideoFrame`).
#[derive(Debug, Clone)]
pub enum CompositorOutputFrame {
    /// Zero-copy wrapper around `openmix_compositor::ReadbackFrame` (`Rgba8` or `Nv12` tightly packed `Arc<[u8]>`).
    TightReadback {
        tick_id: u64,
        pts_ns: u64,
        frame_rate: FrameRate,
        width: u32,
        height: u32,
        format: PixelFormat, // PixelFormat::Rgba8 or PixelFormat::Nv12
        colorimetry: Colorimetry,
        data: Arc<[u8]>,
    },
    /// Pooled 256-byte row-aligned frame (or GPU shared surface handle for direct hardware encode).
    Pooled(Arc<VideoFrame>),
}

/// Non-blocking consumer of composited output frames read back from `openmix-compositor` (`SPEC-03` §6.1).
pub trait CompositorOutputTap: Send + Sync + std::fmt::Debug {
    /// Polls the next harvested composited frame for a routing target (e.g. `Program` or `Mix(Mix2)`).
    fn try_recv_output(&self, source: OutputRoutingSource) -> Option<CompositorOutputFrame>;
}

pub trait ReferenceClock: Send + Sync + std::fmt::Debug {
    fn sample_rate(&self) -> u32;
    fn samples_processed(&self) -> u64;
    fn now_pts_us(&self) -> i64;
    fn output_latency_samples(&self) -> u32;
}

/// Single-producer SPSC handle owned exclusively by one input's decode/capture thread
/// (1:1 wrapper over `openmix_audio::AudioInputProducer` in `SPEC-05` §7.1).
pub trait AudioIngestStream: Send + std::fmt::Debug {
    /// Pushes as many complete interleaved frames (`samples.len() / channels()`) as fit without blocking.
    /// Returns the number of **frames** written. `openmix-audio` performs ASRC + PI drift compensation.
    fn push_interleaved(&mut self, samples: &[f32]) -> usize;
    fn available_frames(&self) -> usize;
    fn capacity_frames(&self) -> usize;
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u8;
    fn input_id(&self) -> InputId;
    /// Discard queued audio when a seek or stream discontinuity changes the timeline.
    fn flush(&mut self) {}
}

/// Single-consumer SPSC handle owned exclusively by one output encoder/muxer thread
/// (1:1 wrapper over `openmix_audio::AudioBusConsumer` in `SPEC-05` §7.1).
pub trait AudioBusTap: Send + std::fmt::Debug {
    /// Pops up to `dst.len() / 2` stereo interleaved frames (`[L0, R0, L1, R1, ...]`) without blocking.
    /// Returns the number of stereo **frames** written into `dst`. Zero heap allocation!
    fn pop_stereo_interleaved(&mut self, dst: &mut [f32]) -> usize;
    fn available_frames(&self) -> usize;
    fn bus(&self) -> AudioBusId;
    fn sample_rate(&self) -> u32;
    /// Cumulative stereo frames read by this tap (exact rational PTS = `samples_read / sample_rate`).
    fn samples_read(&self) -> u64;
    /// Cumulative stereo frames dropped by the RT thread if this consumer ever lagged behind ring capacity.
    fn dropped_frames(&self) -> u64;
}

/// Factory injected by `openmix-app` allowing `VideoEngine` to attach SPSC audio streams on demand.
pub trait AudioBridgeFactory: Send + Sync + std::fmt::Debug {
    /// Allocates/attaches an `AudioInputProducer` for `input_id` at `(source_sample_rate, channels)`.
    fn attach_input_ingest(
        &self,
        input_id: InputId,
        source_sample_rate: u32,
        channels: u8,
    ) -> Option<Box<dyn AudioIngestStream>>;

    /// Allocates/attaches an `AudioBusConsumer` tap (`up to MAX_SINKS_PER_BUS = 4` in `SPEC-05` §2.4) for `bus`.
    fn attach_input_tap(&self, _input: InputId) -> Option<Box<dyn AudioBusTap>> {
        None
    }
    fn attach_bus_tap(&self, bus: AudioBusId) -> Option<Box<dyn AudioBusTap>>;

    fn attach_mix_minus_tap(
        &self,
        _bus: AudioBusId,
        _exclude_input: InputId,
    ) -> Option<Box<dyn AudioBusTap>> {
        None
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureFormatDescriptor {
    pub width: u32,
    pub height: u32,
    pub fps: FrameRate,
    /// Wire/sensor pixel encoding: `"NV12"`, `"YUY2"`, `"UYVY"`, `"BGRA"`, `"MJPG"`, `"H264"`.
    pub wire_encoding: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureDeviceDescriptor {
    /// Stable OS identifier (`MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK` on Windows;
    /// `/dev/v4l/by-id/...` or `/dev/videoN` on Linux; `"mock://cam0"` in headless tests).
    pub device_id: String,
    pub display_name: String,
    pub backend: &'static str, // "media-foundation", "directshow-bridge", "v4l2", "mock"
    pub formats: Vec<CaptureFormatDescriptor>,
}

pub trait CaptureDeviceBackend: Send + Sync + std::fmt::Debug {
    fn enumerate_devices(&self) -> Result<Vec<CaptureDeviceDescriptor>, VideoError>;
    fn open_device(
        &self,
        input_id: openmix_core::InputId,
        config: &openmix_core::InputSourceConfig,
        pool: std::sync::Arc<FrameBufferPool>,
        audio_ingest: Option<Box<dyn AudioIngestStream>>,
    ) -> Result<Box<dyn VideoSource>, VideoError>;
}

/// Safe Rust plugin trait for optional out-of-tree network protocols (e.g. NDI runtime bridge,
/// WebRTC WHIP/WHEP GStreamer/str0m adapter). Registered on `VideoEngineBuilder`.
pub trait ExternalMediaPlugin: Send + Sync + std::fmt::Debug {
    fn protocol(&self) -> openmix_core::StreamProtocol;
    fn metadata(&self) -> Option<crate::plugins::PluginMetadata> {
        None
    }

    fn discover_sources(&self) -> Vec<DiscoveredNetworkSource>;
    fn open_source(
        &self,
        input_id: openmix_core::InputId,
        url: &str,
        latency_ms: u32,
        pool: std::sync::Arc<FrameBufferPool>,
        audio_ingest: Option<Box<dyn AudioIngestStream>>,
    ) -> Result<Box<dyn VideoSource>, VideoError>;
    fn open_sink(&self, config: &ExternalOutputConfig) -> Result<Box<dyn VideoSink>, VideoError>;
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredNetworkSource {
    pub protocol: openmix_core::StreamProtocol,
    pub name: String,
    pub url: String,
}

impl std::fmt::Debug for DiscoveredNetworkSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscoveredNetworkSource")
            .field("protocol", &self.protocol)
            .field("name", &self.name)
            .field("url", &crate::redact_media_url(&self.url))
            .finish()
    }
}

use crate::ExternalOutputConfig;

pub use AudioBridgeFactory as AudioBridge;

#[derive(Debug, Clone, Copy)]
pub struct CompositorFrameView<'a> {
    pub frame: &'a VideoFrame,
    pub pts_ns: u64,
}

impl<'a> CompositorFrameView<'a> {
    #[must_use]
    pub fn new(frame: &'a VideoFrame) -> Self {
        Self {
            frame,
            pts_ns: u64::try_from(frame.pts.to_nanos().max(0)).unwrap_or(u64::MAX),
        }
    }

    #[must_use]
    pub fn plane(self, index: usize) -> Option<(crate::PlaneLayout, &'a [u8])> {
        let planes = self.frame.cpu_planes()?;
        Some((planes.plane_layout(index)?, planes.slab_bytes()))
    }
}

#[derive(Debug, Clone)]
pub struct ReadbackFrame {
    pub tick_id: u64,
    pub pts_ns: u64,
    pub frame_rate: FrameRate,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub colorimetry: Colorimetry,
    pub data: Arc<[u8]>,
}

impl From<ReadbackFrame> for CompositorOutputFrame {
    fn from(frame: ReadbackFrame) -> Self {
        Self::TightReadback {
            tick_id: frame.tick_id,
            pts_ns: frame.pts_ns,
            frame_rate: frame.frame_rate,
            width: frame.width,
            height: frame.height,
            format: frame.format,
            colorimetry: frame.colorimetry,
            data: frame.data,
        }
    }
}

impl CompositorOutputFrame {
    #[must_use]
    pub fn geometry(&self) -> (u32, u32, PixelFormat) {
        match self {
            Self::TightReadback {
                width,
                height,
                format,
                ..
            } => (*width, *height, *format),
            Self::Pooled(frame) => (frame.width, frame.height, frame.format),
        }
    }

    pub fn write_tight(&self, mut writer: impl std::io::Write) -> std::io::Result<()> {
        match self {
            Self::TightReadback {
                width,
                height,
                format,
                data,
                ..
            } => {
                if crate::pool::tight_size(*width, *height, *format) != Some(data.len()) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "invalid readback size",
                    ));
                }
                writer.write_all(data)
            }
            Self::Pooled(frame) => frame
                .cpu_planes()
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "GPU surface has no CPU fallback",
                    )
                })?
                .write_tight(writer),
        }
    }
}

// The serde adapter interns these fixed backend names rather than borrowing them.
type ScreenBackendName = &'static str;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayCaptureDescriptor {
    pub index: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
    #[serde(deserialize_with = "deserialize_screen_backend")]
    pub backend: ScreenBackendName,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowCaptureDescriptor {
    pub title: String,
    pub handle: u64,
    pub app_name: String,
    #[serde(deserialize_with = "deserialize_screen_backend")]
    pub backend: ScreenBackendName,
}

fn deserialize_screen_backend<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<&'static str, D::Error> {
    const BACKENDS: &[&str] = &[
        "dxgi-duplication",
        "wgc",
        "x11",
        "pipewire",
        "avfoundation",
        "mock",
    ];
    let backend = String::deserialize(deserializer)?;
    BACKENDS
        .iter()
        .copied()
        .find(|name| *name == backend)
        .ok_or_else(|| serde::de::Error::unknown_variant(&backend, BACKENDS))
}

pub trait ScreenCaptureBackend: Send + Sync + std::fmt::Debug {
    fn enumerate_displays(&self) -> Result<Vec<DisplayCaptureDescriptor>, VideoError> {
        Ok(Vec::new())
    }

    fn enumerate_windows(&self) -> Result<Vec<WindowCaptureDescriptor>, VideoError> {
        Ok(Vec::new())
    }

    fn open_screen_source(
        &self,
        input_id: InputId,
        target: &openmix_core::ScreenCaptureTarget,
        capture_cursor: bool,
        pool: Arc<FrameBufferPool>,
    ) -> Result<Box<dyn VideoSource>, VideoError>;
}

/// App-provided adapters for virtual cameras and local or external playout devices.
pub trait ExternalOutputBackend: Send + Sync + std::fmt::Debug {
    fn open_output(&self, config: &ExternalOutputConfig) -> Result<Box<dyn VideoSink>, VideoError>;
}

pub trait CoreCommandSender: Send + Sync + std::fmt::Debug {
    fn try_send_core(&self, cmd: openmix_core::CoreCommand) -> Result<(), VideoError>;

    /// Session-bound worker telemetry. Queued writers must preserve the source
    /// revision through admission and reject reports from retired productions.
    fn try_send_core_in_session(
        &self,
        _session_revision: u64,
        cmd: openmix_core::CoreCommand,
    ) -> Result<(), VideoError> {
        self.try_send_core(cmd)
    }
}
