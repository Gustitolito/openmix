//! Typed compositor errors and adapter selection policy.

use openmix_core::InputId;

/// Deterministic `wgpu` adapter selection policy.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AdapterSelector {
    /// Rank `DiscreteGpu > IntegratedGpu > VirtualGpu > Cpu`.
    #[default]
    Auto,
    /// Invert the ranking so software rasterizers (DX12 WARP, Vulkan Lavapipe) win.
    SoftwareFallback,
    /// First adapter whose name contains this substring (case-insensitive).
    SubstringName(String),
    /// Exact PCI vendor / device match.
    VendorDevice { vendor_id: u32, device_id: u32 },
}

/// Every failure surfaced by `openmix-compositor`.
#[derive(Debug, thiserror::Error)]
pub enum CompositorError {
    #[error("no eligible wgpu adapter found matching selector {selector:?}")]
    NoSuitableAdapter { selector: AdapterSelector },

    #[error("failed to create wgpu device: {message}")]
    DeviceRequestFailed { message: String },

    #[error(
        "production resolution {width}x{height} exceeds adapter max_texture_dimension_2d ({max_dim})"
    )]
    UnsupportedResolution {
        width: u32,
        height: u32,
        max_dim: u32,
    },

    #[error("estimated VRAM budget ({required_bytes} B) exceeds configured cap ({cap_bytes} B)")]
    VramBudgetExceeded { required_bytes: u64, cap_bytes: u64 },

    #[error("invalid video frame geometry or plane byte bounds for input {input_id}: {reason}")]
    InvalidFrameLayout {
        input_id: InputId,
        reason: &'static str,
    },

    #[error("plane {plane_index} stride {stride} is smaller than active row bytes {row_bytes}")]
    InvalidPlaneStride {
        plane_index: usize,
        stride: usize,
        row_bytes: usize,
    },

    #[error("shader module or pipeline validation failed at {stage}: {message}")]
    ShaderValidationFailed {
        stage: &'static str,
        message: String,
    },

    #[error("input capacity {capacity} exceeds the compositor graph or GPU arena limits")]
    UnsupportedInputCapacity { capacity: usize },

    #[error("NV12 readback requires an even raster, got {width}x{height}")]
    OddNv12Resolution { width: u32, height: u32 },

    #[error("GPU device lost; compositor context requires rebuild")]
    DeviceLost,
}
