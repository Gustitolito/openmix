//! Deterministic invariants of the voice-activity director (SPEC-19 §4.3).

mod common;

use common::{add_video, apply, id, reject};
use openmix_core::{
    AutoSwitchConfig, AutoSwitchMeterSample, AutoSwitchReason, AutoSwitchSpeakerRule,
    AutoSwitchStatus, CommandOutcome, CoreCommand, CoreError, InputId, ManualOverrideMode, MixId,
    StudioEngine, StudioEventKind, TransitionKind,
};

const STEP_US: u64 = 50_000;

type Build = fn(&Rig) -> CoreCommand;
type ConfigEdit = Box<dyn Fn(&mut AutoSwitchConfig)>;

struct Rig {
    engine: StudioEngine,
    cam1: InputId,
    cam2: InputId,
    wide: InputId,
    spare: InputId,
}

fn db_to_rms(db: f32) -> f32 {
    10_f32.powf(db / 20.0)
}

impl Rig {
    /// Two speakers (cam1/mic1, cam2/mic2), a wide shot and a spare camera;
    /// cam1 is live. The director is configured but not enabled.
    fn new(edit: impl FnOnce(&mut AutoSwitchConfig)) -> Self {
        let mut engine = common::engine();
        let cam1 = add_video(&mut engine, 1, "Cam 1");
        let cam2 = add_video(&mut engine, 2, "Cam 2");
        let wide = add_video(&mut engine, 3, "Wide");
        let spare = add_video(&mut engine, 4, "Spare");
        apply(
            &mut engine,
            CoreCommand::CutDirect {
                mix: MixId::Main,
                input: cam1,
            },
        );
        let mut config = AutoSwitchConfig {
            speakers: vec![
                AutoSwitchSpeakerRule::new(cam1, cam1),
                AutoSwitchSpeakerRule::new(cam2, cam2),
            ],
            wide_shot_input: Some(wide),
            silence_fallback_ms: 0,
            ..AutoSwitchConfig::default()
        };
        edit(&mut config);
        apply(&mut engine, CoreCommand::SetAutoSwitchConfig { config });
        Self {
            engine,
            cam1,
            cam2,
            wide,
            spare,
        }
    }

    fn enable(&mut self) {
        apply(
            &mut self.engine,
            CoreCommand::SetAutoSwitchEnabled { enabled: true },
        );
    }

    /// Steps in 50 ms slices with constant levels; returns every produced outcome.
    fn run(&mut self, levels: &[(InputId, f32)], ms: u64) -> Vec<CommandOutcome> {
        let samples: Vec<_> = levels
            .iter()
            .map(|(input_id, db)| AutoSwitchMeterSample {
                input_id: *input_id,
                pre_fader_rms: db_to_rms(*db),
                post_fader_rms: db_to_rms(*db),
            })
            .collect();
        (0..ms * 1000 / STEP_US)
            .filter_map(|_| self.engine.step_auto_switch(&samples, STEP_US))
            .collect()
    }

    fn program(&self) -> Option<InputId> {
        self.engine.state().mix(MixId::Main).program
    }

    fn status(&self) -> AutoSwitchStatus {
        self.engine.state().auto_switch.status
    }

    fn switches(&self) -> u64 {
        self.engine.state().auto_switch.switches_performed
    }

    fn speaking(&self, index: usize) -> bool {
        self.engine.auto_switch_runtime().speaker_levels[index].is_speaking
    }
}

fn switched(outcomes: &[CommandOutcome]) -> Vec<(InputId, AutoSwitchReason)> {
    outcomes
        .iter()
        .flat_map(|outcome| &outcome.events)
        .filter_map(|event| match event.kind {
            StudioEventKind::AutoSwitchSwitched {
                target_input,
                reason,
                ..
            } => Some((target_input, reason)),
            _ => None,
        })
        .collect()
}

#[test]
fn hysteresis_prevents_chatter_near_the_threshold() {
    let mut rig = Rig::new(|_| {});
    rig.enable();
    let cam1 = rig.cam1;
    rig.run(&[(cam1, -33.0)], 200);
    assert!(!rig.speaking(0), "below the activation threshold");
    rig.run(&[(cam1, -31.0)], 100);
    assert!(rig.speaking(0));
    // Inside the 6 dB release band the gate stays closed-to-silence: still speaking.
    for db in [-35.0, -32.5, -37.0, -31.5] {
        rig.run(&[(cam1, db)], 100);
        assert!(rig.speaking(0), "{db} dB is above the release level");
    }
    rig.run(&[(cam1, -39.0)], 100);
    assert!(!rig.speaking(0), "-39 dB is below threshold - hysteresis");
    // Re-activation needs the full activation level again.
    rig.run(&[(cam1, -35.0)], 100);
    assert!(!rig.speaking(0));
    assert_eq!(rig.switches(), 0);
}

