mod common;

use common::{add, add_color, apply, assert_rejected, engine, id};
use openmix_core::{
    CoreCommand as C, CoreError, InputSourceConfig, LayerConfig, LayerSlot, MixId,
    OutputRoutingSource as Route, OverlayChannel, ReplayConfig, StreamStatus,
};

#[test]
fn each_protected_output_blocks_clean_and_dirty_replacement_and_program_removal() {
    let cases = [
        vec![C::SetRecording { active: true }],
        vec![
            C::SetRecording { active: true },
            C::SetRecordingPaused { paused: true },
        ],
        vec![C::SetStreaming {
            channel: Some(1),
            active: true,
        }],
        vec![
            C::SetStreaming {
                channel: Some(2),
                active: true,
            },
            C::ReportStreamStatus {
                channel: 2,
                status: StreamStatus::Live,
            },
        ],
        vec![
            C::SetStreaming {
                channel: Some(3),
                active: true,
            },
            C::ReportStreamStatus {
                channel: 3,
                status: StreamStatus::Reconnecting { attempt: 2 },
            },
        ],
        vec![C::SetExternalOutput { active: true }],
        vec![C::SetIsoRecorder { active: true }],
        vec![C::SetFullscreen {
            output_index: 1,
            active: true,
        }],
        vec![C::SetFullscreen {
            output_index: 2,
            active: true,
        }],
        vec![
            C::SetReplayConfig {
                config: ReplayConfig {
                    camera_inputs: [Some(id(1)), None, None, None],
                    ..ReplayConfig::default()
                },
            },
            C::SetReplayRecording { active: true },
        ],
    ];
    let all: Vec<_> = cases.iter().flatten().cloned().collect();
    for commands in cases.iter().chain([&all]) {
        for dirty in [true, false] {
            let mut studio = engine();
            let program = add_color(&mut studio, 1, "program");
            let unrelated = add_color(&mut studio, 2, "other");
            apply(
                &mut studio,
                C::CutDirect {
                    mix: MixId::Main,
                    input: program,
                },
            );
            for command in commands {
                apply(&mut studio, command.clone());
            }
            if !dirty {
                apply(&mut studio, C::MarkPresetSaved);
            }
            assert_eq!(studio.state().preset_dirty, dirty);
            let preset = studio.export_preset("test", "");
            assert!(studio.state().has_protected_output());
            assert_rejected(
                &mut studio,
                C::LoadPreset {
                    preset: Box::new(preset),
                },
                &CoreError::ProtectedOutput,
            );
            assert_rejected(&mut studio, C::ResetStudio, &CoreError::ProtectedOutput);
            assert_rejected(
                &mut studio,
                C::RemoveInput { id: program },
                &CoreError::ProtectedInput,
            );
            assert_rejected(
                &mut studio,
                C::RemoveInput { id: id(77) },
                &CoreError::InputNotFound(id(77)),
            );
            apply(&mut studio, C::RemoveInput { id: unrelated });
            apply(&mut studio, C::MarkPresetSaved);
        }
    }
}

#[test]
fn nested_routes_remain_protected_until_rerouted() {
    for route in 0..6 {
        let mut studio = engine();
        add_color(&mut studio, 1, "program");
        let leaf = add_color(&mut studio, 2, "leaf");
        let proxy = add(
            &mut studio,
            id(3),
            "proxy",
            InputSourceConfig::Virtual { source_input: leaf },
        );
        let group = add_color(&mut studio, 4, "group");
        apply(
            &mut studio,
            C::SetLayer {
                parent: group,
                layer_slot: LayerSlot::L1,
                layer: Some(LayerConfig::new(proxy)),
            },
        );
        let (config, start, stop) = match route {
            0 => (
                C::SetExternalOutputSource {
                    source: Route::Input(group),
                },
                C::SetExternalOutput { active: true },
                C::SetExternalOutput { active: false },
            ),
            1 | 2 => (
                C::SetFullscreenSource {
                    output_index: route,
                    source: Route::Input(group),
                },
                C::SetFullscreen {
                    output_index: route,
                    active: true,
                },
                C::SetFullscreen {
                    output_index: route,
                    active: false,
                },
            ),
            3 => (
                C::SetIsoRecorderInputs {
                    inputs: vec![group],
                },
                C::SetIsoRecorder { active: true },
                C::SetIsoRecorder { active: false },
            ),
            4 => (
                C::SetReplayConfig {
                    config: ReplayConfig {
                        camera_inputs: [Some(group), None, None, None],
                        ..ReplayConfig::default()
                    },
                },
                C::SetReplayRecording { active: true },
                C::SetReplayRecording { active: false },
            ),
            _ => (
                C::OverlayIn {
                    channel: OverlayChannel::Channel1,
                    input: group,
                },
                C::SetRecording { active: true },
                C::SetRecording { active: false },
            ),
        };
        apply(&mut studio, config);
        apply(&mut studio, start);
        for input in [group, proxy, leaf] {
            assert_rejected(
                &mut studio,
                C::RemoveInput { id: input },
                &CoreError::ProtectedInput,
            );
        }
        apply(&mut studio, stop);
        apply(&mut studio, C::ResetStudio);
    }
}

#[test]
fn microphone_is_protected_through_direct_and_submix_sends() {
    use openmix_core::{AudioBusId as Bus, AudioBusRouting as Send};
    let mut studio = engine();
    let mic = add(
        &mut studio,
        id(1),
        "mic",
        InputSourceConfig::AudioDevice {
            device_id: "mic".to_owned(),
            channels: 2,
            sample_rate_hz: None,
            loopback: false,
            app_audio: None,
        },
    );
    let mut state = studio.snapshot();
    assert!(state.input_feeds_audio_bus(mic, Bus::Master));
    std::sync::Arc::make_mut(&mut state.inputs[0]).audio.buses = Send::BUS_A;
    assert!(state.input_feeds_audio_bus(mic, Bus::Master));
    assert!(!state.input_feeds_audio_bus(mic, Bus::BusB));
    state.audio.buses[Bus::BusA.index()].send_to_master = false;
    assert!(!state.input_feeds_audio_bus(mic, Bus::Master));
    assert!(state.input_feeds_audio_bus(mic, Bus::BusA));
}
