//! Deterministic integration tests for the Live Show Rundown engine (SPEC-16 §3 / #26).

mod common;

use common::{
    add, add_color, add_video, apply, assert_noop, assert_rejected, has_event, id, reject,
    sim_engine, tick_ms, tick_us,
};
use openmix_core::{
    CoreCommand, CoreError, CueAdvanceMode, CueHealthIssue, CueId, CuePoint, DataSourceId,
    DataSourceKind, DataSourcePreset, InputSourceConfig, InputState, MixId, OverlayChannel,
    OverlayState, PairedOverlayAction, PlaylistEntry, PresetFormat, RundownCue, RundownCueAction,
    RundownDataRowOperation, RundownDefinition, RundownFaultKind, RundownMediaOperation,
    RundownOverlayOperation, RundownStatus, RundownTransitionOverride, SkipSegment,
    StudioEventKind, TitlePlaybackPhase, TransitionKind, deserialize_preset, serialize_preset,
};
use uuid::Uuid;

fn cue_id(n: u128) -> CueId {
    CueId(Uuid::from_u128(n))
}

fn source_id(n: u128) -> DataSourceId {
    DataSourceId(Uuid::from_u128(n))
}

fn marker_cue(n: u128, title: &str, planned_ms: u64, mode: CueAdvanceMode) -> RundownCue {
    let mut cue = RundownCue::new(cue_id(n), title, RundownCueAction::SegmentMarker);
    cue.planned_duration_ms = planned_ms;
    cue.advance_mode = mode;
    cue
}

fn switch_cue(n: u128, title: &str, input: openmix_core::InputId) -> RundownCue {
    RundownCue::new(
        cue_id(n),
        title,
        RundownCueAction::SwitchProgram {
            input_id: input,
            playlist_index: None,
            cue_point_id: None,
            overlay_action: None,
        },
    )
}

#[test]
fn go_executes_switch_program_transitions_cues_and_auto_preview() {
    let mut engine = sim_engine();
    let cam1 = add_color(&mut engine, 1, "Cam 1");
    let cam2 = add_color(&mut engine, 2, "Cam 2");
    let gfx = add_color(&mut engine, 3, "Lower Third");
    let chapter = cue_id(500);
    let mut pl_entry0 = PlaylistEntry::new("a.mp4", "Clip A", 10_000);
    pl_entry0.cues = vec![CuePoint {
        id: chapter,
        label: "Chorus".into(),
        position_ms: 4_000,
    }];
    let playlist = add(
        &mut engine,
        id(5),
        "VT Playlist",
        InputSourceConfig::Playlist {
            items: vec![pl_entry0, PlaylistEntry::new("b.mp4", "Clip B", 8_000)],
            shuffle: false,
        },
    );

    let c1 = RundownCue::new(
        cue_id(1),
        "Take VT",
        RundownCueAction::SwitchProgram {
            input_id: playlist,
            playlist_index: Some(0),
            cue_point_id: Some(chapter),
            overlay_action: Some(PairedOverlayAction::OverlayIn {
                channel: OverlayChannel::Channel1,
                input_id: gfx,
            }),
        },
    );
    let mut c2 = RundownCue::new(
        cue_id(2),
        "Fade Cam 2",
        RundownCueAction::SwitchProgram {
            input_id: cam2,
            playlist_index: None,
            cue_point_id: None,
            overlay_action: Some(PairedOverlayAction::ClearAll { immediate: true }),
        },
    );
    c2.transition = Some(RundownTransitionOverride {
        kind: TransitionKind::Fade,
        duration_ms: Some(400),
    });
    let c3 = switch_cue(3, "Back to Cam 1", cam1);

    for cue in [c1, c2, c3] {
        apply(
            &mut engine,
            CoreCommand::RundownAddCue {
                cue,
                insert_at: None,
            },
        );
    }

    // GO 1: playlist entry 0 at 4000ms on Main Program, Overlay 1 active, auto-preview Cam 2.
    let out = apply(&mut engine, CoreCommand::RundownGo);
    assert!(has_event(
        &out,
        &StudioEventKind::RundownCueExecuted {
            cue_id: cue_id(1),
            auto_advanced: false,
        }
    ));
    let s = engine.state();
    assert_eq!(s.mix(MixId::Main).program, Some(playlist));
    assert_eq!(s.mix(MixId::Main).preview, Some(cam2));
    let pl_pb = &s.input_by_id(playlist).unwrap().playback;
    assert_eq!(pl_pb.active_playlist_index, Some(0));
    assert_eq!(pl_pb.position_ms, 4_000);
    assert_eq!(pl_pb.state, InputState::Running);
    assert_eq!(s.overlay(OverlayChannel::Channel1).input, Some(gfx));
    assert_eq!(s.rundown.status, RundownStatus::Running);
    assert_eq!(s.rundown.active_cue_id, Some(cue_id(1)));
    assert_eq!(s.rundown.next_cue_id, Some(cue_id(2)));

    // GO 2: starts 400ms Fade to Cam 2 and clears overlays immediately.
    apply(&mut engine, CoreCommand::RundownGo);
    assert!(engine.state().mix(MixId::Main).active_transition.is_some());
    assert_eq!(
        engine.state().overlay(OverlayChannel::Channel1).state,
        OverlayState::Off
    );
    // Complete fade -> Main Program becomes Cam 2 and deferred auto_preview_next loads Cam 1!
    tick_ms(&mut engine, 400);
    assert_eq!(engine.state().mix(MixId::Main).program, Some(cam2));
    assert_eq!(engine.state().mix(MixId::Main).preview, Some(cam1));
}