#[test]
fn mic_bleed_below_the_dominance_margin_never_steals_the_shot() {
    let mut rig = Rig::new(|_| {});
    rig.enable();
    let (cam1, cam2) = (rig.cam1, rig.cam2);
    // Mic 2 hears Mic 1 at -10 dB relative level: both gate open, 10 dB apart.
    let out = rig.run(&[(cam1, -20.0), (cam2, -30.0)], 10_000);
    assert_eq!(switched(&out).len(), 0);
    assert_eq!(rig.program(), Some(cam1));
    // Quieter speaker 1 is still not displaced by a 3 dB louder neighbour.
    let out = rig.run(&[(cam1, -22.0), (cam2, -20.0)], 5_000);
    assert!(
        !switched(&out)
            .iter()
            .any(|(_, r)| *r == AutoSwitchReason::SingleSpeaker)
    );
    assert_eq!(
        rig.program(),
        Some(rig.wide),
        "comparable level is cross-talk"
    );
}

#[test]
fn transient_cough_shorter_than_attack_hold_never_switches() {
    let mut rig = Rig::new(|_| {});
    rig.enable();
    let (cam1, cam2) = (rig.cam1, rig.cam2);
    rig.run(&[(cam1, -20.0)], 3_000);
    let out = rig.run(&[(cam2, -20.0)], 300);
    assert_eq!(switched(&out).len(), 0);
    let out = rig.run(&[], 3_000);
    assert_eq!(switched(&out).len(), 0, "silence fallback is disabled");
    assert_eq!(rig.program(), Some(cam1));
    assert_eq!(rig.switches(), 0);
    // A sustained utterance does switch.
    let out = rig.run(&[(cam2, -20.0)], 500);
    assert_eq!(switched(&out), [(cam2, AutoSwitchReason::SingleSpeaker)]);
    assert_eq!(rig.program(), Some(cam2));
    assert_eq!(rig.switches(), 1);
}

#[test]
fn min_shot_duration_prevents_ping_pong_cutting() {
    let mut rig = Rig::new(|_| {});
    rig.enable();
    let (cam1, cam2) = (rig.cam1, rig.cam2);
    let out = rig.run(&[(cam2, -20.0)], 2_000);
    assert_eq!(switched(&out).len(), 0, "shot is younger than 2.5 s");
    assert_eq!(rig.program(), Some(cam1));
    let out = rig.run(&[(cam2, -20.0)], 700);
    assert_eq!(switched(&out), [(cam2, AutoSwitchReason::SingleSpeaker)]);
    // The other speaker immediately talks: held back until the new shot matures.
    let out = rig.run(&[(cam1, -20.0)], 2_000);
    assert_eq!(switched(&out).len(), 0);
    let out = rig.run(&[(cam1, -20.0)], 700);
    assert_eq!(switched(&out), [(cam1, AutoSwitchReason::SingleSpeaker)]);
}

#[test]
fn simultaneous_speakers_cut_to_the_wide_shot() {
    let mut rig = Rig::new(|_| {});
    rig.enable();
    let (cam1, cam2, wide) = (rig.cam1, rig.cam2, rig.wide);
    rig.run(&[(cam1, -20.0)], 3_000);
    let out = rig.run(&[(cam1, -20.0), (cam2, -21.0)], 500);
    assert_eq!(switched(&out).len(), 0, "window is 600 ms");
    let out = rig.run(&[(cam1, -20.0), (cam2, -21.0)], 200);
    assert_eq!(switched(&out), [(wide, AutoSwitchReason::MultiSpeakerWide)]);
    assert_eq!(rig.program(), Some(wide));
    assert_eq!(
        rig.engine.state().auto_switch.last_switch_reason,
        Some(AutoSwitchReason::MultiSpeakerWide)
    );
}

#[test]
fn extended_silence_falls_back_to_the_silence_camera_or_the_wide_shot() {
    let mut rig = Rig::new(|c| c.silence_fallback_ms = 4_000);
    rig.enable();
    let (cam1, wide) = (rig.cam1, rig.wide);
    rig.run(&[(cam1, -20.0)], 3_000);
    let out = rig.run(&[], 3_900);
    assert_eq!(switched(&out).len(), 0);
    let out = rig.run(&[], 200);
    assert_eq!(switched(&out), [(wide, AutoSwitchReason::SilenceFallback)]);

    let spare_cfg = |c: &mut AutoSwitchConfig| {
        c.silence_fallback_ms = 4_000;
    };
    let mut rig = Rig::new(spare_cfg);
    let spare = rig.spare;
    let mut config = rig.engine.state().auto_switch.config.clone();
    config.silence_fallback_input = Some(spare);
    config.enabled = true;
    apply(&mut rig.engine, CoreCommand::SetAutoSwitchConfig { config });
    rig.run(&[(rig.cam1, -20.0)], 3_000);
    let out = rig.run(&[], 4_100);
    assert_eq!(switched(&out), [(spare, AutoSwitchReason::SilenceFallback)]);
}

#[test]
fn max_shot_duration_varies_a_long_single_speaker_shot() {
    let mut rig = Rig::new(|c| c.max_shot_duration_ms = 6_000);
    rig.enable();
    let (cam1, wide) = (rig.cam1, rig.wide);
    let out = rig.run(&[(cam1, -20.0)], 6_100);
    assert_eq!(switched(&out), [(wide, AutoSwitchReason::MaxShotVariety)]);
}

