//! Runtime controls that complement persistent studio commands.
use openmix_core::{AudioBusId, OutputRoutingSource, StreamProtocol};
use openmix_video::{ExternalOutputBackendKind, PixelFormat};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize)]
pub struct VirtualCameraConfig {
    pub active: Option<bool>,
    pub source: Option<OutputRoutingSource>,
    pub name: Option<String>,
    pub pixel_format: Option<VirtualCameraPixelFormat>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub enum VirtualCameraPixelFormat {
    #[serde(rename = "NV12", alias = "Nv12", alias = "nv12")]
    Nv12,
    #[serde(rename = "YUY2", alias = "Yuy2", alias = "yuy2")]
    Yuy2,
    #[serde(rename = "BGRA8", alias = "Bgra8", alias = "bgra8")]
    Bgra8,
}

impl From<VirtualCameraPixelFormat> for PixelFormat {
    fn from(format: VirtualCameraPixelFormat) -> Self {
        match format {
            VirtualCameraPixelFormat::Nv12 => Self::Nv12,
            VirtualCameraPixelFormat::Yuy2 => Self::Yuy2,
            VirtualCameraPixelFormat::Bgra8 => Self::Bgra8,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct VirtualCameraStatus {
    pub active: bool,
    pub source: OutputRoutingSource,
    pub name: String,
    pub backend: String,
    pub frames_sent: u64,
    pub vcam_registered: bool,
    pub last_error: Option<String>,
}

/// External output backends selectable over the API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalOutputBackend {
    VirtualCamera,
    Omt,
    Sdi,
    Ndi,
    Custom,
    /// In-memory test sink. Reported only.
    NullMemory,
}

impl ExternalOutputBackend {
    #[must_use]
    pub const fn from_kind(kind: ExternalOutputBackendKind) -> Self {
        match kind {
            ExternalOutputBackendKind::VirtualCamera => Self::VirtualCamera,
            ExternalOutputBackendKind::HardwareSdiPlugin => Self::Sdi,
            ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Omt) => Self::Omt,
            ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Ndi) => Self::Ndi,
            ExternalOutputBackendKind::NetworkPlugin(_) => Self::Custom,
            ExternalOutputBackendKind::NullMemorySink => Self::NullMemory,
        }
    }

    #[must_use]
    pub const fn kind(self) -> ExternalOutputBackendKind {
        match self {
            Self::VirtualCamera => ExternalOutputBackendKind::VirtualCamera,
            Self::Omt => ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Omt),
            Self::Sdi => ExternalOutputBackendKind::HardwareSdiPlugin,
            Self::Ndi => ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Ndi),
            Self::Custom => ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Custom),
            Self::NullMemory => ExternalOutputBackendKind::NullMemorySink,
        }
    }
}

/// Pixel formats accepted by external outputs. `BGRA8` and `RGBA8` keep alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExternalOutputPixelFormat {
    #[serde(rename = "NV12", alias = "Nv12", alias = "nv12")]
    Nv12,
    #[serde(rename = "UYVY", alias = "Uyvy", alias = "uyvy")]
    Uyvy,
    #[serde(rename = "YUY2", alias = "Yuy2", alias = "yuy2")]
    Yuy2,
    #[serde(rename = "BGRA8", alias = "Bgra8", alias = "bgra8")]
    Bgra8,
    #[serde(rename = "RGBA8", alias = "Rgba8", alias = "rgba8")]
    Rgba8,
    #[serde(rename = "P010LE", alias = "P010Le", alias = "p010le")]
    P010Le,
    #[serde(rename = "YUV420P", alias = "Yuv420p", alias = "yuv420p")]
    Yuv420p,
}

impl From<ExternalOutputPixelFormat> for PixelFormat {
    fn from(format: ExternalOutputPixelFormat) -> Self {
        match format {
            ExternalOutputPixelFormat::Nv12 => Self::Nv12,
            ExternalOutputPixelFormat::Uyvy => Self::Uyvy,
            ExternalOutputPixelFormat::Yuy2 => Self::Yuy2,
            ExternalOutputPixelFormat::Bgra8 => Self::Bgra8,
            ExternalOutputPixelFormat::Rgba8 => Self::Rgba8,
            ExternalOutputPixelFormat::P010Le => Self::P010Le,
            ExternalOutputPixelFormat::Yuv420p => Self::Yuv420p,
        }
    }
}

impl From<PixelFormat> for ExternalOutputPixelFormat {
    fn from(format: PixelFormat) -> Self {
        match format {
            PixelFormat::Nv12 => Self::Nv12,
            PixelFormat::Uyvy => Self::Uyvy,
            PixelFormat::Yuy2 => Self::Yuy2,
            PixelFormat::Bgra8 => Self::Bgra8,
            PixelFormat::Rgba8 => Self::Rgba8,
            PixelFormat::P010Le => Self::P010Le,
            PixelFormat::Yuv420p => Self::Yuv420p,
        }
    }
}

/// `POST /api/v1/outputs/external`. Omitted fields keep their current values.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalOutputRequest {
    pub backend: Option<ExternalOutputBackend>,
    pub target_name: Option<String>,
    pub video_source: Option<OutputRoutingSource>,
    pub audio_bus: Option<AudioBusId>,
    pub pixel_format: Option<ExternalOutputPixelFormat>,
    pub active: Option<bool>,
}

/// `GET /api/v1/outputs/external`.
#[derive(Debug, Clone, Serialize)]
pub struct ExternalOutputStatus {
    pub active: bool,
    pub backend: ExternalOutputBackend,
    pub target_name: String,
    pub video_source: OutputRoutingSource,
    pub audio_bus: AudioBusId,
    pub pixel_format: ExternalOutputPixelFormat,
    /// The running sink, for example the reachable `omt://` URL of an OMT output.
    pub active_backend: String,
    pub frames_sent: u64,
    pub last_error: Option<String>,
}

impl ExternalOutputStatus {
    /// Combines the runtime output profile with the studio's external output state.
    #[must_use]
    pub fn new(
        config: &openmix_video::ExternalOutputConfig,
        state: &openmix_core::ExternalOutputState,
    ) -> Self {
        Self {
            active: state.active,
            backend: ExternalOutputBackend::from_kind(config.backend),
            target_name: config.device_or_target_name.clone(),
            video_source: state.source,
            audio_bus: config.audio_bus,
            pixel_format: config.pixel_format.into(),
            active_backend: state.active_backend.clone(),
            frames_sent: state.frames_sent,
            last_error: state.last_error.clone(),
        }
    }
}