fn add_data_source(engine: &mut openmix_core::StudioEngine, ds: DataSourceId, rows: usize) {
    apply(
        engine,
        CoreCommand::UpsertDataSource {
            source: DataSourcePreset {
                id: ds,
                name: "Scores".into(),
                enabled: true,
                kind: DataSourceKind::JsonFile {
                    path: "scores.json".into(),
                    poll_interval_ms: 500,
                },
                selected_row: 0,
            },
        },
    );
    apply(
        engine,
        CoreCommand::ReportDataSourceStatus {
            id: ds,
            health: openmix_core::DataSourceHealth::Active,
            row_count: rows,
            last_updated_ms: Some(100),
            preview_fields: std::collections::BTreeMap::new(),
        },
    );
}

#[test]
fn go_executes_overlay_media_title_data_and_marker_actions() {
    let mut engine = sim_engine();
    let cam1 = add_color(&mut engine, 1, "Cam 1");
    let gfx = add_color(&mut engine, 2, "Bug");
    let title = add(
        &mut engine,
        id(3),
        "Title",
        InputSourceConfig::Title {
            template_path: "builtin://lower-third-clean".into(),
        },
    );
    let playlist = add(
        &mut engine,
        id(4),
        "Playlist",
        InputSourceConfig::Playlist {
            items: vec![
                PlaylistEntry::new("a.mp4", "Clip A", 5_000),
                PlaylistEntry::new("b.mp4", "Clip B", 8_000),
            ],
            shuffle: false,
        },
    );
    let ds = source_id(10);
    add_data_source(&mut engine, ds, 5);

    let def = RundownDefinition {
        name: "Action Suite".into(),
        auto_advance_enabled: false,
        auto_preview_next: false,
        cues: vec![
            RundownCue::new(
                cue_id(1),
                "Title Intro",
                RundownCueAction::TitleAnimation {
                    input_id: title,
                    phase: TitlePlaybackPhase::Intro,
                },
            ),
            RundownCue::new(
                cue_id(2),
                "Step Data",
                RundownCueAction::DataSourceRow {
                    source_id: ds,
                    operation: RundownDataRowOperation::Step { delta: 2 },
                },
            ),
            RundownCue::new(
                cue_id(3),
                "Bug In",
                RundownCueAction::OverlayControl {
                    channel: OverlayChannel::Channel2,
                    operation: RundownOverlayOperation::Toggle,
                    input_id: Some(gfx),
                },
            ),
            RundownCue::new(
                cue_id(4),
                "Restart Entry 1",
                RundownCueAction::MediaPlayback {
                    input_id: playlist,
                    operation: RundownMediaOperation::Restart,
                    playlist_index: Some(1),
                    cue_point_id: None,
                },
            ),
            marker_cue(5, "Host Wrap", 10_000, CueAdvanceMode::Manual),
        ],
    };
    apply(&mut engine, CoreCommand::RundownReplace { definition: def });

    apply(&mut engine, CoreCommand::RundownGo);
    let title_cfg = &engine.state().input_by_id(title).unwrap().title_config;
    assert_eq!(title_cfg.desired_phase, TitlePlaybackPhase::Intro);
    assert_eq!(title_cfg.trigger_seq, 1);

    apply(&mut engine, CoreCommand::RundownGo);
    assert_eq!(engine.state().data_sources[0].selected_row, 2);

    apply(&mut engine, CoreCommand::RundownGo);
    assert_eq!(
        engine.state().overlay(OverlayChannel::Channel2).input,
        Some(gfx)
    );

    apply(&mut engine, CoreCommand::RundownGo);
    let pl_pb = &engine.state().input_by_id(playlist).unwrap().playback;
    assert_eq!(pl_pb.active_playlist_index, Some(1));
    assert_eq!(pl_pb.position_ms, 0);
    assert_eq!(pl_pb.state, InputState::Running);

    apply(&mut engine, CoreCommand::RundownGo);
    assert_eq!(engine.state().mix(MixId::Main).program, Some(cam1));
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(5)));
    assert_eq!(engine.state().rundown.next_cue_id, None);
}

