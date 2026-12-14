mod common;

use openmix_compositor::{
    AlphaMode, ChromaSiting, ColorMatrix, ColorRange, CompositorContext, CompositorError,
    CompositorFrameView, CompositorPixelFormat, SurfaceTarget, VideoPlaneRef,
};
use openmix_core::{AspectFitMode, LayerConfig, MixId, SourceHealth};
use std::sync::Arc;

use common::{color, config, encode, engine, media, near, pixel, render};

fn frame<'a>(
    planes: &'a [VideoPlaneRef<'a>],
    alpha: AlphaMode,
    pts_ns: u64,
) -> CompositorFrameView<'a> {
    CompositorFrameView {
        width: 1,
        height: 1,
        pts_ns,
        format: CompositorPixelFormat::Rgba8,
        matrix: ColorMatrix::SrgbIdentity,
        range: ColorRange::Full,
        alpha,
        siting: ChromaSiting::Centered,
        planes,
    }
}

#[test]
fn title_surface_shares_the_native_rgba_upload_and_tracks_resizes() {
    use openmix_compositor::UiTextureShare;
    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let id = common::add(
        &mut studio,
        1,
        openmix_core::InputSourceConfig::Title {
            template_path: "builtin://scoreboard".into(),
        },
    );
    let snapshot = studio.snapshot();
    let mut ctx = CompositorContext::new_headless(config()).unwrap();
    let target = SurfaceTarget::Input(id);
    render(&mut ctx, 1, &snapshot);
    assert!(ctx.read_surface_blocking(target).is_none());
    let mut generations = Vec::new();
    for (tick, width) in [(2, 1), (3, 1), (4, 2)] {
        let rgba = [42, 7, 8, 128].repeat(width);
        let planes = [VideoPlaneRef {
            data: &rgba,
            offset: 0,
            stride: rgba.len(),
        }];
        let mut input = frame(&planes, AlphaMode::Premultiplied, tick);
        input.width = u32::try_from(width).unwrap();
        ctx.submit_input_frame(id, input).unwrap();
        render(&mut ctx, tick, &snapshot);
        let handles = ctx.surface_handles();
        let surface = handles.iter().find(|s| s.target == target).unwrap();
        generations.push(surface.generation);
        assert_eq!(ctx.read_surface_blocking(target).unwrap(), rgba);
    }
    assert_eq!(generations[0], generations[1]);
    assert_ne!(generations[1], generations[2]);
    ctx.remove_input(id);
    assert!(!ctx.surface_handles().iter().any(|s| s.target == target));
}

#[test]
fn replay_surface_publishes_the_native_rgba_frame_alongside_the_thumbnail() {
    use openmix_compositor::UiTextureShare;

    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let replay = common::add(
        &mut studio,
        1,
        openmix_core::InputSourceConfig::Replay(openmix_core::ReplayInputConfig::default()),
    );
    let snapshot = studio.snapshot();
    let mut ctx = CompositorContext::new_headless(config()).unwrap();
    let target = SurfaceTarget::Input(replay);
    render(&mut ctx, 1, &snapshot);
    assert!(
        !ctx.surface_handles()
            .iter()
            .any(|surface| surface.target == target)
    );

    let rgba = [72, 129, 230, 255].repeat(128 * 72);
    let planes = [VideoPlaneRef {
        data: &rgba,
        offset: 0,
        stride: 128 * 4,
    }];
    let mut input = frame(&planes, AlphaMode::Opaque, 2);
    (input.width, input.height) = (128, 72);
    ctx.submit_input_frame(replay, input).unwrap();
    render(&mut ctx, 2, &snapshot);

    let handles = ctx.surface_handles();
    let full = handles
        .iter()
        .find(|surface| surface.target == target)
        .unwrap();
    let thumb = handles
        .iter()
        .find(|surface| surface.target == SurfaceTarget::InputThumbnail(replay))
        .unwrap();
    assert_eq!((full.width, full.height), (128, 72));
    assert_eq!((thumb.width, thumb.height), (64, 64));
    assert_eq!(ctx.read_surface_blocking(target).unwrap(), rgba);
}

