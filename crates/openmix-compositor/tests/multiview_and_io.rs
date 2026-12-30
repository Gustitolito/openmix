#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

mod common;

use std::sync::Arc;

use openmix_compositor::multiview::{CellRect, MAX_CELLS};
use openmix_compositor::{
    CompositorContext, CompositorError, MultiviewConfig, MultiviewLayout, ReadbackFormat,
    SurfaceTarget, UiTextureShare, deadline_ns,
};
use openmix_core::{AudioMeterFrame, MixId, OutputRoutingSource, OverlayState, StereoMeterReading};

use common::{color, config, engine, near, pixel, render};

#[test]
fn fullscreen_input_resolves_directly_into_stable_full_canvas_surfaces() {
    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let red = color(&mut studio, 1, [255, 0, 0, 255]);
    let blue = color(&mut studio, 2, [0, 0, 255, 255]);
    let mut snapshot = studio.snapshot();
    let mut ctx = CompositorContext::new_headless(openmix_compositor::CompositorConfig {
        width: 640,
        height: 360,
        ..config()
    })
    .unwrap();
    let surface = |ctx: &CompositorContext, index| {
        ctx.surface_handles()
            .iter()
            .find(|handle| handle.target == SurfaceTarget::Fullscreen(index))
            .cloned()
    };
    let first = SurfaceTarget::Fullscreen(1);
    let second = SurfaceTarget::Fullscreen(2);
    snapshot.outputs.fullscreen.source_1 = OutputRoutingSource::Input(red);
    snapshot.outputs.fullscreen.source_2 = OutputRoutingSource::Input(blue);
    render(&mut ctx, 1, &snapshot);
    assert!(surface(&ctx, 1).is_none() && surface(&ctx, 2).is_none());

    snapshot.outputs.fullscreen.active = true;
    snapshot.outputs.fullscreen.output_2_active = true;
    render(&mut ctx, 2, &snapshot);
    let initial = surface(&ctx, 1).unwrap();
    for (index, target, color) in [(1, first, [255, 0, 0, 255]), (2, second, [0, 0, 255, 255])] {
        let handle = surface(&ctx, index).unwrap();
        assert_eq!((handle.width, handle.height), (640, 360));
        let image = ctx.read_surface_blocking(target).unwrap();
        assert_eq!(image.len(), 640 * 360 * 4);
        near(pixel(&image, 640, 320, 180), color, 1);
    }

    snapshot.outputs.fullscreen.source_1 = OutputRoutingSource::Input(blue);
    snapshot.outputs.fullscreen.output_2_active = false;
    render(&mut ctx, 3, &snapshot);
    assert!(Arc::ptr_eq(&initial.view, &surface(&ctx, 1).unwrap().view));
    let image = ctx.read_surface_blocking(first).unwrap();
    near(pixel(&image, 640, 320, 180), [0, 0, 255, 255], 1);
    assert!(surface(&ctx, 2).is_none() && ctx.read_surface_blocking(second).is_none());

    snapshot.outputs.fullscreen.source_1 = OutputRoutingSource::Program;
    render(&mut ctx, 4, &snapshot);
    assert!(surface(&ctx, 1).is_none() && ctx.read_surface_blocking(first).is_none());

    snapshot.outputs.fullscreen.source_1 = OutputRoutingSource::Input(red);
    render(&mut ctx, 5, &snapshot);
    assert!(surface(&ctx, 1).unwrap().generation > initial.generation);
}