#[test]
fn hold_continues_timers_suppresses_auto_advance_and_prevents_surprise_release() {
    let mut engine = common::engine();
    apply(
        &mut engine,
        CoreCommand::RundownSetAutoAdvance { enabled: true },
    );
    apply(
        &mut engine,
        CoreCommand::RundownAddCue {
            cue: marker_cue(1, "Intro", 5_000, CueAdvanceMode::AutoOnDuration),
            insert_at: None,
        },
    );
    apply(
        &mut engine,
        CoreCommand::RundownAddCue {
            cue: marker_cue(2, "Segment 2", 5_000, CueAdvanceMode::AutoOnDuration),
            insert_at: None,
        },
    );
    apply(
        &mut engine,
        CoreCommand::RundownAddCue {
            cue: marker_cue(3, "Outro", 5_000, CueAdvanceMode::Manual),
            insert_at: None,
        },
    );

    // HOLD is a clean no-op when Idle.
    assert_noop(&mut engine, CoreCommand::RundownToggleHold);
    assert_noop(&mut engine, CoreCommand::RundownSetHold { held: true });

    // Start Cue 1, engage HOLD before deadline, release HOLD still before deadline -> should fire at 5s.
    apply(&mut engine, CoreCommand::RundownGo);
    tick_ms(&mut engine, 2_000);
    apply(&mut engine, CoreCommand::RundownToggleHold);
    assert_eq!(engine.state().rundown.status, RundownStatus::Held);
    tick_ms(&mut engine, 1_000);
    assert_eq!(engine.state().rundown.cue_elapsed_ms, 3_000);
    assert_eq!(engine.state().rundown.show_elapsed_ms, 3_000);
    apply(&mut engine, CoreCommand::RundownSetHold { held: false });
    assert_eq!(engine.state().rundown.status, RundownStatus::Running);
    tick_ms(&mut engine, 2_000);
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(2)));

    // Now on Cue 2 (5_000ms): engage HOLD at 3_000ms, let timer cross deadline to 7_000ms!
    tick_ms(&mut engine, 3_000);
    apply(&mut engine, CoreCommand::RundownSetHold { held: true });
    tick_ms(&mut engine, 4_000);
    let r = &engine.state().rundown;
    assert_eq!(r.status, RundownStatus::Held);
    assert_eq!(r.active_cue_id, Some(cue_id(2)));
    assert_eq!(r.cue_elapsed_ms, 7_000);
    assert_eq!(r.cue_remaining_ms, Some(-2_000));
    assert!(r.is_overtime());
    assert_eq!(r.show_elapsed_ms, 12_000);
    assert_eq!(r.show_variance_ms, 2_000);

    // Release HOLD after deadline passed: MUST NOT surprise-fire on subsequent ticks!
    apply(&mut engine, CoreCommand::RundownSetHold { held: false });
    assert_eq!(engine.state().rundown.status, RundownStatus::Running);
    tick_ms(&mut engine, 1_000);
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(2)));
    assert_eq!(engine.state().rundown.cue_elapsed_ms, 8_000);

    // Explicit GO advances cleanly to Cue 3.
    apply(&mut engine, CoreCommand::RundownGo);
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(3)));
    assert_eq!(engine.state().rundown.cue_elapsed_ms, 0);
}

#[test]
fn skip_and_unskip_advance_armed_pointer_and_restore_list_order() {
    let mut engine = common::engine();
    let cam1 = add_color(&mut engine, 1, "Cam 1");
    let cam2 = add_color(&mut engine, 2, "Cam 2");
    let cam3 = add_color(&mut engine, 3, "Cam 3");

    for (n, title, input) in [(1, "C1", cam1), (2, "C2", cam2), (3, "C3", cam3)] {
        let mut cue = switch_cue(n, title, input);
        cue.planned_duration_ms = 10_000;
        apply(
            &mut engine,
            CoreCommand::RundownAddCue {
                cue,
                insert_at: None,
            },
        );
    }
    assert_eq!(engine.state().rundown.show_planned_total_ms, 30_000);

    apply(&mut engine, CoreCommand::RundownGo);
    tick_ms(&mut engine, 1_500);
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(1)));
    assert_eq!(engine.state().rundown.next_cue_id, Some(cue_id(2)));
    assert_eq!(engine.state().mix(MixId::Main).preview, Some(cam2));

    // Cannot skip active cue.
    reject(
        &mut engine,
        CoreCommand::RundownSkip {
            cue_id: Some(cue_id(1)),
        },
    );

    // Skip armed next cue (Cue 2) -> advances pointer to Cue 3 without touching Program or timing.
    apply(&mut engine, CoreCommand::RundownSkip { cue_id: None });
    let r = &engine.state().rundown;
    assert_eq!(engine.state().mix(MixId::Main).program, Some(cam1));
    assert_eq!(engine.state().mix(MixId::Main).preview, Some(cam3));
    assert_eq!(r.cue_elapsed_ms, 1_500);
    assert_eq!(r.next_cue_id, Some(cue_id(3)));
    assert_eq!(r.show_planned_total_ms, 20_000);
    assert!(r.cue_by_id(cue_id(2)).unwrap().skipped);

    // Unskip Cue 2 -> restores eligibility in list order (Cue 2 precedes Cue 3).
    apply(
        &mut engine,
        CoreCommand::RundownSetCueSkipped {
            cue_id: cue_id(2),
            skipped: false,
        },
    );
    let r = &engine.state().rundown;
    assert_eq!(r.next_cue_id, Some(cue_id(2)));
    assert_eq!(r.show_planned_total_ms, 30_000);
    assert_eq!(engine.state().mix(MixId::Main).preview, Some(cam2));
}