#[test]
fn muted_mic_never_triggers_a_switch_even_pre_fader() {
    let mut rig = Rig::new(|_| {});
    rig.enable();
    let cam2 = rig.cam2;
    apply(
        &mut rig.engine,
        CoreCommand::SetInputMute {
            id: cam2,
            muted: true,
        },
    );
    let out = rig.run(&[(cam2, -10.0)], 6_000);
    assert_eq!(switched(&out).len(), 0);
    assert!(!rig.speaking(1));
    apply(
        &mut rig.engine,
        CoreCommand::SetInputMute {
            id: cam2,
            muted: false,
        },
    );
    let out = rig.run(&[(cam2, -10.0)], 600);
    assert_eq!(switched(&out), [(cam2, AutoSwitchReason::SingleSpeaker)]);

    let mut rig = Rig::new(|c| c.respect_input_mute = false);
    rig.enable();
    let cam2 = rig.cam2;
    apply(
        &mut rig.engine,
        CoreCommand::SetInputMute {
            id: cam2,
            muted: true,
        },
    );
    let out = rig.run(&[(cam2, -10.0)], 3_000);
    assert_eq!(switched(&out), [(cam2, AutoSwitchReason::SingleSpeaker)]);
}

#[test]
fn post_fader_mode_reads_the_post_fader_meter() {
    let mut rig = Rig::new(|c| c.use_post_fader_meters = true);
    rig.enable();
    let cam2 = rig.cam2;
    let loud_pre = [AutoSwitchMeterSample {
        input_id: cam2,
        pre_fader_rms: db_to_rms(-10.0),
        post_fader_rms: 0.0,
    }];
    for _ in 0..80 {
        assert!(rig.engine.step_auto_switch(&loud_pre, STEP_US).is_none());
    }
    assert!(!rig.speaking(1));
}

fn manual_hold_rig(mode: ManualOverrideMode) -> Rig {
    let mut rig = Rig::new(|c| c.manual_override_mode = mode);
    rig.enable();
    rig.run(&[(rig.cam1, -20.0)], 3_000);
    assert_eq!(rig.status(), AutoSwitchStatus::Active);
    rig
}

#[test]
fn manual_cut_pauses_without_fight_back_and_resumes_after_the_hold() {
    let mut rig = manual_hold_rig(ManualOverrideMode::PauseForDuration);
    let (cam1, cam2) = (rig.cam1, rig.cam2);
    let out = apply(
        &mut rig.engine,
        CoreCommand::CutDirect {
            mix: MixId::Main,
            input: cam2,
        },
    );
    assert!(
        out.events
            .iter()
            .any(|e| e.kind == StudioEventKind::AutoSwitchUpdated)
    );
    assert_eq!(rig.status(), AutoSwitchStatus::ManualOverrideHold);
    // The loud cam 1 speaker cannot pull the shot back during the 8 s hold.
    let out = rig.run(&[(cam1, -15.0)], 7_000);
    assert_eq!(switched(&out).len(), 0);
    assert_eq!(rig.program(), Some(cam2));
    assert!(rig.engine.auto_switch_runtime().override_remaining_ms <= 1_000);
    let out = rig.run(&[(cam1, -15.0)], 2_000);
    assert_eq!(switched(&out), [(cam1, AutoSwitchReason::SingleSpeaker)]);
    assert_eq!(rig.status(), AutoSwitchStatus::Active);
}

#[test]
fn every_covered_switching_command_activates_the_override() {
    use CoreCommand as C;
    let mix = MixId::Main;
    let commands: [(&str, Build); 9] = [
        ("Cut", |_| C::Cut { mix: MixId::Main }),
        ("CutDirect", |r| C::CutDirect {
            mix: MixId::Main,
            input: r.cam2,
        }),
        ("StartTransition", |r| C::StartTransition {
            mix: MixId::Main,
            kind: TransitionKind::Fade,
            duration_ms: Some(500),
            target_input: Some(r.cam2),
        }),
        ("QuickPlay", |r| C::QuickPlay {
            mix: MixId::Main,
            input: r.cam2,
        }),
        ("SetTBar", |_| C::SetTBar {
            mix: MixId::Main,
            position: 0.4,
        }),
        ("ToggleFadeToBlack", |_| C::ToggleFadeToBlack),
        ("SetFadeToBlack", |_| C::SetFadeToBlack {
            active: true,
            duration_ms: None,
        }),
        ("RundownGo", |_| C::RundownGo),
        ("TriggerTransitionSlot", |r| C::TriggerTransitionSlot {
            mix: MixId::Main,
            transition_slot: openmix_core::TransitionSlotIndex::from_number(1).unwrap(),
            target_input: Some(r.cam2),
        }),
    ];
    for (name, build) in commands {
        let mut rig = manual_hold_rig(ManualOverrideMode::PauseForDuration);
        if name == "Cut" || name == "SetTBar" || name == "RundownGo" {
            apply(
                &mut rig.engine,
                C::SetPreview {
                    mix,
                    input: rig.cam2,
                },
            );
        }
        if name == "RundownGo" {
            let cue = openmix_core::RundownCue::new(
                openmix_core::CueId(uuid::Uuid::from_u128(77)),
                "go",
                openmix_core::RundownCueAction::SwitchProgram {
                    input_id: rig.cam2,
                    playlist_index: None,
                    cue_point_id: None,
                    overlay_action: None,
                },
            );
            apply(
                &mut rig.engine,
                C::RundownAddCue {
                    cue,
                    insert_at: None,
                },
            );
        }
        let cmd = build(&rig);
        rig.engine
            .apply(cmd)
            .unwrap_or_else(|err| panic!("{name} failed: {err}"));
        assert_ne!(rig.status(), AutoSwitchStatus::Active, "{name}");
        assert!(
            rig.engine.auto_switch_runtime().override_remaining_ms > 0,
            "{name}"
        );
    }
}

