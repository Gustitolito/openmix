mod common;

use openmix_compositor::{CompositorContext, SurfaceTarget};
use openmix_core::{
    BorderConfig, InputSourceConfig, LayerConfig, LayerSlot, MixId, OverlayState, TransitionKind,
};
use std::sync::Arc;

use common::{add, color, config, encode, engine, near, pixel, render, transition};

const BLACK: [u8; 4] = [0, 0, 0, 255];
const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255; 4];

#[test]
fn ten_layers_rounded_border_aux_reentry_and_iterative_cycle_defense() {
    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let base = add(&mut studio, 1, InputSourceConfig::Blank);
    let red = color(&mut studio, 2, RED);
    let blue = color(&mut studio, 3, BLUE);
    let reentry = add(&mut studio, 4, InputSourceConfig::Mix { mix: MixId::Mix2 });
    let virtual_input = add(
        &mut studio,
        5,
        InputSourceConfig::Virtual {
            source_input: reentry,
        },
    );
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(base);
    snapshot.mixes[1].program = Some(blue);
    let record = Arc::make_mut(&mut snapshot.inputs[0]);
    for slot in LayerSlot::ALL {
        record.layers.slots[slot.index()] = Some(LayerConfig::new(red));
    }
    let mut top = LayerConfig::new(virtual_input);
    top.transform.zoom_x = 0.5;
    top.transform.zoom_y = 0.5;
    top.border = BorderConfig {
        enabled: true,
        thickness_px: 3.0,
        corner_radius_px: 8.0,
        color_rgba: WHITE,
    };
    record.layers.slots[9] = Some(top);
    Arc::make_mut(&mut snapshot.inputs[4]).layers.slots[0] = Some(LayerConfig::new(base));
    let mut ctx = CompositorContext::new_headless(config()).unwrap();
    let program = render(&mut ctx, 1, &snapshot);
    assert_eq!(ctx.plan().stats().cyclic_edges_suppressed, 1);
    assert_eq!(pixel(&program, 64, 32, 32), BLUE);
    near(
        pixel(&program, 64, 32, 17),
        [encode(0.5), encode(0.5), 255, 255],
        2,
    );
    assert_eq!(pixel(&program, 64, 16, 16), RED);
    assert_eq!(pixel(&program, 64, 4, 4), RED);
}

#[test]
fn merge_morphs_shared_layer_across_slots_and_fades_unmatched_layers() {
    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let a = add(&mut studio, 1, InputSourceConfig::Blank);
    let b = add(&mut studio, 2, InputSourceConfig::Blank);
    let shared = color(&mut studio, 3, WHITE);
    let only_a = color(&mut studio, 4, RED);
    let only_b = color(&mut studio, 5, BLUE);
    let mut snapshot = studio.snapshot();
    for (side, pan_x, side_id) in [(0, -0.5, only_a), (1, 0.5, only_b)] {
        let mut matching = LayerConfig::new(shared);
        matching.transform.pan_x = pan_x;
        matching.transform.zoom_x = 0.25;
        matching.transform.zoom_y = 0.25;
        let mut unique = LayerConfig::new(side_id);
        unique.transform = matching.transform;
        unique.transform.pan_y = 0.5;
        let record = Arc::make_mut(&mut snapshot.inputs[side]);
        record.layers.slots[side * 9] = Some(matching);
        record.layers.slots[3] = Some(unique);
    }
    snapshot.mixes[0].active_transition = Some(transition(TransitionKind::Merge, a, b));
    let mut ctx = CompositorContext::new_headless(config()).unwrap();
    let program = render(&mut ctx, 1, &snapshot);
    assert_eq!(pixel(&program, 64, 32, 32), WHITE);
    assert_eq!(pixel(&program, 64, 16, 32), BLACK);
    assert_eq!(pixel(&program, 64, 48, 32), BLACK);
    near(pixel(&program, 64, 16, 48), [encode(0.5), 0, 0, 255], 1);
    near(pixel(&program, 64, 48, 48), [0, 0, encode(0.5), 255], 1);
}

#[test]
fn overlays_are_ordered_before_ftb_and_preview_pip_stays_off_air() {
    let _gpu = common::gpu_lock();
    let mut studio = engine();
    let base = color(&mut studio, 1, BLACK);
    let ch1 = color(&mut studio, 2, RED);
    let ch2 = color(&mut studio, 3, [0, 255, 0, 255]);
    let ch3 = color(&mut studio, 4, BLUE);
    let overlay_colors = [
        RED,
        [0, 255, 0, 255],
        BLUE,
        [255, 255, 0, 255],
        [255, 0, 255, 255],
        [0, 255, 255, 255],
        RED,
        WHITE,
    ];
    let overlay_inputs = std::array::from_fn::<_, 8, _>(|index| {
        color(&mut studio, 10 + index as u128, overlay_colors[index])
    });
    let mut snapshot = studio.snapshot();
    snapshot.mixes[0].program = Some(base);
    snapshot.mixes[1].program = Some(ch1);
    snapshot.mixes[2].program = Some(ch2);
    snapshot.mixes[3].program = Some(ch3);
    snapshot.mixes[0].fade_to_black.progress = 0.5;
    for (overlay, id) in snapshot.overlays.iter_mut().zip(overlay_inputs) {
        overlay.input = Some(id);
        overlay.state = OverlayState::OnAir;
    }
    let mut ctx = CompositorContext::new_headless(config()).unwrap();
    for (index, rgb) in overlay_colors.into_iter().rev().enumerate() {
        let frame = render(&mut ctx, index as u64 + 1, &snapshot);
        let [r, g, b, _] = rgb.map(|v| if v == 255 { encode(0.5) } else { 0 });
        near(pixel(&frame, 64, 32, 32), [r, g, b, 255], 1);
        snapshot.overlays[7 - index].state = OverlayState::Off;
    }
    let overlay = &mut snapshot.overlays[7];
    overlay.state = OverlayState::Previewing;
    overlay.layout.full_screen = false;
    overlay.layout.transform.zoom_x = 0.5;
    overlay.layout.transform.zoom_y = 0.5;
    let output = render(&mut ctx, 9, &snapshot);
    assert_eq!(pixel(&output, 64, 32, 32), BLACK);
    let preview = |ctx: &CompositorContext| {
        ctx.read_surface_blocking(SurfaceTarget::Preview(MixId::Main))
            .unwrap()
    };
    assert_eq!(pixel(&preview(&ctx), 64, 32, 32), WHITE);
    assert_eq!(pixel(&preview(&ctx), 64, 4, 4), BLACK);
    snapshot.overlays[7].zoomed = true;
    render(&mut ctx, 10, &snapshot);
    assert_eq!(pixel(&preview(&ctx), 64, 4, 4), WHITE);
    for (mix, rgb) in [
        (MixId::Mix2, RED),
        (MixId::Mix3, [0, 255, 0, 255]),
        (MixId::Mix4, BLUE),
    ] {
        let bytes = ctx
            .read_surface_blocking(SurfaceTarget::Program(mix))
            .unwrap();
        assert_eq!(pixel(&bytes, 64, 32, 32), rgb);
    }
}
