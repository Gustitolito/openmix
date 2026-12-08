//! Input pixel formats, color descriptors, zero-copy frame views, checked plane
//! validation, and 256-byte row-aligned upload packing.

use openmix_core::InputId;

use crate::error::CompositorError;

/// `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT`.
pub const ROW_ALIGNMENT: usize = 256;

/// Supported producer pixel layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompositorPixelFormat {
    Rgba8,
    Bgra8,
    Nv12,
    /// I420 planar 4:2:0.
    Yuv420p,
    /// Packed 4:2:2: `[Cb0, Y0, Cr0, Y1]`.
    Uyvy,
    /// Packed 4:2:2 (YUYV): `[Y0, Cb0, Y1, Cr0]`.
    Yuy2,
    /// Semi-planar 10-bit 4:2:0 in MSB-aligned 16-bit little-endian words.
    P010Le,
}

impl CompositorPixelFormat {
    /// Every supported format.
    pub const ALL: [Self; 7] = [
        Self::Rgba8,
        Self::Bgra8,
        Self::Nv12,
        Self::Yuv420p,
        Self::Uyvy,
        Self::Yuy2,
        Self::P010Le,
    ];

    /// Number of producer planes.
    #[must_use]
    pub const fn plane_count(self) -> usize {
        match self {
            Self::Rgba8 | Self::Bgra8 | Self::Uyvy | Self::Yuy2 => 1,
            Self::Nv12 | Self::P010Le => 2,
            Self::Yuv420p => 3,
        }
    }

    /// True for every `Y'CbCr` layout.
    #[must_use]
    pub const fn is_yuv(self) -> bool {
        !matches!(self, Self::Rgba8 | Self::Bgra8)
    }

    /// Shader format id consumed by `normalize.wgsl`.
    #[must_use]
    pub const fn shader_id(self) -> u32 {
        match self {
            Self::Rgba8 | Self::Bgra8 => 0,
            // P010Le is unpacked to NV12 topology on upload.
            Self::Nv12 | Self::P010Le => 1,
            Self::Yuv420p => 2,
            Self::Uyvy => 3,
            Self::Yuy2 => 4,
        }
    }

    /// Geometry of plane `index` for a `width x height` frame.
    #[must_use]
    pub fn plane_layout(self, index: usize, width: u32, height: u32) -> Option<PlaneLayout> {
        let w = width as usize;
        let h = height as usize;
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);
        let layout = |src_row_bytes, gpu_row_bytes, tex_width: usize, rows: usize, format| {
            Some(PlaneLayout {
                src_row_bytes,
                gpu_row_bytes,
                tex_width: u32::try_from(tex_width).ok()?,
                rows: u32::try_from(rows).ok()?,
                gpu_format: format,
            })
        };
        match (self, index) {
            (Self::Rgba8, 0) => layout(4 * w, 4 * w, w, h, PlaneTexFormat::Rgba8),
            (Self::Bgra8, 0) => layout(4 * w, 4 * w, w, h, PlaneTexFormat::Bgra8),
            (Self::Nv12 | Self::Yuv420p, 0) => layout(w, w, w, h, PlaneTexFormat::R8),
            (Self::Nv12, 1) => layout(2 * cw, 2 * cw, cw, ch, PlaneTexFormat::Rg8),
            (Self::Yuv420p, 1 | 2) => layout(cw, cw, cw, ch, PlaneTexFormat::R8),
            (Self::Uyvy | Self::Yuy2, 0) => layout(4 * cw, 4 * cw, cw, h, PlaneTexFormat::Rgba8),
            (Self::P010Le, 0) => layout(2 * w, w, w, h, PlaneTexFormat::R8),
            (Self::P010Le, 1) => layout(4 * cw, 2 * cw, cw, ch, PlaneTexFormat::Rg8),
            _ => None,
        }
    }
}

/// GPU texture format of an uploaded plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaneTexFormat {
    R8,
    Rg8,
    Rgba8,
    Bgra8,
}