#[test]
fn stable_ui_surfaces_and_pinned_ring_leases_survive_rotation() {
    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let id = color(&mut studio, 1, [12, 34, 56, 255]);
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(id);
    let mut ctx = CompositorContext::new_headless(config()).unwrap();
    let handle = |ctx: &CompositorContext, target| {
        ctx.surface_handles()
            .iter()
            .find(|v| v.target == target)
            .unwrap()
            .clone()
    };
    let program = SurfaceTarget::Program(MixId::Main);
    let original = handle(&ctx, program);
    let mut leases = Vec::new();
    for tick in 1..=3 {
        render(&mut ctx, tick, &snapshot);
        leases.push(ctx.outputs().unwrap());
        let current = handle(&ctx, program);
        assert_eq!(current.generation, original.generation);
        assert!(Arc::ptr_eq(&current.view, &original.view));
    }
    assert_eq!(leases[2].tick_id, 3);
    let blocked = ctx
        .render_tick(4, &snapshot, &AudioMeterFrame::default())
        .unwrap();
    assert!(blocked.dropped_output_ring_full >= 3);
    assert!(Arc::ptr_eq(
        &ctx.outputs().unwrap().program_view.view,
        &leases[2].program_view.view
    ));
    leases.remove(0);
    render(&mut ctx, 5, &snapshot);
    assert_eq!(ctx.outputs().unwrap().tick_id, 5);
    let thumb = handle(&ctx, SurfaceTarget::InputThumbnail(id));
    ctx.resize(65, 67).unwrap();
    let resized = handle(&ctx, program);
    assert_eq!((resized.width, resized.height), (65, 67));
    assert!(resized.generation > original.generation);
    assert!(!Arc::ptr_eq(&resized.view, &original.view));
    assert!(handle(&ctx, thumb.target).generation > thumb.generation);
    render(&mut ctx, 6, &snapshot);
    assert_eq!(ctx.outputs().unwrap().program_view.width, 65);
}

#[test]
fn async_readback_preserves_order_and_is_bounded_by_consumer_leases() {
    let _gpu = common::gpu_lock();
    for format in [ReadbackFormat::Rgba8, ReadbackFormat::Nv12] {
        let mut studio = engine();
        let id = color(&mut studio, 1, [255, 0, 0, 255]);
        let mut snapshot = studio.snapshot();
        snapshot.mixes[0].program = Some(id);
        let mut ctx = CompositorContext::new_headless(openmix_compositor::CompositorConfig {
            width: 66,
            height: 64,
            readback_format: Some(format),
            ..config()
        })
        .unwrap();
        for tick in 1..=4 {
            assert!(
                ctx.render_tick(tick, &snapshot, &openmix_core::AudioMeterFrame::default())
                    .unwrap()
                    .readback_scheduled
            );
            ctx.wait_idle();
        }
        let dropped = ctx
            .render_tick(5, &snapshot, &openmix_core::AudioMeterFrame::default())
            .unwrap();
        assert_eq!(dropped.dropped_readback_ring_full, 1);
        assert!(dropped.submitted);
        let mut held = Vec::new();
        for tick in 1..=4 {
            let frame = ctx.try_pop_readback().unwrap();
            assert_eq!(frame.tick_id, tick);
            assert_eq!(frame.pts_ns, deadline_ns(tick, ctx.config().frame_rate));
            assert_eq!(frame.format, format);
            let pixels = 66 * 64;
            match format {
                ReadbackFormat::Rgba8 => {
                    assert_eq!(frame.data.len(), pixels * 4);
                    assert!(
                        frame
                            .data
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .all(|p| *p == [255, 0, 0, 255])
                    );
                }
                ReadbackFormat::Nv12 => {
                    assert_eq!(frame.data.len(), pixels * 3 / 2);
                    let luma = (16.0_f64 + 219.0 * 0.2126).round() as u8;
                    let cb = (128.0_f64 - 224.0 * 0.2126 / (2.0 * (1.0 - 0.0722))).round() as u8;
                    assert!(frame.data[..pixels].iter().all(|v| v.abs_diff(luma) <= 1));
                    assert!(
                        frame.data[pixels..]
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .all(|&[u, v]| u.abs_diff(cb) <= 1 && v.abs_diff(240) <= 1)
                    );
                    assert!(matches!(
                        ctx.resize(65, 64),
                        Err(CompositorError::OddNv12Resolution { .. })
                    ));
                }
            }
            held.push(frame);
        }
        assert!(ctx.try_pop_readback().is_none());
        assert_eq!(
            ctx.render_tick(6, &snapshot, &openmix_core::AudioMeterFrame::default())
                .unwrap()
                .dropped_readback_ring_full,
            1
        );
        held.remove(0);
        // Isolate the CPU lease assertion from backpressure in the GPU output ring.
        ctx.wait_idle();
        assert!(
            ctx.render_tick(7, &snapshot, &openmix_core::AudioMeterFrame::default())
                .unwrap()
                .readback_scheduled
        );
        ctx.wait_idle();
        assert_eq!(ctx.try_pop_readback().unwrap().tick_id, 7);
        assert_eq!(ctx.take_gpu_errors(), Vec::<String>::new());
    }
}

