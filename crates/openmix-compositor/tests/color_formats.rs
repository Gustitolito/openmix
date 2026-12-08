#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

mod common;

use openmix_compositor::{
    AlphaMode, ChromaSiting, ColorMatrix, ColorRange, CompositorContext, CompositorFrameView,
    CompositorPixelFormat as Format, VideoPlaneRef,
};
use openmix_core::AspectFitMode;

use common::{config, engine, media, near, pixel, render};

fn plane_sample(format: Format, plane: usize, [y, cb, cr]: [u8; 3]) -> Vec<u8> {
    match (format, plane) {
        (Format::Rgba8, _) => vec![42, 109, 224, 0],
        (Format::Bgra8, _) => vec![224, 109, 42, 0],
        (Format::Nv12 | Format::Yuv420p, 0) => vec![y],
        (Format::Nv12, _) => vec![cb, cr],
        (Format::Yuv420p, 1) => vec![cb],
        (Format::Yuv420p, _) => vec![cr],
        (Format::Uyvy, _) => vec![cb, y, cr, y],
        (Format::Yuy2, _) => vec![y, cb, y, cr],
        (Format::P010Le, 0) => vec![0x40, y],
        (Format::P010Le, _) => vec![0x80, cb, 0xc0, cr],
    }
}

fn expected([y, cb, cr]: [u8; 3], (kr, kb): (f64, f64), range: ColorRange) -> [u8; 4] {
    let (offset, y_scale, uv_scale) = if range == ColorRange::Limited {
        (16.0, 219.0, 224.0)
    } else {
        (0.0, 255.0, 255.0)
    };
    let y = (f64::from(y) - offset) / y_scale;
    let r = y + 2.0 * (1.0 - kr) * (f64::from(cr) - 128.0) / uv_scale;
    let b = y + 2.0 * (1.0 - kb) * (f64::from(cb) - 128.0) / uv_scale;
    let g = (y - r * kr - b * kb) / (1.0 - kr - kb);
    let [r, g, b] = [r, g, b].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
    [r, g, b, 255]
}

#[test]
fn uploads_all_formats_with_padded_odd_planes_and_all_yuv_matrices() {
    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let id = media(&mut studio, 1);
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(id);
    std::sync::Arc::make_mut(&mut snapshot.inputs[0]).fit_mode = AspectFitMode::Stretch;
    let mut ctx = CompositorContext::new_headless(config()).unwrap();
    let mut tick = 0;
    for (width, height, offset, padding) in [(128, 72, 0, 0), (65, 33, 11, 37)] {
        for format in [
            Format::Rgba8,
            Format::Bgra8,
            Format::Nv12,
            Format::Yuv420p,
            Format::Uyvy,
            Format::Yuy2,
            Format::P010Le,
        ] {
            for (matrix, coeffs) in [
                (ColorMatrix::Bt601, (0.299, 0.114)),
                (ColorMatrix::Bt709, (0.2126, 0.0722)),
                (ColorMatrix::Bt2020, (0.2627, 0.0593)),
            ] {
                for range in [ColorRange::Full, ColorRange::Limited] {
                    let codes = [117, 163, 179];
                    let data: Vec<_> = (0..format.plane_count())
                        .map(|index| {
                            let layout = format.plane_layout(index, width, height).unwrap();
                            let stride = layout.src_row_bytes + padding;
                            let mut bytes = vec![0xa5; offset + stride * layout.rows as usize];
                            let sample = plane_sample(format, index, codes);
                            for line in bytes[offset..].chunks_exact_mut(stride) {
                                for texel in
                                    line[..layout.src_row_bytes].chunks_exact_mut(sample.len())
                                {
                                    texel.copy_from_slice(&sample);
                                }
                            }
                            (bytes, stride)
                        })
                        .collect();
                    let planes: Vec<_> = data
                        .iter()
                        .map(|(data, stride)| VideoPlaneRef {
                            data,
                            stride: *stride,
                            offset,
                        })
                        .collect();
                    ctx.submit_input_frame(
                        id,
                        CompositorFrameView {
                            width,
                            height,
                            pts_ns: 0,
                            format,
                            matrix,
                            range,
                            alpha: AlphaMode::Opaque,
                            siting: ChromaSiting::Centered,
                            planes: &planes,
                        },
                    )
                    .unwrap();
                    tick += 1;
                    let output = render(&mut ctx, tick, &snapshot);
                    let rgb = if format.is_yuv() {
                        expected(codes, coeffs, range)
                    } else {
                        [42, 109, 224, 255]
                    };
                    for (x, y) in [(0, 0), (32, 32), (63, 63)] {
                        near(pixel(&output, 64, x, y), rgb, 1);
                    }
                }
            }
        }
    }
}

#[test]
fn chroma_siting_interpolates_the_odd_luma_column() {
    let _gpu = common::gpu_lock();
    let mut ctx = CompositorContext::new_headless(config()).unwrap();
    let mut studio = engine();
    let id = media(&mut studio, 1);
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(id);
    let coefficients = (0.2126, 0.0722);
    let luma = [128; 64 * 64];
    let chroma: Vec<u8> = (0..32 * 32)
        .flat_map(|i| [if i % 2 == 0 { 100 } else { 160 }, 128])
        .collect();
    let planes = [
        VideoPlaneRef {
            data: &luma,
            stride: 64,
            offset: 0,
        },
        VideoPlaneRef {
            data: &chroma,
            stride: 64,
            offset: 0,
        },
    ];
    for (tick, siting, cb) in [
        (1, ChromaSiting::CositedLeft, 130),
        (2, ChromaSiting::Centered, 115),
    ] {
        let frame = CompositorFrameView {
            width: 64,
            height: 64,
            pts_ns: 0,
            format: Format::Nv12,
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Full,
            alpha: AlphaMode::Opaque,
            siting,
            planes: &planes,
        };
        ctx.submit_input_frame(id, frame).unwrap();
        let output = render(&mut ctx, tick, &snapshot);
        near(
            pixel(&output, 64, 1, 32),
            expected([128, cb, 128], coefficients, ColorRange::Full),
            1,
        );
    }
}