#[test]
fn rejected_and_foreign_mix_commands_never_trigger_the_override() {
    let mut rig = manual_hold_rig(ManualOverrideMode::PauseForDuration);
    // An unknown input is rejected with no state change at all.
    assert!(matches!(
        reject(
            &mut rig.engine,
            CoreCommand::CutDirect {
                mix: MixId::Main,
                input: id(999),
            }
        ),
        CoreError::InputNotFound(_)
    ));
    assert!(rig.engine.apply(CoreCommand::RundownGo).is_err());
    assert_eq!(rig.status(), AutoSwitchStatus::Active);
    // A command on another mix does not concern the configured one.
    apply(
        &mut rig.engine,
        CoreCommand::CutDirect {
            mix: MixId::Mix2,
            input: rig.cam2,
        },
    );
    assert_eq!(rig.status(), AutoSwitchStatus::Active);
    // SetFadeToBlack that changes nothing is not an operator switch either.
    apply(
        &mut rig.engine,
        CoreCommand::SetFadeToBlack {
            active: false,
            duration_ms: None,
        },
    );
    assert_eq!(rig.status(), AutoSwitchStatus::Active);
}

#[test]
fn disarm_mode_disables_the_director_until_rearmed() {
    let mut rig = manual_hold_rig(ManualOverrideMode::Disarm);
    let cam2 = rig.cam2;
    apply(
        &mut rig.engine,
        CoreCommand::CutDirect {
            mix: MixId::Main,
            input: cam2,
        },
    );
    assert_eq!(rig.status(), AutoSwitchStatus::Disabled);
    assert!(!rig.engine.state().auto_switch.config.enabled);
    let out = rig.run(&[(rig.cam1, -15.0)], 5_000);
    assert_eq!(out.len(), 0);
    assert_eq!(rig.program(), Some(cam2));
}

#[test]
fn hold_until_next_speaker_waits_for_a_different_dominant_speaker() {
    let mut rig = manual_hold_rig(ManualOverrideMode::HoldUntilNextSpeaker);
    let (cam1, cam2) = (rig.cam1, rig.cam2);
    apply(
        &mut rig.engine,
        CoreCommand::CutDirect {
            mix: MixId::Main,
            input: cam2,
        },
    );
    assert_eq!(rig.status(), AutoSwitchStatus::ManualOverrideHold);
    assert_eq!(rig.engine.auto_switch_runtime().override_remaining_ms, 0);
    // Silence and the operator's own speaker never wake the director.
    let out = rig.run(&[], 10_000);
    assert_eq!(out.len(), 0);
    let out = rig.run(&[(cam2, -20.0)], 10_000);
    assert_eq!(out.len(), 0);
    // The different speaker must hold dominance for the attack-hold first.
    let out = rig.run(&[(cam1, -20.0)], 300);
    assert_eq!(switched(&out).len(), 0);
    let out = rig.run(&[(cam1, -20.0)], 200);
    assert_eq!(switched(&out), [(cam1, AutoSwitchReason::SingleSpeaker)]);
    assert_eq!(rig.status(), AutoSwitchStatus::Active);
}

#[test]
fn clear_override_resumes_immediately() {
    let mut rig = manual_hold_rig(ManualOverrideMode::PauseForDuration);
    let (cam1, cam2) = (rig.cam1, rig.cam2);
    apply(
        &mut rig.engine,
        CoreCommand::CutDirect {
            mix: MixId::Main,
            input: cam2,
        },
    );
    rig.run(&[(cam1, -15.0)], 1_000);
    assert_eq!(rig.status(), AutoSwitchStatus::ManualOverrideHold);
    let out = apply(&mut rig.engine, CoreCommand::ClearAutoSwitchOverride);
    assert!(
        out.events
            .iter()
            .any(|e| e.kind == StudioEventKind::AutoSwitchUpdated)
    );
    assert_eq!(rig.status(), AutoSwitchStatus::Active);
    let revision = rig.engine.revision();
    let noop = rig
        .engine
        .apply(CoreCommand::ClearAutoSwitchOverride)
        .unwrap();
    assert_eq!(noop.events.len(), 0);
    assert_eq!(
        rig.engine.revision(),
        revision,
        "clearing nothing is a no-op"
    );
    let out = rig.run(&[(cam1, -15.0)], 2_500);
    assert_eq!(switched(&out), [(cam1, AutoSwitchReason::SingleSpeaker)]);
}

