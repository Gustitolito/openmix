//! Outputs (recording, streaming, external, ISO, fullscreen, playlist session)
//! and dynamic input / value registers.

mod common;

use common::{
    add_color, apply, assert_noop, assert_rejected, engine, has_event, id, tick_ms, tick_us,
};
use openmix_core::{
    CoreCommand, CoreError, DynamicSlot, MixId, OutputEventKind, OutputRoutingSource, StreamStatus,
    StudioEngine, StudioEventKind,
};

fn output(output: OutputEventKind) -> StudioEventKind {
    StudioEventKind::OutputStateChanged { output }
}

fn streams(engine: &StudioEngine) -> Vec<(StreamStatus, u64)> {
    engine
        .state()
        .outputs
        .streaming
        .channels
        .iter()
        .map(|channel| (channel.status.clone(), channel.elapsed_ms))
        .collect()
}

fn report(channel: u8, status: StreamStatus) -> CoreCommand {
    CoreCommand::ReportStreamStatus { channel, status }
}

#[test]
fn recording_start_pause_resume_stop_and_sub_millisecond_timer() {
    let mut engine = engine();
    assert_rejected(
        &mut engine,
        CoreCommand::SetRecordingPaused { paused: true },
        &CoreError::InvalidParameter {
            field: "paused",
            detail: "recording is not active".to_owned(),
        },
    );
    let outcome = apply(&mut engine, CoreCommand::SetRecording { active: true });
    assert!(has_event(
        &outcome,
        &output(OutputEventKind::Recording {
            active: true,
            paused: false
        })
    ));
    assert_noop(&mut engine, CoreCommand::SetRecording { active: true });

    for _ in 0..10 {
        tick_us(&mut engine, 250);
    }
    assert_eq!(
        engine.state().outputs.recording.elapsed_ms,
        2,
        "2.5 ms so far"
    );
    tick_us(&mut engine, 250);
    tick_us(&mut engine, 250);
    assert_eq!(
        engine.state().outputs.recording.elapsed_ms,
        3,
        "the 500 µs remainder is kept"
    );

    let outcome = apply(
        &mut engine,
        CoreCommand::SetRecordingPaused { paused: true },
    );
    assert!(has_event(
        &outcome,
        &output(OutputEventKind::Recording {
            active: true,
            paused: true
        })
    ));
    tick_ms(&mut engine, 1000);
    assert_eq!(
        engine.state().outputs.recording.elapsed_ms,
        3,
        "paused recording does not count"
    );
    apply(
        &mut engine,
        CoreCommand::SetRecordingPaused { paused: false },
    );
    tick_ms(&mut engine, 5);
    assert_eq!(engine.state().outputs.recording.elapsed_ms, 8);

    let outcome = apply(&mut engine, CoreCommand::SetRecording { active: false });
    assert!(has_event(
        &outcome,
        &output(OutputEventKind::Recording {
            active: false,
            paused: false
        })
    ));
    let recording = &engine.state().outputs.recording;
    assert_eq!(
        (recording.active, recording.paused, recording.elapsed_ms),
        (false, false, 0)
    );
    assert!(
        !engine.state().preset_dirty,
        "runtime output toggles never dirty the preset"
    );
}

