use crate::{PixelFormat, VideoFrame};
use image::{RgbaImage, codecs::jpeg::JpegEncoder};
use openmix_core::ReplayCaptureProfile;
use std::io;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReplayFrameCodec {
    Jpeg {
        quality: u8,
    },
    #[cfg(test)]
    RawRgba,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Format {
    pub width: u32,
    pub height: u32,
    pub codec: ReplayFrameCodec,
}
impl Format {
    pub fn decode(self, data: &[u8]) -> io::Result<Vec<u8>> {
        match self.codec {
            ReplayFrameCodec::Jpeg { .. } => {
                image::load_from_memory_with_format(data, image::ImageFormat::Jpeg)
                    .map(|im| im.into_rgba8().into_raw())
                    .map_err(io::Error::other)
            }
            #[cfg(test)]
            ReplayFrameCodec::RawRgba => Ok(data.to_vec()),
        }
    }
}
impl ReplayFrameCodec {
    pub fn encode(
        self,
        frame: &VideoFrame,
        profile: ReplayCaptureProfile,
    ) -> io::Result<(Format, Vec<u8>)> {
        let mut bytes = Vec::new();
        frame
            .cpu_planes()
            .ok_or_else(|| io::Error::other("missing CPU video planes"))?
            .write_tight(&mut bytes)?;
        let (w, h) = (frame.width, frame.height);
        match frame.format {
            PixelFormat::Rgba8 => {}
            PixelFormat::Bgra8 => {
                for p in bytes.as_chunks_mut::<4>().0 {
                    p.swap(0, 2);
                }
            }
            format => bytes = yuv_rgba(&bytes, w as usize, h as usize, format),
        }
        let mut img =
            RgbaImage::from_raw(w, h, bytes).ok_or_else(|| io::Error::other("invalid frame"))?;
        let (mw, mh) = match profile {
            ReplayCaptureProfile::Native => (1920, 1080),
            ReplayCaptureProfile::P720 => (1280, 720),
            ReplayCaptureProfile::P540 => (960, 540),
        };
        if w > mw || h > mh {
            let width = mw.min(w * mh / h).max(2) & !1;
            let height = mh.min(h * mw / w).max(2) & !1;
            img = image::imageops::thumbnail(&img, width, height);
        }
        let format = Format {
            width: img.width(),
            height: img.height(),
            codec: self,
        };
        let data = match self {
            Self::Jpeg { quality } => {
                let mut out = Vec::new();
                JpegEncoder::new_with_quality(&mut out, quality)
                    .encode_image(&img)
                    .map_err(io::Error::other)?;
                out
            }
            #[cfg(test)]
            Self::RawRgba => img.into_raw(),
        };
        Ok((format, data))
    }
}
// Convert tightly packed limited-range BT.709 capture surfaces to RGB.
fn yuv_rgba(data: &[u8], width: usize, height: usize, format: PixelFormat) -> Vec<u8> {
    let pixels = width * height;
    let mut out = Vec::with_capacity(pixels * 4);
    for i in 0..pixels {
        let chroma = i / width / 2 * width.div_ceil(2) + (i % width) / 2;
        let packed = (i / 2) * 4;
        let (y, u, v) = match format {
            PixelFormat::Nv12 => (
                data[i],
                data[pixels + chroma * 2],
                data[pixels + chroma * 2 + 1],
            ),
            PixelFormat::P010Le => (
                data[i * 2 + 1],
                data[pixels * 2 + chroma * 4 + 1],
                data[pixels * 2 + chroma * 4 + 3],
            ),
            PixelFormat::Yuv420p => (
                data[i],
                data[pixels + chroma],
                data[pixels + width.div_ceil(2) * height.div_ceil(2) + chroma],
            ),
            PixelFormat::Uyvy => (data[i * 2 + 1], data[packed], data[packed + 2]),
            PixelFormat::Yuy2 => (data[i * 2], data[packed + 1], data[packed + 3]),
            _ => unreachable!(),
        };
        let y = (i32::from(y) - 16) * 298;
        let u = i32::from(u) - 128;
        let v = i32::from(v) - 128;
        let rgb = |x: i32| u8::try_from(((y + x + 128) >> 8).clamp(0, 255)).unwrap_or_default();
        out.extend([rgb(459 * v), rgb(-55 * u - 136 * v), rgb(541 * u), 255]);
    }
    out
}
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped fixed-point weights sum to 256 and the rounded result fits a byte"
)]
pub(super) fn blend_rgba_frames(a: &[u8], b: &[u8], alpha: f64, dst: &mut [u8]) {
    let t = (alpha.clamp(0.0, 1.0) * 256.0).round() as u32;
    for ((&a, &b), d) in a.iter().zip(b).zip(dst) {
        *d = ((u32::from(a) * (256 - t) + u32::from(b) * t + 128) >> 8) as u8;
    }
}
