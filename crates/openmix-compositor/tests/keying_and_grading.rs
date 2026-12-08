#![allow(clippy::many_single_char_names)] // RGB, YUV and coordinate equations.
#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

mod common;

use openmix_compositor::CompositorContext;
use openmix_core::{ChromaKeyConfig, ColorCorrectionConfig, InputSourceConfig, LumaKeyConfig};
use std::sync::Arc;

use common::{color, config, encode, engine, near, pixel, render};

#[test]
fn chroma_spill_and_luma_masks_follow_scalar_curves() {
    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let id = color(&mut studio, 1, [0, 177, 64, 255]);
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(id);
    Arc::make_mut(&mut snapshot.inputs[0]).chroma_key = ChromaKeyConfig {
        enabled: true,
        similarity: 0.0,
        smoothness: 0.35,
        spill_suppression: 1.0,
        ..Default::default()
    };
    let mut ctx = CompositorContext::new_headless(config()).unwrap();
    for (tick, rgba) in [
        (1, [0, 177, 64, 255]),
        (2, [20, 150, 70, 255]),
        (3, [60, 120, 80, 255]),
        (4, [0, 0, 255, 255]),
    ] {
        Arc::make_mut(&mut snapshot.inputs[0]).source = InputSourceConfig::Color { rgba };
        let [r, g, b, _] = rgba.map(|c| f64::from(c) / 255.0);
        let (y, uv) = yuv([r, g, b]);
        let (_, axis) = yuv([0.0, 177.0 / 255.0, 64.0 / 255.0]);
        let axis_len = axis[0].hypot(axis[1]);
        let distance = (uv[0] - axis[0]).hypot(uv[1] - axis[1]);
        let w = (distance / 0.35).clamp(0.0, 1.0);
        let alpha = w * w * (3.0 - 2.0 * w);
        let amount = ((axis[0] * uv[0] + axis[1] * uv[1]) / axis_len).max(0.0) * (1.0 - alpha);
        let rgb = rebuild(
            y,
            [
                uv[0] - amount * axis[0] / axis_len,
                uv[1] - amount * axis[1] / axis_len,
            ],
        );
        let [r, g, b] = rgb.map(|c| encode(decode(c.clamp(0.0, 1.0)) * alpha));
        near(
            pixel(&render(&mut ctx, tick, &snapshot), 64, 32, 32),
            [r, g, b, 255],
            2,
        );
    }
    let input = Arc::make_mut(&mut snapshot.inputs[0]);
    input.chroma_key.enabled = false;
    input.luma_key = LumaKeyConfig {
        enabled: true,
        threshold_min: 0.1,
        threshold_max: 0.5,
        smoothness: 0.2,
        invert: false,
    };
    for (n, code) in [26_u8, 100, 153, 230].into_iter().enumerate() {
        let v = f64::from(code) / 255.0;
        let t = ((v - 0.5).max(0.1 - v) / 0.2).clamp(0.0, 1.0);
        let mask = t * t * (3.0 - 2.0 * t);
        for invert in [false, true] {
            let input = Arc::make_mut(&mut snapshot.inputs[0]);
            input.source = InputSourceConfig::Color {
                rgba: [code, code, code, 255],
            };
            input.luma_key.invert = invert;
            let expected = encode(decode(v) * if invert { 1.0 - mask } else { mask });
            let frame = render(&mut ctx, 5 + n as u64 * 2 + u64::from(invert), &snapshot);
            near(
                pixel(&frame, 64, 32, 32),
                [expected, expected, expected, 255],
                2,
            );
        }
    }
}

#[test]
fn grade_matches_independent_lift_gamma_gain_and_chroma_rotation() {
    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let id = color(&mut studio, 1, [64, 114, 190, 255]);
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(id);
    let neutral = ColorCorrectionConfig {
        enabled: true,
        ..Default::default()
    };
    let mut ctx = CompositorContext::new_headless(config()).unwrap();
    assert_eq!(
        pixel(&render(&mut ctx, 1, &snapshot), 64, 32, 32),
        [64, 114, 190, 255]
    );
    for (index, grade) in [
        neutral,
        ColorCorrectionConfig {
            lift: [0.1, -0.06, 0.09],
            gamma: [2.0, 0.8, 1.1],
            gain: [1.7, 1.1, 0.85],
            brightness: 0.04,
            contrast: 0.8,
            saturation: 0.0,
            ..neutral
        },
        ColorCorrectionConfig {
            hue_deg: -90.0,
            ..neutral
        },
        ColorCorrectionConfig {
            hue_deg: 90.0,
            ..neutral
        },
        ColorCorrectionConfig {
            hue_deg: -180.0,
            ..neutral
        },
        ColorCorrectionConfig {
            hue_deg: 180.0,
            ..neutral
        },
        ColorCorrectionConfig {
            gain: [0.0, 4.0, 4.0],
            lift: [-1.0, 1.0, 1.0],
            brightness: 1.0,
            contrast: 4.0,
            gamma: [0.1, 4.0, 4.0],
            saturation: 4.0,
            ..neutral
        },
    ]
    .into_iter()
    .enumerate()
    {
        Arc::make_mut(&mut snapshot.inputs[0]).color_correction = grade;
        let rgb = std::array::from_fn(|i| {
            let v = f64::from([64, 114, 190][i]) / 255.0;
            let v = ((v + f64::from(grade.lift[i])) * f64::from(grade.gain[i]))
                .clamp(0.0, 1.0)
                .powf(1.0 / f64::from(grade.gamma[i]));
            (v - 0.5) * f64::from(grade.contrast) + 0.5 + f64::from(grade.brightness)
        });
        let (y, [cb, cr]) = yuv(rgb);
        let (sin, cos) = f64::from(grade.hue_deg).to_radians().sin_cos();
        let sat = f64::from(grade.saturation);
        let [r, g, b] = rebuild(
            y,
            [sat * (cb * cos - cr * sin), sat * (cb * sin + cr * cos)],
        )
        .map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
        let out = render(&mut ctx, index as u64 + 2, &snapshot);
        near(pixel(&out, 64, 32, 32), [r, g, b, 255], 1);
    }
}

fn yuv([r, g, b]: [f64; 3]) -> (f64, [f64; 2]) {
    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    (luma, [(b - luma) / 1.8552, (r - luma) / 1.5748])
}

fn rebuild(y: f64, [cb, cr]: [f64; 2]) -> [f64; 3] {
    let r = y + 1.5748 * cr;
    let b = y + 1.8552 * cb;
    [r, (y - 0.2126 * r - 0.0722 * b) / 0.7152, b]
}

fn decode(srgb: f64) -> f64 {
    if srgb <= 0.04045 {
        srgb / 12.92
    } else {
        ((srgb + 0.055) / 1.055).powf(2.4)
    }
}
