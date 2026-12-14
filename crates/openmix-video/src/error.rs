use crate::{
    CaptureDeviceDescriptor, DiscoveredNetworkSource, DisplayCaptureDescriptor, HwCapabilities,
    PixelFormat, WindowCaptureDescriptor,
};
use openmix_core::{InputId, StreamProtocol};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VideoError {
    #[error("invalid dimensions {width}x{height} for pixel format {format:?}")]
    InvalidDimensions {
        width: u32,
        height: u32,
        format: PixelFormat,
    },

    #[error("invalid frame rate {num}/{den}: numerator and denominator must be > 0")]
    InvalidFrameRate { num: u32, den: u32 },

    #[error("frame buffer pool exhausted (limit {max_bytes} bytes)")]
    PoolExhausted { max_bytes: usize },

    #[error("media backend '{backend}' unavailable: {reason}")]
    BackendUnavailable {
        backend: &'static str,
        reason: String,
    },

    #[error("external protocol plugin not registered for {0:?}")]
    PluginUnavailable(StreamProtocol),

    #[error("source not found: {0}")]
    SourceNotFound(InputId),

    #[error("source {id} does not support operation '{op}'")]
    UnsupportedSourceOperation { id: InputId, op: &'static str },

    #[error("capture device '{device_id}' not found or busy: {detail}")]
    DeviceOpenFailed { device_id: String, detail: String },

    #[error("media open/probe failed for '{redacted_target}': {reason}")]
    MediaProbeFailed {
        redacted_target: String,
        reason: String,
    },

    #[error("title SVG template error: {reason}")]
    TitleRenderError { reason: String },

    #[error("encoder initialization failed across all fallbacks: {reason}")]
    EncoderInitFailed { reason: String },

    #[error("invalid stream channel {channel}: expected 1..=3")]
    StreamChannelOutOfRange { channel: u8 },

    #[error(
        "insufficient disk space at '{path}': {available_bytes} bytes free (minimum {required_bytes})"
    )]
    InsufficientDiskSpace {
        path: String,
        available_bytes: u64,
        required_bytes: u64,
    },

    #[error("recording I/O error at '{path}': {reason}")]
    RecordingIoError { path: String, reason: String },

    #[error("control queue full or engine shut down")]
    EngineDisconnected,
}

#[derive(Debug, Clone, PartialEq)]
pub enum VideoEvent {
    ReplayExportFinished {
        event_id: openmix_core::ReplayEventId,
        path: std::path::PathBuf,
    },
    ReplayExportFailed {
        event_id: openmix_core::ReplayEventId,
        reason: String,
    },
    ScreenSourcesEnumerated {
        displays: Vec<DisplayCaptureDescriptor>,
        windows: Vec<WindowCaptureDescriptor>,
    },
    DevicesEnumerated {
        capture_devices: Vec<CaptureDeviceDescriptor>,
        discovered_network: Vec<DiscoveredNetworkSource>,
        hw_capabilities: HwCapabilities,
    },
    HwAccelFallback {
        context: String,
        requested: String,
        selected: String,
        reason: String,
    },
    RecordingStarted {
        path: std::path::PathBuf,
        is_dual: bool,
    },
    RecordingSegmentRotated {
        previous_path: std::path::PathBuf,
        new_path: std::path::PathBuf,
    },
    RecordingStopped {
        path: std::path::PathBuf,
        duration_ms: u64,
        bytes_written: u64,
    },
    IsoRecordingStarted {
        active_inputs: Vec<InputId>,
        directory: std::path::PathBuf,
    },
    IsoRecordingStopped {
        files_finalized: usize,
    },
    LowDiskSpaceWarning {
        path: std::path::PathBuf,
        available_bytes: u64,
    },
    RecordingStoppedDiskFull {
        path: std::path::PathBuf,
    },
}