#[test]
fn guards_pause_during_ftb_and_transitions() {
    let mut rig = manual_hold_rig(ManualOverrideMode::PauseForDuration);
    let (cam1, cam2) = (rig.cam1, rig.cam2);
    apply(&mut rig.engine, CoreCommand::ToggleFadeToBlack);
    assert_eq!(rig.status(), AutoSwitchStatus::ManualOverrideHold);
    rig.run(&[(cam2, -15.0)], 100);
    assert_eq!(rig.status(), AutoSwitchStatus::PausedByFtb);
    rig.engine.tick(std::time::Duration::from_secs(2));
    apply(&mut rig.engine, CoreCommand::ToggleFadeToBlack);
    rig.engine.tick(std::time::Duration::from_secs(2));
    rig.run(&[(cam1, -15.0)], 100);
    assert_eq!(rig.status(), AutoSwitchStatus::ManualOverrideHold);

    let mut rig = Rig::new(|c| c.pause_during_ftb = false);
    rig.enable();
    rig.run(&[(rig.cam1, -20.0)], 3_000);
    apply(&mut rig.engine, CoreCommand::ToggleFadeToBlack);
    assert_eq!(rig.status(), AutoSwitchStatus::ManualOverrideHold);

    let mut rig = manual_hold_rig(ManualOverrideMode::HoldUntilNextSpeaker);
    let cam2 = rig.cam2;
    apply(
        &mut rig.engine,
        CoreCommand::StartTransition {
            mix: MixId::Main,
            kind: TransitionKind::Fade,
            duration_ms: Some(1_000),
            target_input: Some(cam2),
        },
    );
    rig.run(&[], 100);
    assert_eq!(rig.status(), AutoSwitchStatus::PausedByTransition);
    rig.engine.tick(std::time::Duration::from_millis(1_100));
    rig.run(&[], 100);
    assert_eq!(rig.status(), AutoSwitchStatus::ManualOverrideHold);
}

#[test]
fn auto_transitions_use_the_configured_kind_and_duration() {
    let mut rig = Rig::new(|c| {
        c.transition_kind = TransitionKind::Fade;
        c.transition_duration_ms = 400;
    });
    rig.enable();
    let (cam1, cam2) = (rig.cam1, rig.cam2);
    rig.run(&[(cam1, -20.0)], 3_000);
    let out = rig.run(&[(cam2, -20.0)], 700);
    assert_eq!(switched(&out), [(cam2, AutoSwitchReason::SingleSpeaker)]);
    assert!(out.iter().flat_map(|o| &o.events).any(|e| matches!(
        e.kind,
        StudioEventKind::TransitionStarted {
            kind: TransitionKind::Fade,
            duration_ms: 400,
            ..
        }
    )));
    assert_eq!(rig.status(), AutoSwitchStatus::PausedByTransition);
    assert_eq!(rig.program(), Some(cam1));
    apply(&mut rig.engine, CoreCommand::MarkPresetSaved);
    assert!(!rig.engine.state().preset_dirty);
    rig.engine.tick(std::time::Duration::from_millis(500));
    assert_eq!(rig.program(), Some(cam2));
    assert!(
        !rig.engine.state().preset_dirty,
        "timed auto-switch transition completion must not mark preset_dirty"
    );
}

#[test]
fn steady_state_meter_ticks_never_bump_the_revision() {
    let mut rig = Rig::new(|_| {});
    // Disabled: zero churn.
    let revision = rig.engine.revision();
    assert_eq!(rig.run(&[(rig.cam1, -20.0)], 2_000).len(), 0);
    assert_eq!(rig.engine.revision(), revision);
    rig.enable();
    // The first speech arms -> active (one legitimate status change).
    let out = rig.run(&[(rig.cam1, -20.0)], 100);
    assert_ne!(out.len(), 0);
    let revision = rig.engine.revision();
    let levels = [(rig.cam1, -20.0), (rig.cam2, -50.0)];
    assert_eq!(rig.run(&levels, 20_000).len(), 0);
    assert_eq!(rig.engine.revision(), revision);
    assert!(rig.engine.auto_switch_runtime().speaker_levels[0].is_dominant);
    assert!(rig.engine.auto_switch_runtime().speaker_levels[0].effective_db > -21.0);
}

#[test]
fn auto_switches_are_not_edits_dirty_marks_or_history() {
    let mut rig = Rig::new(|_| {});
    rig.enable();
    apply(&mut rig.engine, CoreCommand::MarkPresetSaved);
    let depth = rig.engine.state().history.undo_depth;
    rig.run(&[(rig.cam1, -20.0)], 3_000);
    rig.run(&[(rig.cam2, -20.0)], 700);
    assert_eq!(rig.switches(), 1);
    assert!(!rig.engine.state().preset_dirty);
    assert_eq!(rig.engine.state().history.undo_depth, depth);
    // And it must not have been treated as an operator action.
    assert_ne!(rig.status(), AutoSwitchStatus::ManualOverrideHold);
}

