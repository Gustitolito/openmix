mod common;

use std::hint::black_box;

use openmix_compositor::format::FrameColorInfo;
use openmix_compositor::plan::{InputResidency, PlanConfig, ResidentSource, TargetRef};
use openmix_compositor::{
    AlphaMode, ChromaSiting, ColorMatrix, ColorRange, CompositorPixelFormat, CompositorPlan,
    ReadbackFormat,
};
use openmix_core::{
    AudioMeterFrame, LayerConfig, OutputRoutingSource, OverlayState, TransitionKind,
};

use common::{config, engine, media, transition};

#[test]
fn prepares_one_hundred_steady_state_ticks_without_allocating() {
    let mut studio = engine();
    let ids = [1, 2, 3, 4, 5, 6].map(|n| media(&mut studio, n));
    let mut snapshot = studio.snapshot();
    for input in &mut snapshot.inputs[..2] {
        std::sync::Arc::make_mut(input).layers.slots[9] = Some(LayerConfig::new(ids[4]));
    }
    for (channel, id) in snapshot.overlays.iter_mut().zip(&ids[2..]) {
        channel.input = Some(*id);
        channel.state = OverlayState::OnAir;
    }
    let fullscreen = &mut snapshot.outputs.fullscreen;
    fullscreen.active = true;
    fullscreen.output_2_active = true;
    fullscreen.source_1 = OutputRoutingSource::Input(ids[0]);
    fullscreen.source_2 = OutputRoutingSource::Input(ids[1]);
    let config = openmix_compositor::CompositorConfig {
        readback_format: Some(ReadbackFormat::Nv12),
        ..config()
    };
    let mut plan = CompositorPlan::new(PlanConfig::from_compositor(&config, 256));
    for (handle, id) in (0..).zip(ids) {
        plan.set_residency(
            id,
            InputResidency {
                handle,
                source: ResidentSource::Frames {
                    width: 64,
                    height: 64,
                    color: FrameColorInfo {
                        format: CompositorPixelFormat::Rgba8,
                        matrix: ColorMatrix::SrgbIdentity,
                        range: ColorRange::Full,
                        alpha: AlphaMode::Opaque,
                        siting: ChromaSiting::Centered,
                    },
                },
            },
        );
    }
    snapshot.mixes[0].active_transition = Some(transition(TransitionKind::Merge, ids[0], ids[1]));
    let meters = AudioMeterFrame::default();
    plan.prepare_tick(&snapshot, &meters);
    let counts = allocation_counter::measure(|| {
        for tick in 0..100 {
            snapshot.clock_us = tick * 16_667;
            let stats = black_box(plan.prepare_tick(&snapshot, &meters));
            assert_eq!(stats.dropped_draws, 0);
            assert!(stats.hud_instances > 0);
            assert_eq!(stats.uniform_bytes % 256, 0);
            assert_eq!(
                plan.passes()
                    .iter()
                    .filter(|pass| matches!(pass.target, TargetRef::Fullscreen(_)))
                    .count(),
                2,
            );
        }
    });
    assert_eq!(counts.count_total, 0, "{counts:?}");
}