#[test]
fn streaming_channels_transition_independently() {
    let mut engine = engine();
    let outcome = apply(
        &mut engine,
        CoreCommand::SetStreaming {
            channel: Some(1),
            active: true,
        },
    );
    assert!(has_event(
        &outcome,
        &output(OutputEventKind::Streaming {
            channel: 1,
            status: StreamStatus::Connecting
        })
    ));
    assert_eq!(
        streams(&engine)[1..],
        [(StreamStatus::Stopped, 0), (StreamStatus::Stopped, 0)]
    );
    assert!(engine.state().outputs.streaming.any_active());

    tick_ms(&mut engine, 500);
    assert_eq!(
        streams(&engine)[0],
        (StreamStatus::Connecting, 0),
        "only Live counts"
    );
    apply(&mut engine, report(1, StreamStatus::Live));
    tick_ms(&mut engine, 1000);
    assert_eq!(streams(&engine)[0], (StreamStatus::Live, 1000));
    apply(
        &mut engine,
        report(1, StreamStatus::Reconnecting { attempt: 1 }),
    );
    tick_ms(&mut engine, 500);
    assert_eq!(
        streams(&engine)[0],
        (StreamStatus::Reconnecting { attempt: 1 }, 1000)
    );
    assert!(engine.state().outputs.streaming.any_active());
    apply(&mut engine, report(1, StreamStatus::Live));
    tick_ms(&mut engine, 250);
    assert_eq!(
        streams(&engine)[0].1,
        1250,
        "session timer resumes after reconnecting"
    );
    apply(
        &mut engine,
        report(1, StreamStatus::Error("network down".to_owned())),
    );
    assert!(!engine.state().outputs.streaming.any_active());

    apply(
        &mut engine,
        CoreCommand::SetStreaming {
            channel: Some(2),
            active: true,
        },
    );
    apply(&mut engine, report(2, StreamStatus::Live));
    tick_ms(&mut engine, 100);
    let snapshot = streams(&engine);
    assert_eq!(snapshot[1], (StreamStatus::Live, 100));
    assert_eq!(snapshot[2], (StreamStatus::Stopped, 0));
    assert_eq!(
        snapshot[0].0,
        StreamStatus::Error("network down".to_owned())
    );

    apply(
        &mut engine,
        CoreCommand::SetStreaming {
            channel: None,
            active: true,
        },
    );
    let statuses: Vec<StreamStatus> = streams(&engine)
        .into_iter()
        .map(|(status, _)| status)
        .collect();
    assert_eq!(
        statuses,
        vec![
            StreamStatus::Connecting,
            StreamStatus::Live,
            StreamStatus::Connecting
        ]
    );
    apply(
        &mut engine,
        CoreCommand::SetStreaming {
            channel: None,
            active: false,
        },
    );
    assert_eq!(streams(&engine), vec![(StreamStatus::Stopped, 0); 3]);
    assert!(!engine.state().outputs.streaming.any_active());
    assert!(!engine.state().preset_dirty);
}

#[test]
fn a_retired_transport_cannot_restart_or_stop_a_new_stream() {
    let mut studio = engine();
    let toggle = |active| CoreCommand::SetStreaming {
        channel: Some(1),
        active,
    };
    apply(&mut studio, toggle(true));
    let initial = studio.state().outputs.streaming.channels[0].start_revision;
    let delayed = |status| CoreCommand::ReportStreamStatusAt {
        channel: 1,
        start_revision: initial,
        status,
    };
    apply(&mut studio, delayed(StreamStatus::Live));
    assert_eq!(streams(&studio)[0].0, StreamStatus::Live);
    apply(&mut studio, toggle(false));
    assert_noop(&mut studio, report(1, StreamStatus::Live));
    assert_noop(
        &mut studio,
        delayed(StreamStatus::Reconnecting { attempt: 2 }),
    );
    apply(&mut studio, toggle(true));
    assert_noop(&mut studio, delayed(StreamStatus::Stopped));
    assert_noop(&mut studio, delayed(StreamStatus::Live));
    assert_eq!(streams(&studio)[0].0, StreamStatus::Connecting);
    apply(&mut studio, toggle(false));
    apply(&mut studio, CoreCommand::ResetStudio);
    apply(&mut studio, toggle(true));
    assert_noop(&mut studio, delayed(StreamStatus::Error("old".into())));
}

#[test]
fn stream_channel_numbers_are_validated() {
    let mut engine = engine();
    for channel in [0, 4] {
        let expected = CoreError::ChannelOutOfRange {
            channel,
            min: 1,
            max: 3,
        };
        assert_rejected(
            &mut engine,
            CoreCommand::SetStreaming {
                channel: Some(channel),
                active: true,
            },
            &expected,
        );
        assert_rejected(&mut engine, report(channel, StreamStatus::Live), &expected);
    }
    assert!(!engine.state().preset_dirty);
}