impl PlaneTexFormat {
    /// The matching `wgpu` texture format (always non-sRGB `Unorm`; decoding is explicit in WGSL).
    #[must_use]
    pub const fn wgpu(self) -> wgpu::TextureFormat {
        match self {
            Self::R8 => wgpu::TextureFormat::R8Unorm,
            Self::Rg8 => wgpu::TextureFormat::Rg8Unorm,
            Self::Rgba8 => wgpu::TextureFormat::Rgba8Unorm,
            Self::Bgra8 => wgpu::TextureFormat::Bgra8Unorm,
        }
    }

    /// Bytes per texel.
    #[must_use]
    pub const fn bytes_per_texel(self) -> usize {
        match self {
            Self::R8 => 1,
            Self::Rg8 => 2,
            Self::Rgba8 | Self::Bgra8 => 4,
        }
    }
}

/// Geometry of one producer plane and its GPU texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneLayout {
    /// Active bytes per row in the producer buffer.
    pub src_row_bytes: usize,
    /// Active bytes per row in the GPU texture.
    pub gpu_row_bytes: usize,
    pub tex_width: u32,
    pub rows: u32,
    pub gpu_format: PlaneTexFormat,
}

impl PlaneLayout {
    /// 256-byte aligned GPU row pitch `P = (row_bytes + 255) & !255`.
    #[must_use]
    pub const fn padded_row_bytes(&self) -> usize {
        padded_row_bytes(self.gpu_row_bytes)
    }

    /// Bytes of a packed, padded staging copy of this plane.
    #[must_use]
    pub const fn staging_len(&self) -> usize {
        self.padded_row_bytes() * self.rows as usize
    }
}

/// `P = (row_bytes + 255) & !255`.
#[must_use]
pub const fn padded_row_bytes(row_bytes: usize) -> usize {
    (row_bytes + (ROW_ALIGNMENT - 1)) & !(ROW_ALIGNMENT - 1)
}

/// `Y'CbCr` matrix coefficients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorMatrix {
    /// `Kr = 0.2126, Kb = 0.0722`.
    #[default]
    Bt709,
    /// `Kr = 0.2990, Kb = 0.1140`.
    Bt601,
    /// `Kr = 0.2627, Kb = 0.0593`.
    Bt2020,
    /// Identity RGB for `Rgba8` / `Bgra8`.
    SrgbIdentity,
}

impl ColorMatrix {
    /// `(Kr, Kb)` luma coefficients (`SrgbIdentity` reports BT.709 for luma math).
    #[must_use]
    pub const fn kr_kb(self) -> (f32, f32) {
        match self {
            Self::Bt601 => (0.2990, 0.1140),
            Self::Bt2020 => (0.2627, 0.0593),
            Self::Bt709 | Self::SrgbIdentity => (0.2126, 0.0722),
        }
    }

    /// Shader matrix id (`0 = Bt709`, `1 = Bt601`, `2 = Bt2020`).
    #[must_use]
    pub const fn shader_id(self) -> u32 {
        match self {
            Self::Bt601 => 1,
            Self::Bt2020 => 2,
            Self::Bt709 | Self::SrgbIdentity => 0,
        }
    }

    /// SD/HD default: BT.601 for `height <= 576`, otherwise BT.709.
    #[must_use]
    pub const fn default_for_height(height: u32) -> Self {
        if height <= 576 {
            Self::Bt601
        } else {
            Self::Bt709
        }
    }
}

/// Quantization range of `Y'CbCr` codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorRange {
    /// `Y in [16, 235]`, `Cb/Cr in [16, 240]`.
    #[default]
    Limited,
    /// `[0, 255]`, chroma centered at 128.
    Full,
}

/// Alpha association of producer RGB(A) data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AlphaMode {
    /// Force `alpha = 1.0`.
    #[default]
    Opaque,
    /// RGB is unassociated; premultiplied after linearizing.
    Straight,
    /// RGB is already multiplied by alpha in encoded space.
    Premultiplied,
}