#[test]
fn removing_a_referenced_input_prunes_rules_and_undo_restores_them() {
    let mut rig = Rig::new(|c| {
        c.silence_fallback_input = Some(id(2));
    });
    rig.enable();
    let before = rig.engine.state().auto_switch.config.clone();
    assert_eq!(before.speakers.len(), 2);
    apply(&mut rig.engine, CoreCommand::RemoveInput { id: rig.cam2 });
    let config = &rig.engine.state().auto_switch.config;
    assert_eq!(config.speakers.len(), 1);
    assert_eq!(config.speakers[0].camera_input, rig.cam1);
    assert_eq!(config.silence_fallback_input, None);
    assert_eq!(config.wide_shot_input, Some(rig.wide));
    assert!(config.enabled);
    apply(&mut rig.engine, CoreCommand::RemoveInput { id: rig.wide });
    assert_eq!(rig.engine.state().auto_switch.config.wide_shot_input, None);
    // The surviving rule keeps tracking; nothing panics on stale telemetry.
    rig.run(&[(rig.cam1, -20.0)], 500);
    apply(&mut rig.engine, CoreCommand::Undo);
    apply(&mut rig.engine, CoreCommand::Undo);
    assert_eq!(rig.engine.state().auto_switch.config, before);
    apply(&mut rig.engine, CoreCommand::Redo);
    assert_eq!(
        rig.engine.state().auto_switch.config.wide_shot_input,
        Some(rig.wide)
    );
}

#[test]
fn config_commands_validate_and_support_undo_redo() {
    let mut rig = Rig::new(|_| {});
    let base = rig.engine.state().auto_switch.config.clone();
    let invalid: Vec<ConfigEdit> = vec![
        Box::new(|c| c.activation_threshold_db = -2.0),
        Box::new(|c| c.activation_threshold_db = f32::NAN),
        Box::new(|c| c.release_hysteresis_db = 30.0),
        Box::new(|c| c.attack_hold_ms = 10),
        Box::new(|c| c.min_shot_duration_ms = 100),
        Box::new(|c| c.manual_override_hold_ms = 100),
        Box::new(|c| c.multi_speaker_window_ms = 10),
        Box::new(|c| c.transition_duration_ms = 9_000),
        Box::new(|c| {
            c.transition_kind = TransitionKind::Fade;
            c.transition_duration_ms = 10;
        }),
        Box::new(|c| c.transition_kind = TransitionKind::Stinger1),
        Box::new(|c| c.wide_shot_input = Some(id(999))),
        Box::new(|c| c.speakers[0].weight_db = 40.0),
        Box::new(|c| c.speakers[0].priority = 101),
        Box::new(|c| c.speakers[0].threshold_override_db = Some(0.0)),
        Box::new(|c| c.speakers[0].label = "x".repeat(65)),
        Box::new(|c| c.speakers.push(c.speakers[0].clone())),
        Box::new(|c| {
            c.speakers = (0..17)
                .map(|_| AutoSwitchSpeakerRule::new(id(1), id(1)))
                .collect();
        }),
    ];
    for edit in invalid {
        let mut config = base.clone();
        edit(&mut config);
        let before = rig.engine.revision();
        assert!(
            rig.engine
                .apply(CoreCommand::SetAutoSwitchConfig { config })
                .is_err()
        );
        assert_eq!(rig.engine.revision(), before);
    }
    let mut config = base.clone();
    config.speakers[1].threshold_override_db = Some(-40.0);
    config.dominance_margin_db = 8.0;
    apply(
        &mut rig.engine,
        CoreCommand::SetAutoSwitchConfig {
            config: config.clone(),
        },
    );
    assert_eq!(rig.engine.state().auto_switch.config, config);
    assert!(rig.engine.state().history.can_undo);
    let out = apply(&mut rig.engine, CoreCommand::Undo);
    assert!(
        out.events
            .iter()
            .any(|e| e.kind == StudioEventKind::AutoSwitchUpdated)
    );
    assert_eq!(rig.engine.state().auto_switch.config, base);
    apply(&mut rig.engine, CoreCommand::Redo);
    assert_eq!(rig.engine.state().auto_switch.config, config);
    apply(
        &mut rig.engine,
        CoreCommand::SetAutoSwitchEnabled { enabled: true },
    );
    assert_eq!(rig.status(), AutoSwitchStatus::Armed);
    apply(&mut rig.engine, CoreCommand::Undo);
    assert_eq!(rig.status(), AutoSwitchStatus::Disabled);
}

#[test]
fn undo_never_rearms_a_director_disarmed_by_a_manual_switch() {
    let mut rig = Rig::new(|c| c.manual_override_mode = ManualOverrideMode::Disarm);
    rig.enable();
    let live = rig.engine.state().auto_switch.config.clone();
    apply(
        &mut rig.engine,
        CoreCommand::SetAutoSwitchConfig {
            config: AutoSwitchConfig {
                dominance_margin_db: 6.0,
                enabled: true,
                ..live
            },
        },
    );
    apply(
        &mut rig.engine,
        CoreCommand::CutDirect {
            mix: MixId::Main,
            input: rig.cam2,
        },
    );
    assert!(!rig.engine.state().auto_switch.config.enabled);
    apply(&mut rig.engine, CoreCommand::Undo);
    assert!(!rig.engine.state().auto_switch.config.enabled);
    assert_eq!(
        rig.engine.state().auto_switch.config.dominance_margin_db,
        4.0
    );
}