#[test]
fn hud_renders_all_layouts_on_even_and_odd_rasters() {
    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let program = color(&mut studio, 1, [4, 8, 16, 255]);
    let preview = color(&mut studio, 2, [24, 32, 48, 255]);
    let badge = color(&mut studio, 3, [0, 0, 0, 0]);
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(program);
    snapshot.mixes[0].preview = Some(preview);
    for overlay in &mut snapshot.overlays {
        overlay.state = OverlayState::OnAir;
        overlay.input = Some(badge);
    }
    Arc::make_mut(&mut snapshot.inputs[0]).playback.duration_ms = 60_000;
    let reading = StereoMeterReading {
        rms_left: 0.1,
        rms_right: 0.631,
        peak_left: 0.126,
        peak_right: 0.79,
        clip: false,
        ..Default::default()
    };
    let mut meters = AudioMeterFrame::default();
    meters.buses[0] = reading;
    meters.inputs.insert(program, reading);
    let mut ctx = CompositorContext::new_headless(openmix_compositor::CompositorConfig {
        width: 641,
        height: 361,
        enable_aux_mixes: [false; 3],
        ..config()
    })
    .unwrap();
    let mut tick = 0;
    for (width, height) in [(641_u32, 361_u32), (1920, 1080)] {
        ctx.resize(width, height).unwrap();
        for layout in MultiviewLayout::ALL {
            ctx.set_multiview_config(MultiviewConfig {
                layout,
                ..Default::default()
            });
            tick += 1;
            ctx.render_tick(tick, &snapshot, &meters).unwrap();
            let wall = ctx.read_surface_blocking(SurfaceTarget::Multiview).unwrap();
            assert_hud(layout, width, height, &wall);
            let clean = ctx
                .read_surface_blocking(SurfaceTarget::Program(MixId::Main))
                .unwrap();
            assert!(
                clean
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| *p == [4, 8, 16, 255])
            );
            assert!(ctx.plan().stats().hud_instances > 0);
            assert_eq!(ctx.take_gpu_errors(), Vec::<String>::new());
        }
    }
}

fn assert_hud(layout: MultiviewLayout, width: u32, height: u32, wall: &[u8]) {
    let mut cells = [CellRect::default(); MAX_CELLS];
    let count = layout.cells(width, height, &mut cells);
    let area: u32 = cells[..count].iter().map(|c| c.width() * c.height()).sum();
    assert_eq!(area, width * height);
    let program_cell =
        usize::from(layout.has_monitor_row() && layout != MultiviewLayout::ProgramOnly);
    let r = cells[program_cell];
    near(
        pixel(wall, width as usize, r.x0 as usize + 10, 0),
        [229, 57, 53, 255],
        1,
    );
    if count > 1 {
        let r = cells[1 - program_cell];
        near(
            pixel(wall, width as usize, r.x0 as usize + 10, 0),
            [46, 125, 50, 255],
            1,
        );
    }
    let contains = |color: [u8; 4]| {
        wall.as_chunks::<4>()
            .0
            .iter()
            .any(|sample| sample.iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 1))
    };
    for color in [
        [241, 243, 245, 255],
        [67, 160, 71, 255],
        [253, 216, 53, 255],
    ] {
        assert!(
            contains(color),
            "{layout:?} at {width}x{height}: missing {color:?}"
        );
    }
    if layout != MultiviewLayout::ProgramOnly && layout != MultiviewLayout::PreviewProgramSplit {
        for color in [
            [251, 140, 0, 255],
            [30, 136, 229, 255],
            [0, 172, 193, 255],
            [142, 36, 170, 255],
            [168, 198, 66, 255],
            [228, 118, 166, 255],
            [218, 185, 79, 255],
            [123, 147, 232, 255],
        ] {
            assert!(
                contains(color),
                "{layout:?} at {width}x{height}: missing badge {color:?}"
            );
        }
    }
    if layout.has_monitor_row() {
        let cell = cells[program_cell];
        let x = u32::midpoint(cell.x0, cell.x1) as usize;
        let y = u32::midpoint(cell.y0, cell.y1) as usize;
        let landmark = pixel(wall, width as usize, x, y);
        assert!(
            landmark[0] > 170 && landmark[1] > 170 && landmark[2] > 170,
            "{layout:?} at {width}x{height}: missing center safe guide, {landmark:?}"
        );
    }
}