#[test]
fn auto_advance_duration_microseconds_and_trimmed_skipped_media_complete() {
    let mut engine = sim_engine();
    let clip = add_video(&mut engine, 1, "IntroClip");
    let cam = add_color(&mut engine, 2, "StudioCam");

    // Report 1000ms media, trim to [100, 600) with interior skip [200, 400) -> 300ms playable!
    apply(
        &mut engine,
        CoreCommand::ReportInputPlayback {
            id: clip,
            state: InputState::Paused,
            position_ms: 0,
            duration_ms: 1_000,
        },
    );
    apply(
        &mut engine,
        CoreCommand::SetInputTrim {
            input: clip,
            entry: None,
            mark_in_ms: Some(100),
            mark_out_ms: Some(600),
            skip_segments: vec![SkipSegment {
                start_ms: 200,
                end_ms: 400,
                label: None,
            }],
            cues: Vec::new(),
        },
    );
    apply(
        &mut engine,
        CoreCommand::SetInputAutoPlayback {
            id: clip,
            auto_play: true,
            auto_restart: true,
            auto_pause_out: true,
        },
    );

    let mut c1 = switch_cue(1, "Play Trimmed Clip", clip);
    c1.advance_mode = CueAdvanceMode::AutoOnMediaComplete;
    let c2 = marker_cue(2, "Timed Beat", 500, CueAdvanceMode::AutoOnDuration);
    let c3 = switch_cue(3, "Studio Cam", cam);

    // Verify playable duration helper reports 300ms (not raw 1000ms).
    assert_eq!(c1.effective_media_duration_ms(engine.state()), Some(300));

    apply(
        &mut engine,
        CoreCommand::RundownSetAutoAdvance { enabled: true },
    );
    for cue in [c1, c2, c3] {
        apply(
            &mut engine,
            CoreCommand::RundownAddCue {
                cue,
                insert_at: None,
            },
        );
    }

    // GO starts Cue 1 (trimmed clip starts at 100ms, skips [200, 400), completes at 600ms -> 300ms).
    apply(&mut engine, CoreCommand::RundownGo);
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(1)));
    tick_ms(&mut engine, 100);
    assert_eq!(
        engine
            .state()
            .input_by_id(clip)
            .unwrap()
            .playback
            .position_ms,
        400
    );
    tick_ms(&mut engine, 199);
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(1)));
    let out = tick_ms(&mut engine, 1);
    assert!(has_event(
        &out,
        &StudioEventKind::InputPlaybackCompleted { id: clip }
    ));
    assert!(has_event(
        &out,
        &StudioEventKind::RundownCueExecuted {
            cue_id: cue_id(2),
            auto_advanced: true,
        }
    ));
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(2)));

    // Sub-millisecond accumulation on Cue 2 (500ms via 333us ticks).
    for _ in 0..1_501 {
        tick_us(&mut engine, 333);
    }
    // 1501 * 333us = 499_833us -> 499ms -> still on Cue 2.
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(2)));
    assert_eq!(engine.state().rundown.cue_elapsed_ms, 499);

    // One more 333us tick crosses 500ms -> auto-advances to Cue 3!
    let out = tick_us(&mut engine, 333);
    assert!(has_event(
        &out,
        &StudioEventKind::RundownCueExecuted {
            cue_id: cue_id(3),
            auto_advanced: true,
        }
    ));
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(3)));
    assert_eq!(engine.state().mix(MixId::Main).program, Some(cam));
}

#[test]
fn auto_advance_media_complete_works_for_non_simulated_report_playback() {
    let mut engine = common::engine();
    let clip = add_video(&mut engine, 1, "Clip");
    let cam = add_color(&mut engine, 2, "Cam");
    apply(
        &mut engine,
        CoreCommand::RundownSetAutoAdvance { enabled: true },
    );
    let mut c1 = switch_cue(1, "Clip", clip);
    c1.advance_mode = CueAdvanceMode::AutoOnMediaComplete;
    let c2 = switch_cue(2, "Cam", cam);
    for cue in [c1, c2] {
        apply(
            &mut engine,
            CoreCommand::RundownAddCue {
                cue,
                insert_at: None,
            },
        );
    }
    apply(&mut engine, CoreCommand::RundownGo);
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(1)));

    // Real media backend reports completion via ReportInputPlayback.
    let out = apply(
        &mut engine,
        CoreCommand::ReportInputPlayback {
            id: clip,
            state: InputState::Completed,
            position_ms: 5_000,
            duration_ms: 5_000,
        },
    );
    assert!(has_event(
        &out,
        &StudioEventKind::RundownCueExecuted {
            cue_id: cue_id(2),
            auto_advanced: true,
        }
    ));
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(2)));
    assert_eq!(engine.state().mix(MixId::Main).program, Some(cam));
}