#[test]
fn source_over_blends_straight_and_premultiplied_in_linear_light() {
    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let bg = color(&mut studio, 1, [0, 0, 255, 255]);
    let fg = media(&mut studio, 2);
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(bg);
    Arc::make_mut(&mut snapshot.inputs[0]).layers.slots[0] = Some(LayerConfig::new(fg));
    let mut ctx = CompositorContext::new_headless(config()).unwrap();
    for (tick, rgba, alpha, expected) in [
        (
            1,
            [255, 0, 0, 128],
            AlphaMode::Straight,
            [encode(128.0 / 255.0), 0, encode(127.0 / 255.0), 255],
        ),
        (
            2,
            [128, 0, 0, 128],
            AlphaMode::Premultiplied,
            [encode(128.0 / 255.0), 0, encode(127.0 / 255.0), 255],
        ),
        (3, [255, 0, 0, 0], AlphaMode::Straight, [0, 0, 255, 255]),
        (4, [255, 0, 0, 0], AlphaMode::Opaque, [255, 0, 0, 255]),
    ] {
        let planes = [VideoPlaneRef {
            data: &rgba,
            offset: 0,
            stride: 4,
        }];
        ctx.submit_input_frame(fg, frame(&planes, alpha, 0))
            .unwrap();
        let output = render(&mut ctx, tick, &snapshot);
        near(pixel(&output, 64, 32, 32), expected, 2);
    }
    let fringe = [255, 0, 0, 0, 255, 255, 255, 255];
    let planes = [VideoPlaneRef {
        data: &fringe,
        offset: 0,
        stride: 8,
    }];
    let mut input = frame(&planes, AlphaMode::Straight, 0);
    input.width = 2;
    Arc::make_mut(&mut snapshot.inputs[1]).fit_mode = AspectFitMode::Stretch;
    ctx.submit_input_frame(fg, input).unwrap();
    let output = render(&mut ctx, 5, &snapshot);
    let [r, g, b, _] = pixel(&output, 64, 31, 32);
    assert_eq!(r, g);
    assert_eq!(b, 255);
    let preview = ctx
        .read_surface_blocking(SurfaceTarget::Preview(MixId::Main))
        .unwrap();
    assert_eq!(pixel(&preview, 64, 32, 32), [0, 0, 0, 255]);
}

#[test]
fn invalid_uploads_and_disconnect_preserve_last_frame_until_reuse() {
    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let id = media(&mut studio, 1);
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(id);
    let mut ctx = CompositorContext::new_headless(openmix_compositor::CompositorConfig {
        max_inputs_capacity: 1,
        ..config()
    })
    .unwrap();
    assert_eq!(
        pixel(&render(&mut ctx, 1, &snapshot), 64, 20, 20),
        [0, 0, 0, 255]
    );
    let red = [255, 0, 0, 255];
    let green = [0, 255, 0, 255];
    let past = [VideoPlaneRef {
        data: &red,
        offset: 0,
        stride: 4,
    }];
    let future = [VideoPlaneRef {
        data: &green,
        offset: 0,
        stride: 4,
    }];
    ctx.submit_input_frame(id, frame(&future, AlphaMode::Opaque, 60_000_000))
        .unwrap();
    ctx.submit_input_frame(id, frame(&past, AlphaMode::Opaque, 0))
        .unwrap();
    assert_eq!(pixel(&render(&mut ctx, 2, &snapshot), 64, 20, 20), red);
    let truncated = [VideoPlaneRef {
        data: &red[..2],
        offset: 0,
        stride: 4,
    }];
    assert!(matches!(
        ctx.submit_input_frame(id, frame(&truncated, AlphaMode::Opaque, 10)),
        Err(CompositorError::InvalidFrameLayout { .. })
    ));
    Arc::make_mut(&mut snapshot.inputs[0]).health = SourceHealth::Disconnected;
    assert_eq!(pixel(&render(&mut ctx, 3, &snapshot), 64, 20, 20), red);
    assert_eq!(pixel(&render(&mut ctx, 4, &snapshot), 64, 20, 20), green);
    assert!(
        !ctx.render_tick(4, &snapshot, &openmix_core::AudioMeterFrame::default())
            .unwrap()
            .submitted
    );
    ctx.submit_input_frame(id, frame(&past, AlphaMode::Opaque, 20_000_000))
        .unwrap();
    assert_eq!(pixel(&render(&mut ctx, 5, &snapshot), 64, 20, 20), green);
    let mut next = engine();
    let new_id = media(&mut next, 2);
    let mut next = next.snapshot();
    next.mixes[0].program = Some(new_id);
    ctx.remove_input(id);
    assert_eq!(
        pixel(&render(&mut ctx, 6, &next), 64, 20, 20),
        [0, 0, 0, 255]
    );
}

#[test]
fn input_pool_grows_without_changing_existing_monitor_handles() {
    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let first = color(&mut studio, 1, [200, 0, 0, 255]);
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(first);
    let mut ctx = CompositorContext::new_headless(openmix_compositor::CompositorConfig {
        max_inputs_capacity: 1,
        ..config()
    })
    .unwrap();
    render(&mut ctx, 1, &snapshot);
    let generation = ctx.outputs().unwrap().program_view.generation;
    let second = color(&mut studio, 2, [0, 200, 0, 255]);
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(second);
    assert_eq!(
        pixel(&render(&mut ctx, 2, &snapshot), 64, 20, 20),
        [0, 200, 0, 255]
    );
    assert_eq!(ctx.outputs().unwrap().program_view.generation, generation);
}
