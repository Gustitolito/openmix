//! Video ingest, production timing, encoding and media outputs.
#![deny(unsafe_code)]
// The registry and SDK stay safe even though the native boundary needs FFI.
pub mod captions;
#[path = "plugins/loader.rs"]
#[allow(unsafe_code)]
mod plugin_loader;
pub mod plugins;
pub use plugins::PluginStatus;
pub mod ptz;
pub use ptz::{DiscoveredPtzCamera, PtzFocusCommand};

#[forbid(unsafe_code)]
pub mod bridge;
pub mod browser;
pub use browser::{BrowserBackend, BrowserSource, CdpBrowserBackend, MockBrowserBackend};
mod call;
#[forbid(unsafe_code)]
pub mod capture;
#[cfg(target_os = "linux")]
#[forbid(unsafe_code)]
mod capture_linux;
#[cfg(any(target_os = "macos", test))]
mod capture_macos;
#[cfg(windows)]
#[allow(unsafe_code)]
mod capture_win;
#[forbid(unsafe_code)]
pub mod clock;
#[forbid(unsafe_code)]
pub mod config;
pub mod data;
#[forbid(unsafe_code)]
pub mod engine;
#[forbid(unsafe_code)]
pub mod error;
#[forbid(unsafe_code)]
pub mod ffmpeg;
#[forbid(unsafe_code)]
pub mod frame;
#[forbid(unsafe_code)]
pub mod hardware;
#[forbid(unsafe_code)]
mod iso_audio;
#[forbid(unsafe_code)]
pub mod media_job;
#[forbid(unsafe_code)]
pub mod omt;
#[forbid(unsafe_code)]
pub mod pool;
pub mod preflight;
#[forbid(unsafe_code)]
pub mod queues;
#[forbid(unsafe_code)]
pub mod recording;
mod replay;
#[forbid(unsafe_code)]
pub mod router;
#[forbid(unsafe_code)]
pub mod source;
#[forbid(unsafe_code)]
pub mod streaming;
#[forbid(unsafe_code)]
pub mod synthetic;
pub mod title;
#[forbid(unsafe_code)]
pub mod visual;

pub use bridge::*;
pub use capture::*;
pub use clock::*;
pub use config::*;
pub use data::*;
pub use engine::*;
pub use error::*;
pub use ffmpeg::*;
pub use frame::*;
pub use hardware::*;
pub use pool::*;
pub use queues::*;
pub use recording::*;
pub use router::*;
pub use source::*;
pub use streaming::*;
pub use synthetic::*;
pub use title::*;
pub use visual::*;

#[cfg(windows)]
#[allow(unsafe_code)]
#[path = "vcam/shm_win.rs"]
mod shm_win;
#[cfg(test)]
#[forbid(unsafe_code)]
mod tests;
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
#[path = "vcam/v4l2.rs"]
pub mod v4l2;
pub mod vcam;
#[cfg_attr(windows, allow(unsafe_code))]
#[cfg_attr(not(windows), forbid(unsafe_code))]
#[path = "vcam/windows_registration.rs"]
pub mod windows_registration;
pub use vcam::{NativeVirtualCameraBackend, VirtualCameraRuntimeSnapshot};
