//! Tight, limited-range BT.709 YUV and full-range RGB.
#![forbid(unsafe_code)]
use crate::PixelFormat;

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraFormat {
    Bgra8 = 1,
    Nv12 = 2,
    Yuy2 = 3,
    Rgb24 = 4,
}
impl CameraFormat {
    pub(crate) fn size(self, width: u32, height: u32) -> Option<usize> {
        if !(1..=3840).contains(&width) || !(1..=2160).contains(&height) {
            return None;
        }
        let count = width as usize * height as usize;
        match self {
            Self::Bgra8 => Some(count * 4),
            Self::Rgb24 => Some(count * 3),
            Self::Nv12 if (width | height) & 1 == 0 => Some(count * 3 / 2),
            Self::Yuy2 if width & 1 == 0 => Some(count * 2),
            _ => None,
        }
    }
}
fn byte(v: i32) -> u8 {
    u8::try_from(v.clamp(0, 255)).unwrap()
}
fn yuv([r, g, b]: [i32; 3]) -> [u8; 3] {
    [
        byte(16 + ((47 * r + 157 * g + 16 * b + 128) >> 8)),
        byte(128 + ((-26 * r - 87 * g + 113 * b + 128) >> 8)),
        byte(128 + ((112 * r - 102 * g - 10 * b + 128) >> 8)),
    ]
}
/// Converts tightly packed planes. Invalid lengths or incompatible geometry leave scratch untouched.
pub fn convert(
    src: &[u8],
    width: u32,
    height: u32,
    input: PixelFormat,
    output: CameraFormat,
    dst: &mut Vec<u8>,
) -> Result<(), &'static str> {
    use CameraFormat::{Bgra8, Nv12, Yuy2};
    let source = match input {
        PixelFormat::Nv12 => Nv12,
        PixelFormat::Rgba8 | PixelFormat::Bgra8 => Bgra8,
        _ => return Err("unsupported camera input"),
    };
    if source.size(width, height) != Some(src.len()) {
        return Err("invalid camera input size");
    }
    dst.resize(
        output
            .size(width, height)
            .ok_or("invalid camera output size")?,
        0,
    );
    if source == output && input != PixelFormat::Rgba8 {
        dst.copy_from_slice(src);
        return Ok(());
    }
    let stride = width as usize;
    let count = stride * height as usize;
    let uv = |index: usize| count + index / stride / 2 * stride + ((index % stride) & !1);
    let rgb = |index: usize| {
        if input == PixelFormat::Nv12 {
            let y = 298 * (i32::from(src[index]) - 16);
            let chroma = uv(index);
            let u = i32::from(src[chroma]) - 128;
            let v = i32::from(src[chroma + 1]) - 128;
            return [y + 459 * v, y - 55 * u - 136 * v, y + 541 * u]
                .map(|c| ((c + 128) >> 8).clamp(0, 255));
        }
        let pixel = &src[4 * index..];
        let swap = if input == PixelFormat::Bgra8 { 2 } else { 0 };
        [pixel[swap], pixel[1], pixel[2 - swap]].map(i32::from)
    };
    if matches!(output, Bgra8 | CameraFormat::Rgb24) {
        for (index, pixel) in dst
            .chunks_exact_mut(if output == Bgra8 { 4 } else { 3 })
            .enumerate()
        {
            let [r, g, b] = rgb(index).map(byte);
            if output == Bgra8 {
                pixel.copy_from_slice(&[
                    b,
                    g,
                    r,
                    if source == Nv12 {
                        255
                    } else {
                        src[4 * index + 3]
                    },
                ]);
            } else {
                pixel.copy_from_slice(&[r, g, b]);
            }
        }
    } else if source == Nv12 {
        for (index, pixel) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let chroma = uv(index * 2);
            pixel.copy_from_slice(&[
                src[index * 2],
                src[chroma],
                src[index * 2 + 1],
                src[chroma + 1],
            ]);
        }
    } else {
        let rows = if output == Nv12 { 2 } else { 1 };
        for row in (0..count).step_by(stride * rows) {
            for index in (row..row + stride).step_by(2) {
                let a = yuv(rgb(index));
                let b = yuv(rgb(index + 1));
                if output == Yuy2 {
                    dst[2 * index..2 * index + 4].copy_from_slice(&[
                        a[0],
                        a[1].midpoint(b[1]),
                        b[0],
                        a[2].midpoint(b[2]),
                    ]);
                } else {
                    let c = yuv(rgb(index + stride));
                    let d = yuv(rgb(index + stride + 1));
                    dst[index..index + 2].copy_from_slice(&[a[0], b[0]]);
                    dst[index + stride..index + stride + 2].copy_from_slice(&[c[0], d[0]]);
                    for k in 1..=2 {
                        dst[uv(index) + k - 1] = a[k].midpoint(b[k]).midpoint(c[k].midpoint(d[k]));
                    }
                }
            }
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed_chroma_and_luma_rows() {
        let input = [16, 40, 128, 235, 80, 200];
        let mut out = Vec::new();
        convert(
            &input,
            2,
            2,
            PixelFormat::Nv12,
            CameraFormat::Yuy2,
            &mut out,
        )
        .unwrap();
        assert_eq!(out, [16, 80, 40, 200, 128, 80, 235, 200]);
        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        convert(
            &rgba,
            2,
            2,
            PixelFormat::Rgba8,
            CameraFormat::Nv12,
            &mut out,
        )
        .unwrap();
        assert_eq!(&out[..4], &[63, 172, 32, 235]);
        assert!(out[4..].iter().all(|&v| v.abs_diff(128) <= 1));
        assert!(
            convert(
                &input,
                1,
                2,
                PixelFormat::Nv12,
                CameraFormat::Yuy2,
                &mut out
            )
            .is_err()
        );
    }

    #[test]
    fn red_planes_and_reuse() {
        let mut out = Vec::with_capacity(16);
        let ptr = out.as_ptr();
        for (fmt, src) in [
            (PixelFormat::Rgba8, [255, 0, 0, 255].repeat(4)),
            (PixelFormat::Bgra8, [0, 0, 255, 255].repeat(4)),
            (PixelFormat::Nv12, vec![63, 63, 63, 63, 102, 240]),
        ] {
            for (to, expected) in [
                (CameraFormat::Bgra8, [0, 0, 255, 255].repeat(4)),
                (CameraFormat::Rgb24, [255, 0, 0].repeat(4)),
                (CameraFormat::Nv12, vec![63, 63, 63, 63, 102, 240]),
                (CameraFormat::Yuy2, [63, 102, 63, 240].repeat(2)),
            ] {
                convert(&src, 2, 2, fmt, to, &mut out).unwrap();
                assert_eq!(ptr, out.as_ptr());
                assert_eq!(expected.len(), out.len());
                assert!(
                    expected
                        .iter()
                        .zip(&out)
                        .all(|(a, b)| u8::abs_diff(*a, *b) <= 1)
                );
            }
        }
    }
}
