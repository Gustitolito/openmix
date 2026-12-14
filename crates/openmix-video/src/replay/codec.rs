use crate::{PixelFormat, VideoFrame};
use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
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
#[derive(Debug, Default)]
pub(super) struct EncodeScratch {
    rgb: Vec<u8>,
    jpeg: Vec<u8>,
    x_map: Vec<usize>,
}

impl ReplayFrameCodec {
    pub fn encode(
        self,
        frame: &VideoFrame,
        profile: ReplayCaptureProfile,
        scratch: &mut EncodeScratch,
    ) -> io::Result<(Format, Vec<u8>)> {
        let (width, height) = scratch.sample(frame, profile)?;
        let format = Format {
            width,
            height,
            codec: self,
        };
        let data = match self {
            Self::Jpeg { quality } => {
                scratch.jpeg.clear();
                JpegEncoder::new_with_quality(&mut scratch.jpeg, quality)
                    .encode(&scratch.rgb, width, height, ExtendedColorType::Rgb8)
                    .map_err(io::Error::other)?;
                scratch.jpeg.clone()
            }
            #[cfg(test)]
            Self::RawRgba => scratch.raw_rgba(frame, width, height),
        };
        Ok((format, data))
    }
}

impl EncodeScratch {
    #[cfg(test)]
    fn raw_rgba(&self, frame: &VideoFrame, width: u32, height: u32) -> Vec<u8> {
        let mut pixels: Vec<_> = self
            .rgb
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|&[r, g, b]| [r, g, b, 255])
            .collect();
        if matches!(frame.format, PixelFormat::Rgba8 | PixelFormat::Bgra8) {
            let planes = frame.cpu_planes().unwrap();
            let stride = planes.plane_layout(0).unwrap().stride_bytes;
            let bytes = planes.plane_bytes(0).unwrap();
            for (y, row) in pixels.chunks_exact_mut(width as usize * 4).enumerate() {
                let sy = (2 * y + 1) * frame.height as usize / (2 * height as usize);
                for (pixel, &x) in row.as_chunks_mut::<4>().0.iter_mut().zip(&self.x_map) {
                    pixel[3] = bytes[sy * stride + x * 4 + 3];
                }
            }
        }
        pixels
    }

    fn sample(
        &mut self,
        frame: &VideoFrame,
        profile: ReplayCaptureProfile,
    ) -> io::Result<(u32, u32)> {
        let planes = frame
            .cpu_planes()
            .ok_or_else(|| io::Error::other("missing CPU video planes"))?;
        let (src_width, src_height) = (frame.width, frame.height);
        let (mw, mh) = match profile {
            ReplayCaptureProfile::Native => (1920, 1080),
            ReplayCaptureProfile::P720 => (1280, 720),
            ReplayCaptureProfile::P540 => (960, 540),
        };
        let (width, height) = if src_width > mw || src_height > mh {
            (
                (src_width * mh / src_height).clamp(2, mw) & !1,
                (src_height * mw / src_width).clamp(2, mh) & !1,
            )
        } else {
            (src_width, src_height)
        };
        let pitch = width as usize * 3;
        self.rgb.resize(pitch * height as usize, 0);
        // Nearest source pixel at each destination pixel center.
        self.x_map.clear();
        self.x_map
            .extend((0..width).map(|x| ((2 * x + 1) * src_width / (2 * width)) as usize));
        let plane = |i| {
            let layout = planes.plane_layout(i)?;
            Some((planes.plane_bytes(i)?, layout.stride_bytes))
        };
        let missing = || io::Error::other("missing capture plane");
        let (first, stride) = plane(0).ok_or_else(missing)?;
        let uv = plane(1);
        let v = plane(2);
        for (y, row) in self.rgb.chunks_exact_mut(pitch).enumerate() {
            let sy = (2 * y + 1) * src_height as usize / (2 * height as usize);
            let src = &first[sy * stride..][..stride];
            let dst = row.as_chunks_mut::<3>().0;
            match frame.format {
                PixelFormat::Rgba8 => {
                    packed_rgb::<false>(src, dst, &self.x_map, src_width == width);
                }
                PixelFormat::Bgra8 => packed_rgb::<true>(src, dst, &self.x_map, src_width == width),
                format => {
                    let chroma = |(bytes, pitch)| chroma_row(bytes, pitch, sy);
                    let u_row = uv.map_or(&[][..], chroma);
                    let v_row = v.map_or(&[][..], chroma);
                    for (pixel, &x) in dst.iter_mut().zip(&self.x_map) {
                        let c = x / 2;
                        let (luma, u, v) = match format {
                            PixelFormat::Nv12 => (src[x], u_row[2 * c], u_row[2 * c + 1]),
                            PixelFormat::P010Le => {
                                (src[2 * x + 1], u_row[4 * c + 1], u_row[4 * c + 3])
                            }
                            PixelFormat::Yuv420p => (src[x], u_row[c], v_row[c]),
                            PixelFormat::Uyvy => (src[2 * x + 1], src[4 * c], src[4 * c + 2]),
                            PixelFormat::Yuy2 => (src[2 * x], src[4 * c + 1], src[4 * c + 3]),
                            _ => unreachable!(),
                        };
                        *pixel = yuv_rgb(luma, u, v);
                    }
                }
            }
        }
        Ok((width, height))
    }
}

fn chroma_row(bytes: &[u8], pitch: usize, sy: usize) -> &[u8] {
    &bytes[sy / 2 * pitch..][..pitch]
}

fn packed_rgb<const BGRA: bool>(src: &[u8], dst: &mut [[u8; 3]], map: &[usize], native: bool) {
    let pixels = src.as_chunks::<4>().0;
    let rgb = |[r, g, b, _]: [u8; 4]| if BGRA { [b, g, r] } else { [r, g, b] };
    if native {
        for (out, &pixel) in dst.iter_mut().zip(pixels) {
            *out = rgb(pixel);
        }
    } else {
        for (out, &x) in dst.iter_mut().zip(map) {
            *out = rgb(pixels[x]);
        }
    }
}

// Limited-range BT.709 capture surfaces.
fn yuv_rgb(y: u8, u: u8, v: u8) -> [u8; 3] {
    let y = (i32::from(y) - 16) * 298;
    let u = i32::from(u) - 128;
    let v = i32::from(v) - 128;
    let rgb = |x: i32| u8::try_from(((y + x + 128) >> 8).clamp(0, 255)).unwrap_or_default();
    [rgb(459 * v), rgb(-55 * u - 136 * v), rgb(541 * u)]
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
