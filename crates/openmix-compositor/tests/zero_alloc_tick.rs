mod common;

use std::collections::BTreeMap;
use std::hint::black_box;
use std::sync::Arc;

use openmix_compositor::format::FrameColorInfo;
use openmix_compositor::multiview::HUD_CAPACITY;
use openmix_compositor::plan::{InputResidency, PlanConfig, ResidentSource, TargetRef};
use openmix_compositor::{
    AlphaMode, ChromaSiting, ColorMatrix, ColorRange, CompositorConfig, CompositorPixelFormat,
    CompositorPlan, MultiviewConfig, MultiviewLayout, ReadbackFormat,
};
use openmix_core::{
    AudioMeterFrame, CueHealthIssue, CueId, InputId, LayerConfig, OutputRoutingSource,
    OverlayState, RundownCue, RundownCueAction, RundownDefinition, RundownFault, RundownFaultKind,
    RundownState, RundownStatus, StingerSlot, TransitionKind,
};
use uuid::Uuid;

use common::{config, engine, media, transition};

#[test]
#[allow(clippy::too_many_lines)] // Keep the full stress fixture and allocation window together.
fn prepares_one_hundred_steady_state_ticks_without_allocating() {
    let mut studio = engine();
    let ids = [1, 2, 3, 4, 5, 6].map(|n| media(&mut studio, n));
    let overlay_media = [7, 8, 9, 10].map(|n| media(&mut studio, n));
    let stinger_media = [11, 12, 13, 14].map(|n| media(&mut studio, n));
    let mut snapshot = studio.snapshot();
    for input in &mut snapshot.inputs[..2] {
        std::sync::Arc::make_mut(input).layers.slots[9] = Some(LayerConfig::new(ids[4]));
    }
    for (channel, id) in snapshot
        .overlays
        .iter_mut()
        .zip(ids[2..].iter().copied().chain(overlay_media))
    {
        channel.input = Some(id);
        channel.state = OverlayState::OnAir;
    }
    let slots = &StingerSlot::ALL[4..];
    for (slot, id) in slots.iter().zip(stinger_media) {
        snapshot.transitions.stinger_mut(*slot).input_id = Some(id);
    }
    let fullscreen = &mut snapshot.outputs.fullscreen;
    fullscreen.active = true;
    fullscreen.output_2_active = true;
    fullscreen.source_1 = OutputRoutingSource::Input(ids[0]);
    fullscreen.source_2 = OutputRoutingSource::Input(ids[1]);
    snapshot.outputs.dual_canvas.enabled = true;
    snapshot.outputs.dual_canvas.overlay_mask = u8::MAX;
    snapshot.captions.config.enabled = true;
    snapshot.captions.config.open_captions_enabled = true;
    snapshot.captions.config.open_captions_vertical = true;
    snapshot
        .outputs
        .dual_canvas
        .input_framings
        .insert(ids[0].to_string(), openmix_core::VerticalFraming::default());
    snapshot.outputs.multiview.layout = MultiviewLayout::TopPreviewProgram24;
    snapshot.outputs.multiview.cell_overrides.insert(
        "2".into(),
        openmix_core::MultiviewCellSource::VerticalProgram,
    );
    let config = openmix_compositor::CompositorConfig {
        dual_canvas: snapshot.outputs.dual_canvas.extent(),
        multiview: snapshot.outputs.multiview.clone(),
        readback_format: Some(ReadbackFormat::Nv12),
        ..config()
    };
    let mut plan = CompositorPlan::new(PlanConfig::from_compositor(&config, 256));
    plan.set_open_captions_residency(true, true);
    for (handle, id) in (0..).zip(ids.into_iter().chain(overlay_media).chain(stinger_media)) {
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
        for (tick, &slot) in (0..100).zip(slots.iter().cycle()) {
            snapshot.mixes[0].active_transition = Some(transition(
                TransitionKind::from_stinger_slot(slot),
                ids[0],
                ids[1],
            ));
            snapshot.clock_us = tick * 16_667;
            let stats = black_box(plan.prepare_tick(&snapshot, &meters));
            assert_eq!(stats.dropped_draws, 0);
            assert!(stats.hud_instances > 0);
            assert!(
                plan.passes()
                    .iter()
                    .any(|p| p.target == TargetRef::VerticalBus)
            );
            assert_eq!(
                plan.passes()
                    .iter()
                    .filter(|p| p.target == TargetRef::VerticalOverlay)
                    .count(),
                9
            );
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

fn rundown_hud_fixture_state() -> (RundownState, [CueId; 3], RundownFault) {
    let cue_unicode = CueId(Uuid::from_u128(1001));
    let cue_ascii = CueId(Uuid::from_u128(1002));
    let cue_untimed = CueId(Uuid::from_u128(1003));
    let mut first = RundownCue::new(
        cue_unicode,
        "Abertura Especial — Transmissão Ao Vivo com Múltiplos Segmentos 🎬 日本語 ".repeat(4),
        RundownCueAction::SegmentMarker,
    );
    first.planned_duration_ms = 30_000;
    let mut second = RundownCue::new(
        cue_ascii,
        "Breaking News Segment   With   Repeated   Whitespace   And   Long   Title   ".repeat(5),
        RundownCueAction::SegmentMarker,
    );
    second.planned_duration_ms = 45_000;
    let third = RundownCue::new(
        cue_untimed,
        "Entrevista Especial — Debate de Encerramento com Convidados Internacionais ".repeat(4),
        RundownCueAction::SegmentMarker,
    );
    let mut cue_faults = BTreeMap::new();
    cue_faults.insert(
        cue_ascii,
        CueHealthIssue::MissingInput {
            input_id: InputId(Uuid::from_u128(9999)),
        },
    );
    let fault = RundownFault {
        cue_id: Some(cue_ascii),
        kind: RundownFaultKind::InvalidTarget,
        detail: "missing target input for rundown hud zero-alloc test".into(),
    };
    let state = RundownState {
        definition: Arc::new(RundownDefinition {
            name: "Evening News Broadcast — Live Special Edition".into(),
            auto_advance_enabled: true,
            auto_preview_next: true,
            cues: vec![first, second, third],
        }),
        status: RundownStatus::Running,
        active_cue_id: Some(cue_unicode),
        next_cue_id: Some(cue_ascii),
        cue_planned_ms: 30_000,
        cue_elapsed_ms: 5_000,
        cue_remaining_ms: Some(25_000),
        show_planned_total_ms: 75_000,
        show_elapsed_ms: 5_000,
        show_variance_ms: -8_000,
        fault: None,
        cue_faults: Arc::new(cue_faults),
    };
    (state, [cue_unicode, cue_ascii, cue_untimed], fault)
}

fn seed_residency(plan: &mut CompositorPlan, ids: &[InputId]) {
    for (handle, &id) in (0..).zip(ids) {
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
}

#[test]
fn prepares_one_hundred_ticks_with_rundown_hud_and_long_titles_without_allocating() {
    for layout in [
        MultiviewLayout::TopPreviewProgram16,
        MultiviewLayout::TopPreviewProgram24,
        MultiviewLayout::Grid6x4,
    ] {
        assert_rundown_hud_zero_alloc(layout);
    }
}

fn assert_rundown_hud_zero_alloc(layout: MultiviewLayout) {
    let mut studio = engine();
    let ids: Vec<_> = (1..=24).map(|n| media(&mut studio, n)).collect();
    let mut snapshot = studio.snapshot();
    for input in &mut snapshot.inputs {
        Arc::make_mut(input).short_title = "Transmissão – Long Live Input É Label".repeat(3);
    }
    for input in &mut snapshot.inputs[..2] {
        Arc::make_mut(input).layers.slots[9] = Some(LayerConfig::new(ids[4]));
    }
    for channel in &mut snapshot.overlays {
        channel.input = Some(ids[23]);
        channel.state = OverlayState::OnAir;
    }
    snapshot.mixes[0].active_transition = Some(transition(TransitionKind::Merge, ids[0], ids[1]));
    let (rundown, cue_ids, fault) = rundown_hud_fixture_state();
    snapshot.rundown = rundown;

    let hd_config = CompositorConfig {
        width: 1920,
        height: 1080,
        readback_format: Some(ReadbackFormat::Nv12),
        multiview: MultiviewConfig {
            layout,
            cell_overrides: [(
                layout.cell_count().to_string(),
                openmix_compositor::MultiviewCellSource::Input(ids[23]),
            )]
            .into(),
            show_rundown: true,
            ..MultiviewConfig::default()
        },
        ..config()
    };
    let hidden_config = CompositorConfig {
        multiview: MultiviewConfig {
            show_rundown: false,
            ..hd_config.multiview.clone()
        },
        ..hd_config.clone()
    };
    let mut plan = CompositorPlan::new(PlanConfig::from_compositor(&hd_config, 256));
    let mut baseline_plan = CompositorPlan::new(PlanConfig::from_compositor(&hidden_config, 256));
    seed_residency(&mut plan, &ids);
    seed_residency(&mut baseline_plan, &ids);

    let reading = openmix_core::StereoMeterReading {
        peak_left: 0.9,
        peak_right: 0.7,
        ..Default::default()
    };
    let mut meters = AudioMeterFrame::default();
    meters.buses.fill(reading);
    meters
        .inputs
        .extend(ids.into_iter().map(|id| (id, reading)));
    let base_hud = baseline_plan.prepare_tick(&snapshot, &meters).hud_instances;
    assert!(plan.prepare_tick(&snapshot, &meters).hud_instances > base_hud);

    let mut staged_fault = Some(fault);
    let hud_capacity = u32::try_from(HUD_CAPACITY).unwrap();
    let counts = allocation_counter::measure(|| {
        for tick in 0_u16..100 {
            let elapsed_ms = u64::from(tick) * 1_000;
            let signed_ms = i64::from(tick) * 1_000;
            let active_index = usize::from(tick) % cue_ids.len();
            snapshot.clock_us = u64::from(tick) * 16_667;
            snapshot.rundown.status = if tick % 2 == 0 {
                RundownStatus::Running
            } else {
                RundownStatus::Held
            };
            snapshot.rundown.active_cue_id = Some(cue_ids[active_index]);
            snapshot.rundown.next_cue_id = cue_ids.get(active_index + 1).copied();
            snapshot.rundown.cue_planned_ms = match active_index {
                0 => 30_000,
                1 => 45_000,
                _ => 0,
            };
            snapshot.rundown.cue_elapsed_ms = elapsed_ms;
            snapshot.rundown.cue_remaining_ms = match active_index {
                0 => Some(30_000 - signed_ms),
                1 => Some(45_000 - signed_ms),
                _ => None,
            };
            snapshot.rundown.show_elapsed_ms = elapsed_ms;
            snapshot.rundown.show_variance_ms = signed_ms - 40_000;
            if tick % 10 == 0 {
                std::mem::swap(&mut snapshot.rundown.fault, &mut staged_fault);
            }
            let stats = black_box(plan.prepare_tick(&snapshot, &meters));
            assert_eq!(stats.dropped_draws, 0);
            assert!(stats.hud_instances > base_hud);
            assert!(stats.hud_instances < hud_capacity);
            assert_eq!(stats.uniform_bytes % 256, 0);
        }
    });
    assert_eq!(counts.count_total, 0, "{counts:?}");
}

#[test]
fn replay_quad_cell_plans_an_independent_texture_without_allocating() {
    use openmix_compositor::plan::TexRef;
    use openmix_core::{MultiviewCellSource, ReplayChannel};

    let mut snapshot = engine().snapshot();
    let channel = ReplayChannel::B;
    snapshot
        .outputs
        .multiview
        .cell_overrides
        .insert("1".into(), MultiviewCellSource::ReplayQuad(channel));
    let settings = CompositorConfig {
        multiview: snapshot.outputs.multiview.clone(),
        ..config()
    };
    let mut plan = CompositorPlan::new(PlanConfig::from_compositor(&settings, 256));
    plan.set_residency(
        channel.quad_surface_id(),
        InputResidency {
            handle: 8,
            source: ResidentSource::Frames {
                width: 64,
                height: 36,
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
    let meters = AudioMeterFrame::default();
    assert!(!snapshot.replay.channels[channel.index()].quad_view);
    let counts = allocation_counter::measure(|| {
        plan.prepare_tick(&snapshot, &meters);
    });
    assert_eq!(counts.count_total, 0, "{counts:?}");
    let passes = plan.passes();
    let quad = passes
        .iter()
        .position(|pass| pass.target == TargetRef::Norm(8))
        .unwrap();
    let mv = passes
        .iter()
        .position(|pass| pass.target == TargetRef::Multiview)
        .unwrap();
    assert!(quad < mv);
    let [start, end] = passes[mv].draws.map(|index| index as usize);
    assert!(
        plan.draws()[start..end]
            .iter()
            .any(|draw| draw.textures[0] == TexRef::Norm(8))
    );
}
