//! Runtime controls that complement persistent studio commands.
use openmix_core::OutputRoutingSource;
use openmix_video::PixelFormat;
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