#[test]
fn loading_a_preset_or_resetting_clears_the_runtime() {
    let mut rig = Rig::new(|_| {});
    rig.enable();
    rig.run(&[(rig.cam1, -20.0)], 3_000);
    rig.run(&[(rig.cam2, -20.0)], 700);
    assert_eq!(rig.switches(), 1);
    let preset = rig.engine.export_preset("p", "");
    assert!(preset.auto_switch.enabled);
    apply(&mut rig.engine, CoreCommand::ResetStudio);
    let auto = &rig.engine.state().auto_switch;
    assert_eq!(auto.config, AutoSwitchConfig::default());
    assert_eq!(
        (auto.status, auto.switches_performed),
        (AutoSwitchStatus::Disabled, 0)
    );
    assert_eq!(rig.engine.auto_switch_runtime().speaker_levels.len(), 0);
    // A preset armed at save time loads armed (recovery sanitizes this elsewhere).
    apply(
        &mut rig.engine,
        CoreCommand::LoadPreset {
            preset: Box::new(preset),
        },
    );
    assert_eq!(rig.status(), AutoSwitchStatus::Armed);
}

#[test]
fn live_config_edit_preserves_override_countdown_and_active_state() {
    let mut rig = manual_hold_rig(ManualOverrideMode::PauseForDuration);
    let (cam1, cam2) = (rig.cam1, rig.cam2);
    apply(
        &mut rig.engine,
        CoreCommand::CutDirect {
            mix: MixId::Main,
            input: cam2,
        },
    );
    assert_eq!(rig.status(), AutoSwitchStatus::ManualOverrideHold);
    rig.run(&[(cam1, -15.0)], 1_000);
    let remaining_before = rig.engine.auto_switch_runtime().override_remaining_ms;
    assert_eq!(remaining_before, 7_000);

    // Live weight tweak must NOT wipe override_remaining_ms or cancel override.
    let mut cfg = rig.engine.state().auto_switch.config.clone();
    cfg.speakers[0].weight_db = 2.0;
    apply(
        &mut rig.engine,
        CoreCommand::SetAutoSwitchConfig { config: cfg },
    );
    assert_eq!(rig.status(), AutoSwitchStatus::ManualOverrideHold);
    assert_eq!(
        rig.engine.auto_switch_runtime().override_remaining_ms,
        remaining_before
    );

    // Must still remain held for another 6_500 ms (500 ms left), then expire cleanly.
    rig.run(&[(cam1, -15.0)], 6_500);
    assert_eq!(rig.status(), AutoSwitchStatus::ManualOverrideHold);
    assert_eq!(rig.program(), Some(cam2));
    rig.run(&[(cam1, -15.0)], 600);
    assert_eq!(rig.status(), AutoSwitchStatus::Active);
}

#[test]
fn ftb_freezes_override_countdown_and_duration_only_ftb_does_not_override() {
    let mut rig = Rig::new(|c| {
        c.manual_override_mode = ManualOverrideMode::PauseForDuration;
        c.manual_override_hold_ms = 2_000;
    });
    rig.enable();
    let (cam1, cam2) = (rig.cam1, rig.cam2);
    rig.run(&[(cam1, -20.0)], 500);
    assert_eq!(rig.status(), AutoSwitchStatus::Active);

    // Duration-only SetFadeToBlack while FTB remains inactive must NOT trigger override.
    apply(
        &mut rig.engine,
        CoreCommand::SetFadeToBlack {
            active: false,
            duration_ms: Some(750),
        },
    );
    assert_eq!(rig.status(), AutoSwitchStatus::Active);

    // Real manual cut enters PauseForDuration (2000 ms), then FTB freezes the timer.
    apply(
        &mut rig.engine,
        CoreCommand::CutDirect {
            mix: MixId::Main,
            input: cam2,
        },
    );
    assert_eq!(rig.status(), AutoSwitchStatus::ManualOverrideHold);
    rig.run(&[(cam1, -15.0)], 500);
    assert_eq!(
        rig.engine.auto_switch_runtime().override_remaining_ms,
        1_500
    );

    apply(
        &mut rig.engine,
        CoreCommand::SetFadeToBlack {
            active: true,
            duration_ms: Some(0),
        },
    );
    // Re-engaging FTB is also a manual switch, refreshing hold to 2_000 ms, then FTB freezes it.
    rig.run(&[(cam1, -15.0)], 5_000);
    assert_eq!(rig.status(), AutoSwitchStatus::PausedByFtb);
    assert_eq!(
        rig.engine.auto_switch_runtime().override_remaining_ms,
        2_000
    );
}

