#![allow(clippy::many_single_char_names)] // RGB, YUV and coordinate equations.
mod common;

use std::sync::Arc;

use openmix_compositor::{
    AlphaMode, ChromaSiting, ColorMatrix, ColorRange, CompositorContext, CompositorFrameView,
    CompositorPixelFormat, VideoPlaneRef,
};
use openmix_core::{AspectFitMode, CropRect, Transform2D3D};

use common::{config, engine, media, pixel, render};

const PALETTE: [[u8; 4]; 4] = [
    [255, 0, 0, 255],
    [0, 255, 0, 255],
    [0, 0, 255, 255],
    [255; 4],
];
const BLACK: [u8; 4] = [0, 0, 0, 255];

#[test]
fn fit_crop_and_perspective_landmarks_match_cpu_projection() {
    let mut ctx = CompositorContext::new_headless(config()).unwrap();
    let mut studio = engine();
    let id = media(&mut studio, 1);
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(id);
    let pattern: Vec<u8> = (0..16)
        .flat_map(|y| {
            (0..32).flat_map(move |x| PALETTE[usize::from(y >= 8) * 2 + usize::from(x >= 16)])
        })
        .collect();
    let planes = [VideoPlaneRef {
        data: &pattern,
        stride: 32 * 4,
        offset: 0,
    }];
    ctx.submit_input_frame(
        id,
        CompositorFrameView {
            width: 32,
            height: 16,
            pts_ns: 0,
            format: CompositorPixelFormat::Rgba8,
            matrix: ColorMatrix::SrgbIdentity,
            range: ColorRange::Full,
            alpha: AlphaMode::Opaque,
            siting: ChromaSiting::Centered,
            planes: &planes,
        },
    )
    .unwrap();
    for (index, (fit, extents)) in [
        (AspectFitMode::Letterbox, [64, 32]),
        (AspectFitMode::Cover, [128, 64]),
        (AspectFitMode::Stretch, [64, 64]),
        (AspectFitMode::PixelExact, [32, 16]),
    ]
    .into_iter()
    .enumerate()
    {
        Arc::make_mut(&mut snapshot.inputs[0]).fit_mode = fit;
        let frame = render(&mut ctx, index as u64 + 1, &snapshot);
        for (i, rgb) in PALETTE.into_iter().enumerate() {
            let x = (32 - extents[0] / 8) + (i % 2) * (extents[0] / 4);
            let y = (32 - extents[1] / 8) + (i / 2) * (extents[1] / 4);
            assert_eq!(pixel(&frame, 64, x, y), rgb, "{fit:?} at {x},{y}");
        }
        assert_eq!(
            pixel(&frame, 64, 4, 4),
            if extents[1] < 64 { BLACK } else { PALETTE[0] }
        );
    }
    let input = Arc::make_mut(&mut snapshot.inputs[0]);
    input.fit_mode = AspectFitMode::Stretch;
    input.crop = CropRect {
        left: 0.25,
        ..Default::default()
    };
    let frame = render(&mut ctx, 5, &snapshot);
    assert_eq!(pixel(&frame, 64, 15, 20), BLACK);
    assert_eq!(pixel(&frame, 64, 16, 20), PALETTE[0]);

    let input = Arc::make_mut(&mut snapshot.inputs[0]);
    input.crop = CropRect::default();
    input.transform = Transform2D3D {
        pan_x: 0.15,
        pan_y: -0.12,
        zoom_x: 0.8,
        zoom_y: 0.68,
        rotation_x_deg: 20.0,
        rotation_y_deg: -25.0,
        rotation_z_deg: 30.0,
    };
    let frame = render(&mut ctx, 6, &snapshot);
    for (i, uv) in [[0.25, 0.25], [0.75, 0.25], [0.25, 0.75], [0.75, 0.75]]
        .into_iter()
        .enumerate()
    {
        let [x, y] = projected(uv);
        assert_eq!(
            pixel(&frame, 64, x, y),
            PALETTE[i],
            "landmark {i} at {x},{y}"
        );
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn projected([u, v]: [f64; 2]) -> [usize; 2] {
    let [a, b, c] = [20.0_f64, -25.0, 30.0].map(f64::to_radians);
    let x = (2.0 * u - 1.0) * 0.8;
    let y = (1.0 - 2.0 * v) * 0.68;
    let (y, z) = (y * a.cos(), y * a.sin());
    let (x, z) = (x * b.cos() + z * b.sin(), -x * b.sin() + z * b.cos());
    let (x, y) = (
        x * c.cos() - y * c.sin() + 0.15,
        x * c.sin() + y * c.cos() + 0.12,
    );
    let focal_distance = (std::f64::consts::PI / 8.0).tan().recip();
    let scale = focal_distance / (focal_distance - z);
    [
        (32.0 * (1.0 + x * scale)).floor() as usize,
        (32.0 * (1.0 - y * scale)).floor() as usize,
    ]
}