#[test]
fn select_next_jump_and_go_and_stop_preserve_program_overlays_and_outputs() {
    let mut engine = common::engine();
    let cam1 = add_color(&mut engine, 1, "Cam 1");
    let cam2 = add_color(&mut engine, 2, "Cam 2");
    let gfx = add_color(&mut engine, 3, "Gfx");

    let c1 = switch_cue(1, "C1", cam1);
    let mut c2 = switch_cue(2, "C2", cam2);
    c2.skipped = true;
    let c3 = switch_cue(3, "C3", cam2);
    for cue in [c1, c2, c3] {
        apply(
            &mut engine,
            CoreCommand::RundownAddCue {
                cue,
                insert_at: None,
            },
        );
    }

    // Cannot SelectNext or JumpAndGo onto a skipped cue.
    reject(
        &mut engine,
        CoreCommand::RundownSelectNext { cue_id: cue_id(2) },
    );
    reject(
        &mut engine,
        CoreCommand::RundownJumpAndGo { cue_id: cue_id(2) },
    );

    // SelectNext while Idle arms Cue 3 without firing.
    apply(
        &mut engine,
        CoreCommand::RundownSelectNext { cue_id: cue_id(3) },
    );
    assert_eq!(engine.state().rundown.status, RundownStatus::Idle);
    assert_eq!(engine.state().rundown.next_cue_id, Some(cue_id(3)));

    // JumpAndGo immediately executes Cue 1.
    apply(
        &mut engine,
        CoreCommand::RundownJumpAndGo { cue_id: cue_id(1) },
    );
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(1)));
    assert_eq!(engine.state().rundown.next_cue_id, Some(cue_id(3)));
    assert_eq!(engine.state().mix(MixId::Main).program, Some(cam1));

    // Bring up an overlay and start recording.
    apply(
        &mut engine,
        CoreCommand::OverlayIn {
            channel: OverlayChannel::Channel1,
            input: gfx,
        },
    );
    apply(&mut engine, CoreCommand::SetRecording { active: true });
    tick_ms(&mut engine, 2_000);

    // Stop disarms rundown to Idle while preserving Program, overlays, and recording.
    apply(&mut engine, CoreCommand::RundownStop);
    let s = engine.state();
    assert_eq!(s.rundown.status, RundownStatus::Idle);
    assert_eq!(s.rundown.active_cue_id, None);
    assert_eq!(s.rundown.next_cue_id, None);
    assert_eq!(s.rundown.cue_elapsed_ms, 0);
    assert_eq!(s.rundown.show_elapsed_ms, 0);
    assert_eq!(s.mix(MixId::Main).program, Some(cam1));
    assert_eq!(s.overlay(OverlayChannel::Channel1).input, Some(gfx));
    assert!(s.outputs.recording.active);

    // Second Stop is a clean no-op.
    assert_noop(&mut engine, CoreCommand::RundownStop);
}

#[test]
fn zero_duration_chain_guard_halts_into_held_with_fault() {
    let mut engine = common::engine();
    apply(
        &mut engine,
        CoreCommand::RundownSetAutoAdvance { enabled: true },
    );
    for cue in [
        marker_cue(1, "Timed", 500, CueAdvanceMode::AutoOnDuration),
        marker_cue(2, "Zero Auto", 0, CueAdvanceMode::AutoOnDuration),
        marker_cue(3, "After Zero", 500, CueAdvanceMode::Manual),
    ] {
        apply(
            &mut engine,
            CoreCommand::RundownAddCue {
                cue,
                insert_at: None,
            },
        );
    }

    apply(&mut engine, CoreCommand::RundownGo);
    let out = tick_ms(&mut engine, 500);
    assert!(has_event(
        &out,
        &StudioEventKind::RundownFaultRaised {
            cue_id: Some(cue_id(2)),
            fault: RundownFaultKind::ZeroDurationChain,
        }
    ));
    let r = &engine.state().rundown;
    assert_eq!(r.active_cue_id, Some(cue_id(2)));
    assert_eq!(r.next_cue_id, Some(cue_id(3)));
    assert_eq!(r.status, RundownStatus::Held);
    assert!(r.has_fault());
    assert_eq!(
        r.fault.as_ref().map(|f| f.kind),
        Some(RundownFaultKind::ZeroDurationChain)
    );
}

