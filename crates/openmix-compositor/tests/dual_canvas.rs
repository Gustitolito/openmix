mod common;

use openmix_compositor::{
    AlphaMode, ChromaSiting, ColorMatrix, ColorRange, CompositorConfig, CompositorContext,
    CompositorFrameView, CompositorPixelFormat, SurfaceTarget, VideoPlaneRef,
};
use openmix_core::{AudioMeterFrame, VerticalFraming, VerticalSafeAreaPreset};

#[test]
fn one_native_upload_drives_two_clean_hd_canvases() {
    let _lock = common::gpu_lock();
    let mut studio = common::engine();
    let id = common::media(&mut studio, 1);
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(id);
    let vertical = &mut snapshot.outputs.dual_canvas;
    vertical.enabled = true;
    vertical.safe_area = VerticalSafeAreaPreset::Broadcast9x16;
    vertical
        .input_framings
        .insert(id.to_string(), VerticalFraming::default());
    let mut ctx = CompositorContext::new_headless(CompositorConfig {
        readback_format: Some(openmix_compositor::ReadbackFormat::Nv12),
        external_route: openmix_core::OutputRoutingSource::VerticalProgram,
        enable_aux_mixes: [false; 3],
        max_inputs_capacity: 2,
        ..CompositorConfig::default()
    })
    .unwrap();
    eprintln!("Dual canvas adapter {:?}", ctx.adapter());
    // Only the center band is green. Cover on the portrait canvas fills the
    // entire frame with it, whereas the horizontal output retains red sides.
    let mut data = [255, 0, 0, 255].repeat(1920 * 1080);
    for row in data.as_chunks_mut::<{ 1920 * 4 }>().0 {
        for px in row[600 * 4..1320 * 4].as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[0, 255, 0, 255]);
        }
    }
    ctx.submit_input_frame(
        id,
        CompositorFrameView {
            width: 1920,
            height: 1080,
            pts_ns: 0,
            format: CompositorPixelFormat::Rgba8,
            matrix: ColorMatrix::SrgbIdentity,
            range: ColorRange::Full,
            alpha: AlphaMode::Opaque,
            siting: ChromaSiting::Centered,
            planes: &[VideoPlaneRef {
                data: &data,
                stride: 1920 * 4,
                offset: 0,
            }],
        },
    )
    .unwrap();
    let meters = AudioMeterFrame::default();
    let outcome = ctx.render_tick(1, &snapshot, &meters).unwrap();
    assert_eq!(outcome.uploaded_inputs, 1);
    let portrait = ctx
        .read_surface_blocking(SurfaceTarget::VerticalProgram)
        .unwrap();
    let wide = ctx
        .read_surface_blocking(SurfaceTarget::Program(openmix_core::MixId::Main))
        .unwrap();
    let copy = ctx.try_pop_readback().unwrap();
    assert_eq!((copy.width, copy.height), (1080, 1920));
    let views = ctx.outputs().unwrap();
    let v = views.vertical_program_view.unwrap();
    assert_eq!((v.width, v.height), (1080, 1920));
    assert_eq!(
        (views.program_view.width, views.program_view.height),
        (1920, 1080)
    );
    common::near(common::pixel(&wide, 1920, 100, 500), [255, 0, 0, 255], 1);
    common::near(common::pixel(&wide, 1920, 960, 500), [0, 255, 0, 255], 1);
    assert!(
        portrait
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p[0] < 2 && p[1] > 253 && p[2] < 2 && p[3] == 255)
    );
    snapshot.outputs.dual_canvas.enabled = false;
    assert_eq!(
        ctx.render_tick(2, &snapshot, &meters)
            .unwrap()
            .uploaded_inputs,
        0
    );
    assert!(
        ctx.read_surface_blocking(SurfaceTarget::VerticalProgram)
            .is_none()
    );
    let wide2 = ctx
        .read_surface_blocking(SurfaceTarget::Program(openmix_core::MixId::Main))
        .unwrap();
    assert_eq!(wide, wide2);
    assert_eq!(
        views.program_view.generation,
        ctx.outputs().unwrap().program_view.generation
    );
    assert_eq!(ctx.take_gpu_errors(), Vec::<String>::new());
}

