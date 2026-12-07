//! Video decode, capture, encoding, and network transport pipelines for OpenMix.

/// Standard pixel formats supported across the OpenMix video pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// 8-bit RGBA linear/sRGB surface.
    Rgba8,
    /// 8-bit BGRA surface (native Windows DXGI layout).
    Bgra8,
    /// Semi-planar 4:2:0 YUV (NV12) hardware decode/encode layout.
    Nv12,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_formats_are_distinct() {
        assert_ne!(PixelFormat::Rgba8, PixelFormat::Nv12);
    }
}