#[test]
fn missing_input_fault_isolation_protects_program_and_recovers_on_skip() {
    let mut engine = common::engine();
    let cam1 = add_color(&mut engine, 1, "Cam 1");
    let cam2 = add_color(&mut engine, 2, "Cam 2");
    let cam3 = add_color(&mut engine, 3, "Cam 3");

    let mut c1 = switch_cue(1, "Cam 1", cam1);
    c1.planned_duration_ms = 500;
    c1.advance_mode = CueAdvanceMode::AutoOnDuration;
    let c2 = switch_cue(2, "Deleted Cam 2", cam2);
    let c3 = switch_cue(3, "Cam 3", cam3);

    apply(
        &mut engine,
        CoreCommand::RundownSetAutoAdvance { enabled: true },
    );
    for cue in [c1, c2, c3] {
        apply(
            &mut engine,
            CoreCommand::RundownAddCue {
                cue,
                insert_at: None,
            },
        );
    }

    apply(&mut engine, CoreCommand::RundownGo);
    assert_eq!(engine.state().mix(MixId::Main).program, Some(cam1));

    // Removing Cam 2 marks Cue 2 as missing-target without crashing or mutating Program.
    apply(&mut engine, CoreCommand::RemoveInput { id: cam2 });
    let r = &engine.state().rundown;
    assert_eq!(engine.state().mix(MixId::Main).program, Some(cam1));
    assert_eq!(
        r.cue_health(cue_id(2)),
        Some(&CueHealthIssue::MissingInput { input_id: cam2 })
    );
    assert!(r.has_fault());

    // Manual GO rejects with InputNotFound, leaves Program untouched, does not advance past Cue 2.
    assert_rejected(
        &mut engine,
        CoreCommand::RundownGo,
        &CoreError::InputNotFound(cam2),
    );
    assert_eq!(engine.state().rundown.next_cue_id, Some(cue_id(2)));

    // Auto-Advance into broken Cue 2 halts into Held with InvalidTarget fault and preserves Program.
    let out = tick_ms(&mut engine, 500);
    assert!(has_event(
        &out,
        &StudioEventKind::RundownFaultRaised {
            cue_id: Some(cue_id(2)),
            fault: RundownFaultKind::InvalidTarget,
        }
    ));
    let r = &engine.state().rundown;
    assert_eq!(r.status, RundownStatus::Held);
    assert_eq!(r.active_cue_id, Some(cue_id(1)));
    assert_eq!(r.next_cue_id, Some(cue_id(2)));
    assert_eq!(engine.state().mix(MixId::Main).program, Some(cam1));

    // Skipping Cue 2 advances pointer to Cue 3; GO then succeeds and clears runtime fault.
    apply(&mut engine, CoreCommand::RundownSkip { cue_id: None });
    assert_eq!(engine.state().rundown.next_cue_id, Some(cue_id(3)));
    apply(&mut engine, CoreCommand::RundownGo);
    let r = &engine.state().rundown;
    assert_eq!(r.status, RundownStatus::Running);
    assert_eq!(r.active_cue_id, Some(cue_id(3)));
    assert_eq!(engine.state().mix(MixId::Main).program, Some(cam3));
    assert!(!r.has_fault());
}

#[test]
fn live_editing_active_cue_reordering_and_deleting_cues() {
    let mut engine = common::engine();
    let cam1 = add_color(&mut engine, 1, "Cam 1");
    let cam2 = add_color(&mut engine, 2, "Cam 2");

    let mut c1 = switch_cue(1, "Live Seg", cam1);
    c1.planned_duration_ms = 10_000;
    let c2 = switch_cue(2, "Next Seg", cam2);
    let c3 = marker_cue(3, "Final Seg", 5_000, CueAdvanceMode::Manual);
    for cue in [c1.clone(), c2, c3] {
        apply(
            &mut engine,
            CoreCommand::RundownAddCue {
                cue,
                insert_at: None,
            },
        );
    }

    apply(&mut engine, CoreCommand::RundownGo);
    tick_ms(&mut engine, 6_000);
    assert_eq!(engine.state().rundown.cue_elapsed_ms, 6_000);
    assert_eq!(engine.state().rundown.cue_remaining_ms, Some(4_000));

    // Shorten active cue planned duration to 5_000ms -> recalculates overrun without resetting elapsed!
    let mut edited = c1;
    edited.planned_duration_ms = 5_000;
    apply(&mut engine, CoreCommand::RundownUpdateCue { cue: edited });
    let r = &engine.state().rundown;
    assert_eq!(r.cue_elapsed_ms, 6_000);
    assert_eq!(r.cue_remaining_ms, Some(-1_000));
    assert_eq!(r.show_variance_ms, 1_000);

    // Reorder Cue 3 ahead of Cue 2: active and next IDs remain valid.
    apply(
        &mut engine,
        CoreCommand::RundownReorderCue {
            cue_id: cue_id(3),
            new_index: 1,
        },
    );
    assert_eq!(engine.state().rundown.active_cue_id, Some(cue_id(1)));
    assert_eq!(engine.state().rundown.next_cue_id, Some(cue_id(2)));

    // Move Cue 2 back to index 1, then delete armed next cue (Cue 2) -> advances pointer to Cue 3.
    apply(
        &mut engine,
        CoreCommand::RundownReorderCue {
            cue_id: cue_id(2),
            new_index: 1,
        },
    );
    apply(
        &mut engine,
        CoreCommand::RundownRemoveCue { cue_id: cue_id(2) },
    );
    assert_eq!(engine.state().rundown.next_cue_id, Some(cue_id(3)));

    // Deleting active cue (Cue 1) disarms cleanly to Idle without cutting Main Program!
    apply(
        &mut engine,
        CoreCommand::RundownRemoveCue { cue_id: cue_id(1) },
    );
    let r = &engine.state().rundown;
    assert_eq!(r.status, RundownStatus::Idle);
    assert_eq!(r.active_cue_id, None);
    assert_eq!(engine.state().mix(MixId::Main).program, Some(cam1));
}