impl AlphaMode {
    /// Shader alpha id.
    #[must_use]
    pub const fn shader_id(self) -> u32 {
        match self {
            Self::Opaque => 0,
            Self::Straight => 1,
            Self::Premultiplied => 2,
        }
    }
}

/// Chroma sample siting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ChromaSiting {
    /// MPEG-2 / H.264 style centered 4:2:0 chroma.
    #[default]
    Centered,
    /// Chroma cosited with the even (left) luma sample.
    CositedLeft,
}

/// One borrowed producer plane.
#[derive(Debug, Clone, Copy)]
pub struct VideoPlaneRef<'a> {
    pub data: &'a [u8],
    pub offset: usize,
    /// Bytes per row in the producer buffer (`>= active row_bytes`).
    pub stride: usize,
}

/// Borrowed, zero-copy description of one decoded or synthetic video frame.
#[derive(Debug, Clone, Copy)]
pub struct CompositorFrameView<'a> {
    pub width: u32,
    pub height: u32,
    pub pts_ns: u64,
    pub format: CompositorPixelFormat,
    pub matrix: ColorMatrix,
    pub range: ColorRange,
    pub alpha: AlphaMode,
    pub siting: ChromaSiting,
    /// 1 plane (RGBA/BGRA/UYVY/YUY2), 2 (NV12/P010Le), or 3 (YUV420P).
    pub planes: &'a [VideoPlaneRef<'a>],
}

/// Color interpretation shared by every plane of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameColorInfo {
    pub format: CompositorPixelFormat,
    pub matrix: ColorMatrix,
    pub range: ColorRange,
    pub alpha: AlphaMode,
    pub siting: ChromaSiting,
}

/// Validates every plane of `frame` with checked integer arithmetic.
///
/// `max_dimension` is the device `max_texture_dimension_2d`.
pub fn validate_frame(
    input_id: InputId,
    frame: &CompositorFrameView<'_>,
    max_dimension: u32,
) -> Result<(), CompositorError> {
    let invalid = |reason| CompositorError::InvalidFrameLayout { input_id, reason };
    if frame.width == 0 || frame.height == 0 {
        return Err(invalid("width and height must be non-zero"));
    }
    if frame.width > max_dimension || frame.height > max_dimension {
        return Err(invalid("frame exceeds max_texture_dimension_2d"));
    }
    if frame.planes.len() != frame.format.plane_count() {
        return Err(invalid("plane count does not match pixel format"));
    }
    for (plane_index, plane) in frame.planes.iter().enumerate() {
        let layout = frame
            .format
            .plane_layout(plane_index, frame.width, frame.height)
            .ok_or_else(|| invalid("plane geometry overflow"))?;
        if plane.stride < layout.src_row_bytes {
            return Err(CompositorError::InvalidPlaneStride {
                plane_index,
                stride: plane.stride,
                row_bytes: layout.src_row_bytes,
            });
        }
        let required = plane
            .stride
            .checked_mul(layout.rows as usize - 1)
            .and_then(|bytes| bytes.checked_add(layout.src_row_bytes))
            .and_then(|bytes| bytes.checked_add(plane.offset))
            .ok_or_else(|| invalid("plane byte bounds overflow"))?;
        if plane.data.len() < required {
            return Err(invalid("plane data is shorter than offset + stride * rows"));
        }
    }
    Ok(())
}