#[test]
fn non_finite_rms_is_silent_and_max_shot_respects_min_shot_and_input_removal_clears_active() {
    assert_eq!(openmix_core::auto_switch::rms_to_db(f32::INFINITY), -120.0);
    assert_eq!(
        openmix_core::auto_switch::rms_to_db(f32::NEG_INFINITY),
        -120.0
    );
    assert_eq!(openmix_core::auto_switch::rms_to_db(f32::NAN), -120.0);

    let mut rig = Rig::new(|c| {
        c.min_shot_duration_ms = 3_000;
        c.max_shot_duration_ms = 1_000; // shorter than min_shot_duration_ms
    });
    rig.enable();
    let (cam1, cam2, wide) = (rig.cam1, rig.cam2, rig.wide);

    // MaxShotVariety must wait for min_shot_duration_ms (3000 ms), not cut at 1000 ms.
    let early = rig.run(&[(cam1, -20.0)], 2_000);
    assert_eq!(switched(&early), []);
    let late = rig.run(&[(cam1, -20.0)], 1_200);
    assert_eq!(switched(&late), [(wide, AutoSwitchReason::MaxShotVariety)]);

    // +Inf sample on cam2 must NOT trigger a switch.
    let inf_samples = [openmix_core::AutoSwitchMeterSample {
        input_id: cam2,
        pre_fader_rms: f32::INFINITY,
        post_fader_rms: f32::INFINITY,
    }];
    for _ in 0..40 {
        let _ = rig.engine.step_auto_switch(&inf_samples, 100_000);
    }
    assert_eq!(rig.program(), Some(wide));

    // Removing an unreferenced program input clears runtime.active_camera immediately.
    let extra = add_video(&mut rig.engine, 5, "Extra");
    apply(
        &mut rig.engine,
        CoreCommand::CutDirect {
            mix: MixId::Main,
            input: extra,
        },
    );
    assert_eq!(rig.engine.auto_switch_runtime().active_camera, Some(extra));
    apply(&mut rig.engine, CoreCommand::RemoveInput { id: extra });
    assert_eq!(rig.engine.auto_switch_runtime().active_camera, None);
}

#[test]
fn temporary_manual_override_cut_and_fade_do_not_dirty_preset_while_disarm_does() {
    for mode in [
        ManualOverrideMode::PauseForDuration,
        ManualOverrideMode::HoldUntilNextSpeaker,
    ] {
        let mut rig = manual_hold_rig(mode);
        let (cam2, wide) = (rig.cam2, rig.wide);
        apply(
            &mut rig.engine,
            CoreCommand::SetPreview {
                mix: MixId::Main,
                input: wide,
            },
        );
        apply(&mut rig.engine, CoreCommand::MarkPresetSaved);
        assert!(!rig.engine.state().preset_dirty);

        // Instant manual override Cut must hold without marking preset_dirty.
        apply(&mut rig.engine, CoreCommand::Cut { mix: MixId::Main });
        assert_eq!(rig.program(), Some(wide));
        assert_eq!(rig.status(), AutoSwitchStatus::ManualOverrideHold);
        assert!(
            !rig.engine.state().preset_dirty,
            "temporary manual Cut override in {mode:?} must not dirty preset"
        );

        // Timed manual override Fade completion must also keep preset clean.
        apply(
            &mut rig.engine,
            CoreCommand::StartTransition {
                mix: MixId::Main,
                kind: TransitionKind::Fade,
                duration_ms: Some(250),
                target_input: Some(cam2),
            },
        );
        rig.engine.tick(std::time::Duration::from_millis(300));
        assert_eq!(rig.program(), Some(cam2));
        assert!(
            !rig.engine.state().preset_dirty,
            "temporary timed Fade override in {mode:?} must not dirty preset"
        );

        // T-Bar takeover with duration_ms = 0 must also keep preset clean (HIGH-1 repro 1).
        apply(
            &mut rig.engine,
            CoreCommand::SetTBar {
                mix: MixId::Main,
                position: 0.5,
            },
        );
        apply(
            &mut rig.engine,
            CoreCommand::StartTransition {
                mix: MixId::Main,
                kind: TransitionKind::Fade,
                duration_ms: Some(0),
                target_input: None,
            },
        );
        assert!(
            !rig.engine.state().preset_dirty,
            "T-Bar takeover with 0ms duration in {mode:?} must not dirty preset"
        );

        // Resuming from hold keeps preset clean.
        apply(&mut rig.engine, CoreCommand::ClearAutoSwitchOverride);
        assert_eq!(rig.status(), AutoSwitchStatus::Active);
        assert!(!rig.engine.state().preset_dirty);
    }

    // Pre-existing in-flight transition completed via Cut/SetTBar(1.0) after enabling
    // Auto-Switch in PauseForDuration must also keep preset clean (HIGH-1 repro 2).
    let mut pre_rig = Rig::new(|_| {});
    let wide = pre_rig.wide;
    apply(
        &mut pre_rig.engine,
        CoreCommand::StartTransition {
            mix: MixId::Main,
            kind: TransitionKind::Fade,
            duration_ms: Some(1_000),
            target_input: Some(wide),
        },
    );
    pre_rig.enable();
    apply(&mut pre_rig.engine, CoreCommand::MarkPresetSaved);
    assert!(!pre_rig.engine.state().preset_dirty);
    apply(
        &mut pre_rig.engine,
        CoreCommand::SetTBar {
            mix: MixId::Main,
            position: 1.0,
        },
    );
    assert_eq!(pre_rig.program(), Some(wide));
    assert!(!pre_rig.engine.state().preset_dirty);

    // Disarm mutates persisted config.enabled = false, so it MUST mark preset_dirty.
    let mut disarm_rig = manual_hold_rig(ManualOverrideMode::Disarm);
    let wide = disarm_rig.wide;
    apply(&mut disarm_rig.engine, CoreCommand::MarkPresetSaved);
    assert!(!disarm_rig.engine.state().preset_dirty);
    apply(
        &mut disarm_rig.engine,
        CoreCommand::CutDirect {
            mix: MixId::Main,
            input: wide,
        },
    );
    assert_eq!(disarm_rig.status(), AutoSwitchStatus::Disabled);
    assert!(disarm_rig.engine.state().preset_dirty);
}