#[test]
fn external_output_and_iso_recorder() {
    let mut engine = engine();
    let a = add_color(&mut engine, 1, "A");
    let b = add_color(&mut engine, 2, "B");
    apply(&mut engine, CoreCommand::MarkPresetSaved);

    let outcome = apply(&mut engine, CoreCommand::SetExternalOutput { active: true });
    assert!(has_event(
        &outcome,
        &output(OutputEventKind::External { active: true })
    ));
    tick_ms(&mut engine, 1500);
    assert_eq!(engine.state().outputs.external.elapsed_ms, 1500);
    apply(
        &mut engine,
        CoreCommand::SetExternalOutput { active: false },
    );
    assert_eq!(engine.state().outputs.external.elapsed_ms, 0);

    let outcome = apply(&mut engine, CoreCommand::SetIsoRecorder { active: true });
    assert!(has_event(
        &outcome,
        &output(OutputEventKind::IsoRecorder { active: true })
    ));
    tick_ms(&mut engine, 750);
    assert_eq!(engine.state().outputs.iso_recorder.elapsed_ms, 750);
    assert!(!engine.state().preset_dirty);

    apply(
        &mut engine,
        CoreCommand::SetIsoRecorderInputs {
            inputs: vec![b, a, b],
        },
    );
    assert_eq!(
        engine.state().outputs.iso_recorder.selected_inputs,
        vec![b, a],
        "deduplicated, order kept"
    );
    assert!(
        engine.state().preset_dirty,
        "ISO input selection is persisted"
    );
    assert_rejected(
        &mut engine,
        CoreCommand::SetIsoRecorderInputs {
            inputs: vec![a, id(99)],
        },
        &CoreError::InputNotFound(id(99)),
    );
    apply(&mut engine, CoreCommand::SetIsoRecorder { active: false });
    let iso = &engine.state().outputs.iso_recorder;
    assert_eq!((iso.active, iso.elapsed_ms), (false, 0));
}

#[test]
fn fullscreen_outputs_route_and_validate() {
    let mut engine = engine();
    let a = add_color(&mut engine, 1, "A");
    apply(&mut engine, CoreCommand::MarkPresetSaved);
    for output_index in [1, 2] {
        let outcome = apply(
            &mut engine,
            CoreCommand::SetFullscreen {
                output_index,
                active: true,
            },
        );
        assert!(has_event(
            &outcome,
            &output(OutputEventKind::Fullscreen {
                output_index,
                active: true
            })
        ));
    }
    let fullscreen = &engine.state().outputs.fullscreen;
    assert!(fullscreen.active && fullscreen.output_2_active);
    assert!(!engine.state().preset_dirty);
    for output_index in [0, 3] {
        let expected = CoreError::ChannelOutOfRange {
            channel: output_index,
            min: 1,
            max: 2,
        };
        assert_rejected(
            &mut engine,
            CoreCommand::SetFullscreen {
                output_index,
                active: true,
            },
            &expected,
        );
        assert_rejected(
            &mut engine,
            CoreCommand::SetFullscreenSource {
                output_index,
                source: OutputRoutingSource::Preview,
            },
            &expected,
        );
        assert_rejected(
            &mut engine,
            CoreCommand::SetFullscreenMonitor {
                output_index,
                monitor_index: Some(0),
            },
            &expected,
        );
    }
    apply(
        &mut engine,
        CoreCommand::SetFullscreenSource {
            output_index: 1,
            source: OutputRoutingSource::Mix(MixId::Mix3),
        },
    );
    apply(
        &mut engine,
        CoreCommand::SetFullscreenSource {
            output_index: 2,
            source: OutputRoutingSource::Input(a),
        },
    );
    let fullscreen = &engine.state().outputs.fullscreen;
    assert_eq!(
        (fullscreen.source_1, fullscreen.source_2),
        (
            OutputRoutingSource::Mix(MixId::Mix3),
            OutputRoutingSource::Input(a)
        )
    );
    assert!(
        engine.state().preset_dirty,
        "fullscreen routing is persisted"
    );
    assert_rejected(
        &mut engine,
        CoreCommand::SetFullscreenSource {
            output_index: 1,
            source: OutputRoutingSource::Input(id(99)),
        },
        &CoreError::InputNotFound(id(99)),
    );
}

#[test]
fn fullscreen_monitors_update_independently_and_dirty_the_preset() {
    let mut engine = engine();
    for (output_index, monitor_index) in [(1, Some(1)), (2, Some(3))] {
        let command = CoreCommand::SetFullscreenMonitor {
            output_index,
            monitor_index,
        };
        apply(&mut engine, command.clone());
        assert!(engine.state().preset_dirty);
        apply(&mut engine, CoreCommand::MarkPresetSaved);
        assert_noop(&mut engine, command);
    }
    let state = &engine.state().outputs.fullscreen;
    assert_eq!((state.monitor_1, state.monitor_2), (Some(1), Some(3)));
    apply(
        &mut engine,
        CoreCommand::SetFullscreenMonitor {
            output_index: 1,
            monitor_index: None,
        },
    );
    let state = &engine.state().outputs.fullscreen;
    assert_eq!((state.monitor_1, state.monitor_2), (None, Some(3)));
    assert!(engine.state().preset_dirty);
}