#[test]
fn exact_cue_and_show_variance_math_with_early_late_and_untimed_cues() {
    let mut engine = common::engine();
    for cue in [
        marker_cue(1, "C1", 10_000, CueAdvanceMode::Manual),
        marker_cue(2, "C2", 10_000, CueAdvanceMode::Manual),
        marker_cue(3, "Untimed", 0, CueAdvanceMode::Manual),
        marker_cue(4, "C4", 5_000, CueAdvanceMode::Manual),
    ] {
        apply(
            &mut engine,
            CoreCommand::RundownAddCue {
                cue,
                insert_at: None,
            },
        );
    }

    // Cue 1: 10s planned, finishes at 8s -> -2000ms (2s ahead).
    apply(&mut engine, CoreCommand::RundownGo);
    tick_ms(&mut engine, 8_000);
    assert_eq!(engine.state().rundown.cue_remaining_ms, Some(2_000));
    assert_eq!(engine.state().rundown.show_variance_ms, 0);

    // Cue 2: 10s planned.
    apply(&mut engine, CoreCommand::RundownGo);
    assert_eq!(engine.state().rundown.show_variance_ms, -2_000);
    tick_ms(&mut engine, 3_000);
    assert_eq!(engine.state().rundown.cue_remaining_ms, Some(7_000));
    assert_eq!(engine.state().rundown.show_variance_ms, -2_000);
    // Overruns by 4s (total 14s) -> active overrun +4000ms => cumulative +2000ms.
    tick_ms(&mut engine, 11_000);
    assert_eq!(engine.state().rundown.cue_remaining_ms, Some(-4_000));
    assert_eq!(engine.state().rundown.show_variance_ms, 2_000);

    // Cue 3: untimed (0ms) -> contributes 0 variance while active and upon completion.
    apply(&mut engine, CoreCommand::RundownGo);
    tick_ms(&mut engine, 25_000);
    assert_eq!(engine.state().rundown.cue_remaining_ms, None);
    assert!(!engine.state().rundown.is_overtime());
    assert_eq!(engine.state().rundown.show_variance_ms, 2_000);

    // Cue 4: 5s planned, completes at 2s -> -3000ms delta -> -1000ms cumulative!
    apply(&mut engine, CoreCommand::RundownGo);
    assert_eq!(engine.state().rundown.show_variance_ms, 2_000);
    tick_ms(&mut engine, 2_000);
    assert_eq!(engine.state().rundown.show_elapsed_ms, 49_000);

    // Stop resets show elapsed and variance cleanly.
    apply(&mut engine, CoreCommand::RundownStop);
    assert_eq!(engine.state().rundown.show_elapsed_ms, 0);
    assert_eq!(engine.state().rundown.show_variance_ms, 0);
}

#[test]
fn preset_json_toml_round_trip_and_recovery_always_load_disarmed() {
    let mut engine = common::engine();
    let cam1 = add_color(&mut engine, 1, "Cam 1");
    let cam2 = add_color(&mut engine, 2, "Cam 2");

    apply(
        &mut engine,
        CoreCommand::RundownSetName {
            name: "Evening Broadcast".into(),
        },
    );
    apply(
        &mut engine,
        CoreCommand::RundownSetAutoAdvance { enabled: true },
    );
    let mut c1 = switch_cue(1, "Open", cam1);
    c1.planned_duration_ms = 1_000;
    c1.advance_mode = CueAdvanceMode::AutoOnDuration;
    let c2 = switch_cue(2, "Missing Later", cam2);
    for cue in [c1, c2] {
        apply(
            &mut engine,
            CoreCommand::RundownAddCue {
                cue,
                insert_at: None,
            },
        );
    }

    // Start live show and remove Cam 2 so preset also exercises missing-target persistence.
    apply(&mut engine, CoreCommand::RundownGo);
    tick_ms(&mut engine, 400);
    apply(&mut engine, CoreCommand::RemoveInput { id: cam2 });
    assert_eq!(engine.state().rundown.status, RundownStatus::Running);
    assert_eq!(engine.state().rundown.cue_elapsed_ms, 400);

    let preset = engine.export_preset("Broadcast", "Spec 16 rundown");
    for format in [PresetFormat::Json, PresetFormat::Toml] {
        let encoded = serialize_preset(&preset, format).expect("serialize preset");
        let parsed = deserialize_preset(&encoded, format).expect("deserialize preset");
        assert_eq!(parsed.rundown, preset.rundown);

        // LoadPreset loads disarmed and preserves missing-target cue health.
        let mut loaded = common::engine();
        apply(
            &mut loaded,
            CoreCommand::LoadPreset {
                preset: Box::new(parsed.clone()),
            },
        );
        let r = &loaded.state().rundown;
        assert_eq!(r.status, RundownStatus::Idle);
        assert_eq!(r.active_cue_id, None);
        assert_eq!(r.next_cue_id, None);
        assert_eq!(r.cue_elapsed_ms, 0);
        assert_eq!(r.show_elapsed_ms, 0);
        assert_eq!(r.fault, None);
        assert_eq!(
            r.cue_health(cue_id(2)),
            Some(&CueHealthIssue::MissingInput { input_id: cam2 })
        );
        // Even with auto_advance_enabled == true, ticking never fires GO while disarmed!
        tick_ms(&mut loaded, 60_000);
        assert_eq!(loaded.state().rundown.status, RundownStatus::Idle);
        assert_eq!(loaded.state().rundown.active_cue_id, None);

        // Crash recovery also loads completely disarmed.
        let mut recovered = common::engine();
        recovered
            .restore_recovery(parsed.clone())
            .expect("restore recovery");
        assert_eq!(recovered.state().rundown.status, RundownStatus::Idle);
        assert_eq!(recovered.state().rundown.active_cue_id, None);
        tick_ms(&mut recovered, 60_000);
        assert_eq!(recovered.state().rundown.status, RundownStatus::Idle);

        // Protected outputs still guard destructive replacement via LoadPreset / restore_recovery.
        apply(&mut recovered, CoreCommand::SetRecording { active: true });
        assert_rejected(
            &mut recovered,
            CoreCommand::LoadPreset {
                preset: Box::new(parsed.clone()),
            },
            &CoreError::ProtectedOutput,
        );
        assert_eq!(
            recovered.restore_recovery(parsed).unwrap_err(),
            CoreError::ProtectedOutput
        );
    }

    // Empty rundown definition is omitted from serialized default presets (v1 contract).
    let clean = common::engine();
    let clean_preset = clean.export_preset("Clean", "");
    let clean_json = serde_json::to_value(&clean_preset).unwrap();
    assert!(clean_json.get("rundown").is_none());
}