/// Copies plane `plane_index` of a validated `frame` into `dst` at 256-byte aligned
/// row pitch, zeroing padding bytes and unpacking `P010Le` words (`word >> 8`).
///
/// `dst` is resized to exactly [`PlaneLayout::staging_len`] (reusing its capacity).
pub fn pack_plane(frame: &CompositorFrameView<'_>, plane_index: usize, dst: &mut Vec<u8>) {
    let Some(layout) = frame
        .format
        .plane_layout(plane_index, frame.width, frame.height)
    else {
        dst.clear();
        return;
    };
    let plane = &frame.planes[plane_index];
    let pitch = layout.padded_row_bytes();
    dst.clear();
    dst.resize(layout.staging_len(), 0);
    for row in 0..layout.rows as usize {
        let src_start = plane.offset + row * plane.stride;
        let src = &plane.data[src_start..src_start + layout.src_row_bytes];
        let out = &mut dst[row * pitch..row * pitch + layout.gpu_row_bytes];
        if frame.format == CompositorPixelFormat::P010Le {
            // MSB-aligned little-endian 16-bit words: the high byte is `word >> 8`.
            for (texel, word) in out.iter_mut().zip(src.as_chunks::<2>().0) {
                *texel = word[1];
            }
        } else {
            out.copy_from_slice(src);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view<'a>(
        format: CompositorPixelFormat,
        width: u32,
        height: u32,
        planes: &'a [VideoPlaneRef<'a>],
    ) -> CompositorFrameView<'a> {
        CompositorFrameView {
            width,
            height,
            pts_ns: 0,
            format,
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
            alpha: AlphaMode::Opaque,
            siting: ChromaSiting::Centered,
            planes,
        }
    }

    #[test]
    fn padded_pitch_rounds_up_to_256() {
        assert_eq!(padded_row_bytes(1), 256);
        assert_eq!(padded_row_bytes(256), 256);
        assert_eq!(padded_row_bytes(257), 512);
    }

    #[test]
    fn odd_dimensions_round_chroma_up() {
        let layout = CompositorPixelFormat::Nv12.plane_layout(1, 65, 33).unwrap();
        assert_eq!((layout.tex_width, layout.rows), (33, 17));
        assert_eq!(layout.src_row_bytes, 66);
        let uyvy = CompositorPixelFormat::Uyvy.plane_layout(0, 65, 33).unwrap();
        assert_eq!((uyvy.tex_width, uyvy.src_row_bytes), (33, 132));
    }

    #[test]
    fn short_plane_is_rejected() {
        let data = [0_u8; 10];
        let planes = [VideoPlaneRef {
            data: &data,
            offset: 0,
            stride: 8,
        }];
        let frame = view(CompositorPixelFormat::Rgba8, 2, 2, &planes);
        let err = validate_frame(InputId::new(), &frame, 8192).unwrap_err();
        assert!(matches!(err, CompositorError::InvalidFrameLayout { .. }));
    }

    #[test]
    fn small_stride_is_rejected() {
        let data = [0_u8; 64];
        let planes = [VideoPlaneRef {
            data: &data,
            offset: 0,
            stride: 7,
        }];
        let frame = view(CompositorPixelFormat::Rgba8, 2, 2, &planes);
        let err = validate_frame(InputId::new(), &frame, 8192).unwrap_err();
        assert!(matches!(
            err,
            CompositorError::InvalidPlaneStride {
                plane_index: 0,
                stride: 7,
                row_bytes: 8
            }
        ));
    }

    #[test]
    fn p010_unpacks_msb_bytes() {
        // 2x2 luma, words 0xAB40 -> 0xAB.
        let luma = [0x40_u8, 0xAB, 0x40, 0xCD, 0x40, 0x12, 0x40, 0x34];
        let chroma = [0x00_u8, 0x80, 0x00, 0x90];
        let planes = [
            VideoPlaneRef {
                data: &luma,
                offset: 0,
                stride: 4,
            },
            VideoPlaneRef {
                data: &chroma,
                offset: 0,
                stride: 4,
            },
        ];
        let frame = view(CompositorPixelFormat::P010Le, 2, 2, &planes);
        validate_frame(InputId::new(), &frame, 8192).unwrap();
        let mut out = Vec::new();
        pack_plane(&frame, 0, &mut out);
        assert_eq!(out.len(), 512);
        assert_eq!(&out[0..2], &[0xAB, 0xCD]);
        assert_eq!(&out[256..258], &[0x12, 0x34]);
        assert!(out[2..256].iter().all(|&b| b == 0));
        pack_plane(&frame, 1, &mut out);
        assert_eq!(&out[0..2], &[0x80, 0x90]);
    }
}