#[test]
fn playlist_session_tracks_activation_and_index() {
    let mut engine = engine();
    let outcome = apply(
        &mut engine,
        CoreCommand::SetPlaylistActive {
            active: true,
            playlist_name: Some("Show".to_owned()),
        },
    );
    assert!(has_event(
        &outcome,
        &output(OutputEventKind::Playlist { active: true })
    ));
    apply(
        &mut engine,
        CoreCommand::SetSessionPlaylistIndex { index: 3 },
    );
    let playlist = &engine.state().outputs.playlist;
    assert_eq!(
        (
            playlist.active,
            playlist.active_playlist_name.as_deref(),
            playlist.current_item_index
        ),
        (true, Some("Show"), 3)
    );
    assert_noop(
        &mut engine,
        CoreCommand::SetSessionPlaylistIndex { index: 3 },
    );
    apply(
        &mut engine,
        CoreCommand::SetPlaylistActive {
            active: false,
            playlist_name: None,
        },
    );
    let playlist = &engine.state().outputs.playlist;
    assert_eq!(
        (playlist.active, playlist.active_playlist_name.clone()),
        (false, None)
    );
    apply(
        &mut engine,
        CoreCommand::SetPlaylistActive {
            active: true,
            playlist_name: None,
        },
    );
    assert_eq!(
        engine.state().outputs.playlist.current_item_index,
        0,
        "re-activation restarts the session"
    );
    assert!(!engine.state().preset_dirty);
}

#[test]
fn dynamic_inputs_and_values() {
    let mut engine = engine();
    let a = add_color(&mut engine, 1, "A");
    let b = add_color(&mut engine, 2, "B");
    for (index, slot) in DynamicSlot::ALL.into_iter().enumerate() {
        assert_eq!(
            (slot.index(), usize::from(slot.number())),
            (index, index + 1)
        );
        let input = if index.is_multiple_of(2) { a } else { b };
        let outcome = apply(
            &mut engine,
            CoreCommand::SetDynamicInput {
                dynamic_slot: slot,
                input: Some(input),
            },
        );
        assert!(has_event(
            &outcome,
            &StudioEventKind::DynamicSlotChanged { dynamic_slot: slot }
        ));
        assert_eq!(engine.state().dynamic_slots.input(slot), Some(input));

        let value = format!("value {}", slot.number());
        let outcome = apply(
            &mut engine,
            CoreCommand::SetDynamicValue {
                dynamic_slot: slot,
                value: value.clone(),
            },
        );
        assert!(has_event(
            &outcome,
            &StudioEventKind::DynamicSlotChanged { dynamic_slot: slot }
        ));
        assert_eq!(engine.state().dynamic_slots.value(slot), value);
        assert_noop(
            &mut engine,
            CoreCommand::SetDynamicValue {
                dynamic_slot: slot,
                value,
            },
        );
    }
    assert_rejected(
        &mut engine,
        CoreCommand::SetDynamicInput {
            dynamic_slot: DynamicSlot::Slot2,
            input: Some(id(99)),
        },
        &CoreError::InputNotFound(id(99)),
    );
    apply(
        &mut engine,
        CoreCommand::SetDynamicInput {
            dynamic_slot: DynamicSlot::Slot4,
            input: None,
        },
    );
    assert_eq!(engine.state().dynamic_slots.input(DynamicSlot::Slot4), None);
    assert_noop(
        &mut engine,
        CoreCommand::SetDynamicInput {
            dynamic_slot: DynamicSlot::Slot4,
            input: None,
        },
    );

    let outcome = apply(&mut engine, CoreCommand::RemoveInput { id: a });
    for slot in [DynamicSlot::Slot1, DynamicSlot::Slot3] {
        assert!(has_event(
            &outcome,
            &StudioEventKind::DynamicSlotChanged { dynamic_slot: slot }
        ));
    }
    assert!(!has_event(
        &outcome,
        &StudioEventKind::DynamicSlotChanged {
            dynamic_slot: DynamicSlot::Slot2
        }
    ));
    assert_eq!(
        engine.state().dynamic_slots.inputs,
        [None, Some(b), None, None]
    );
    assert_eq!(
        engine.state().dynamic_slots.values[0],
        "value 1",
        "values survive input removal"
    );
}