#[test]
fn explicit_playlist_cue_advances_at_item_boundary_in_simulation_and_decoder_reports() {
    for real in [false, true] {
        let mut e = sim_engine();
        let input = add(
            &mut e,
            id(4),
            "Show",
            InputSourceConfig::Playlist {
                items: vec![
                    PlaylistEntry::new("a.mp4", "A", 1000),
                    PlaylistEntry::new("b.mp4", "B", 3000),
                ],
                shuffle: false,
            },
        );
        let mut c = RundownCue::new(
            cue_id(1),
            "Play A",
            RundownCueAction::MediaPlayback {
                input_id: input,
                operation: RundownMediaOperation::Play,
                playlist_index: Some(0),
                cue_point_id: None,
            },
        );
        c.advance_mode = CueAdvanceMode::AutoOnMediaComplete;
        for cue in [c, marker_cue(2, "Next", 0, CueAdvanceMode::Manual)] {
            apply(
                &mut e,
                CoreCommand::RundownAddCue {
                    cue,
                    insert_at: None,
                },
            );
        }
        apply(&mut e, CoreCommand::RundownSetAutoAdvance { enabled: true });
        apply(&mut e, CoreCommand::RundownGo);
        if real {
            apply(
                &mut e,
                CoreCommand::ReportPlaylistPlayback {
                    id: input,
                    index: 1,
                    state: InputState::Running,
                    position_ms: 0,
                    duration_ms: 3000,
                },
            );
        } else {
            tick_ms(&mut e, 1000);
        }
        assert_eq!(
            e.state()
                .input_by_id(input)
                .unwrap()
                .playback
                .active_playlist_index,
            Some(1)
        );
        assert_eq!(e.state().rundown.active_cue_id, Some(cue_id(2)));
    }
}

#[test]
fn consecutive_cues_can_replay_the_same_playlist_entry() {
    for decoder_reports in [false, true] {
        let mut e = sim_engine();
        let input = add(
            &mut e,
            id(4),
            "Show",
            InputSourceConfig::Playlist {
                items: vec![
                    PlaylistEntry::new("a.mp4", "A", 1_000),
                    PlaylistEntry::new("b.mp4", "B", 3_000),
                ],
                shuffle: false,
            },
        );
        let cues = (1..=2).map(|n| {
            let mut cue = RundownCue::new(
                cue_id(n),
                format!("Play A ({n})"),
                RundownCueAction::MediaPlayback {
                    input_id: input,
                    operation: RundownMediaOperation::Restart,
                    playlist_index: Some(0),
                    cue_point_id: None,
                },
            );
            cue.advance_mode = CueAdvanceMode::AutoOnMediaComplete;
            cue
        });
        for cue in cues.chain([marker_cue(3, "Next", 0, CueAdvanceMode::Manual)]) {
            apply(
                &mut e,
                CoreCommand::RundownAddCue {
                    cue,
                    insert_at: None,
                },
            );
        }
        apply(&mut e, CoreCommand::RundownSetAutoAdvance { enabled: true });
        apply(&mut e, CoreCommand::RundownGo);

        for next_cue in [2, 3] {
            if decoder_reports {
                apply(
                    &mut e,
                    CoreCommand::ReportPlaylistPlayback {
                        id: input,
                        index: 1,
                        state: InputState::Running,
                        position_ms: 0,
                        duration_ms: 3_000,
                    },
                );
            } else {
                tick_ms(&mut e, 1_000);
            }
            let rundown = &e.state().rundown;
            assert_eq!(rundown.active_cue_id, Some(cue_id(next_cue)));
            assert_eq!(rundown.status, RundownStatus::Running);
            assert!(rundown.fault.is_none());
        }
    }
}