#[test]
fn vertical_follows_transitions_ftb_and_only_selected_overlays() {
    use openmix_core::{MultiviewCellSource, OverlayState, TransitionKind};
    let _lock = common::gpu_lock();
    let mut studio = common::engine();
    let red = common::color(&mut studio, 1, [255, 0, 0, 255]);
    let blue = common::color(&mut studio, 2, [0, 0, 255, 255]);
    let mut s = studio.snapshot();
    s.outputs.dual_canvas.enabled = true;
    s.outputs.dual_canvas.width = 72;
    s.outputs.dual_canvas.height = 128;
    s.outputs
        .multiview
        .cell_overrides
        .insert("1".into(), MultiviewCellSource::VerticalProgram);
    s.outputs.dual_canvas.safe_area = VerticalSafeAreaPreset::Reels;
    let mut ctx = CompositorContext::new_headless(CompositorConfig {
        multiview: s.outputs.multiview.clone(),
        ..common::config()
    })
    .unwrap();
    let mut check = |tick, s: &openmix_core::StudioSnapshot, expected| {
        common::render(&mut ctx, tick, s);
        let pixels = ctx
            .read_surface_blocking(SurfaceTarget::VerticalProgram)
            .unwrap();
        common::near(common::pixel(&pixels, 72, 36, 64), expected, 2);
    };
    s.mixes[0].active_transition = Some(common::transition(TransitionKind::Fade, red, blue));
    check(1, &s, [188, 0, 188, 255]);
    s.mixes[0].fade_to_black.progress = 1.;
    check(2, &s, [0, 0, 0, 255]);
    s.outputs.dual_canvas.follow_main_program = false;
    s.outputs.dual_canvas.program_input = Some(red);
    s.overlays[7].input = Some(blue);
    s.overlays[7].state = OverlayState::OnAir;
    check(3, &s, [255, 0, 0, 255]);
    s.outputs.dual_canvas.overlay_mask = 128;
    check(4, &s, [0, 0, 255, 255]);
    s.outputs.dual_canvas.overlay_mask = 0;
    s.outputs.dual_canvas.program_input = None;
    check(5, &s, [0, 0, 0, 255]);
}

#[test]
fn portrait_tap_can_pipeline_four_consecutive_ticks_beside_program() {
    use openmix_compositor::OutputReadback;
    use openmix_core::OutputRoutingSource;
    let _lock = common::gpu_lock();
    let mut studio = common::engine();
    let red = common::color(&mut studio, 1, [255, 0, 0, 255]);
    let blue = common::color(&mut studio, 2, [0, 0, 255, 255]);
    let mut s = studio.snapshot();
    s.outputs.dual_canvas.enabled = true;
    s.outputs.dual_canvas.width = 90;
    s.outputs.dual_canvas.height = 160;
    let mut ctx = CompositorContext::new_headless(CompositorConfig {
        readback_format: Some(openmix_compositor::ReadbackFormat::Rgba8),
        ..common::config()
    })
    .unwrap();
    let mut tap = None;
    for tick in 1..=4 {
        s.mixes[0].program = Some(if tick % 2 == 0 { red } else { blue });
        common::render(&mut ctx, tick, &s);
        let view = ctx.outputs().unwrap().vertical_program_view.unwrap();
        let ring = tap.get_or_insert_with(|| {
            OutputReadback::new(
                ctx.device(),
                &view,
                ctx.config().frame_rate,
                OutputRoutingSource::VerticalProgram,
            )
        });
        ring.schedule(ctx.device(), ctx.queue(), &view, tick);
    }
    // Synchronize once for inspection after all four copies are queued.
    ctx.read_surface_blocking(SurfaceTarget::VerticalProgram)
        .unwrap();
    let mut tap = tap.unwrap();
    for tick in 1..=4 {
        let v = tap.try_pop().unwrap();
        let p = ctx.try_pop_readback().unwrap();
        assert_eq!((p.tick_id, v.tick_id), (tick, tick));
        assert_eq!((v.width, v.height), (90, 160));
        assert_eq!((p.width, p.height), (64, 64));
        assert_eq!(&v.data[..4], &p.data[..4]);
        assert_eq!(v.data[0], if tick % 2 == 0 { 255 } else { 0 });
    }
    assert!(tap.try_pop().is_none());
}
