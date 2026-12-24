//! Recording, streaming, external output, ISO recorder, fullscreen, playlist
//! session, and dynamic slot commands plus their elapsed timers.

use crate::command::CoreCommand;
use crate::error::CoreError;
use crate::event::{OutputEventKind, StudioEventKind};
use crate::ids::InputId;
use crate::outputs::{
    FULLSCREEN_OUTPUT_RANGE, OutputRoutingSource, STREAM_CHANNEL_RANGE, StreamStatus,
    validate_channel,
};

use super::tx::Tx;
use super::{Dispatch, StudioEngine, advance_elapsed};

fn output_event(output: OutputEventKind) -> StudioEventKind {
    StudioEventKind::OutputStateChanged { output }
}

impl StudioEngine {
    const fn next_start_revision(&self, active: bool) -> u64 {
        if active {
            self.state.revision.saturating_add(1)
        } else {
            0
        }
    }

    pub(super) fn dispatch_outputs(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::SetRecording { active } => {
                let recording = &mut self.state.outputs.recording;
                if recording.active != active {
                    recording.active = active;
                    recording.paused = false;
                    recording.elapsed_ms = 0;
                    if !active {
                        recording.filename = None;
                    }
                    self.timers.recording_us = 0;
                    tx.event(output_event(OutputEventKind::Recording {
                        active,
                        paused: false,
                    }));
                }
            }
            CoreCommand::SetRecordingPaused { paused } => {
                let recording = &mut self.state.outputs.recording;
                if paused && !recording.active {
                    return Err(CoreError::InvalidParameter {
                        field: "paused",
                        detail: "recording is not active".to_owned(),
                    });
                }
                if recording.paused != paused {
                    recording.paused = paused;
                    tx.event(output_event(OutputEventKind::Recording {
                        active: recording.active,
                        paused,
                    }));
                }
            }
            CoreCommand::SetStreaming { channel, active } => {
                if let Some(channel) = channel {
                    validate_channel(channel, &STREAM_CHANNEL_RANGE)?;
                }
                for number in STREAM_CHANNEL_RANGE {
                    if channel.is_none_or(|channel| channel == number) {
                        let status = if active {
                            match self.stream_status(number) {
                                StreamStatus::Stopped | StreamStatus::Error(_) => {
                                    StreamStatus::Connecting
                                }
                                other => other,
                            }
                        } else {
                            StreamStatus::Stopped
                        };
                        self.set_stream_status(number, status, tx);
                    }
                }
            }
            CoreCommand::ReportStreamStatus { channel, status } => {
                validate_channel(channel, &STREAM_CHANNEL_RANGE)?;
                if self.stream_status(channel).is_active() {
                    self.set_stream_status(channel, status, tx);
                }
            }
            CoreCommand::ReportStreamStatusAt {
                channel,
                start_revision,
                status,
            } => {
                validate_channel(channel, &STREAM_CHANNEL_RANGE)?;
                let stream = &self.state.outputs.streaming.channels[usize::from(channel - 1)];
                if stream.status.is_active() && stream.start_revision == start_revision {
                    self.set_stream_status(channel, status, tx);
                }
            }
            CoreCommand::SetExternalOutput { active } => {
                let start_rev = self.next_start_revision(active);
                let external = &mut self.state.outputs.external;
                if external.active != active {
                    external.active = active;
                    external.start_revision = start_rev;
                    external.elapsed_ms = 0;
                    external.frames_sent = 0;
                    external.active_backend.clear();
                    external.last_error = None;
                    self.timers.external_us = 0;
                    tx.event(output_event(OutputEventKind::External { active }));
                }
            }
            CoreCommand::SetIsoRecorder { active } => {
                let start_rev = self.next_start_revision(active);
                let iso = &mut self.state.outputs.iso_recorder;
                if iso.active != active {
                    iso.active = active;
                    iso.start_revision = start_rev;
                    iso.elapsed_ms = 0;
                    self.timers.iso_us = 0;
                    tx.event(output_event(OutputEventKind::IsoRecorder { active }));
                }
            }
            other => return self.dispatch_routing(other, tx),
        }
        Ok(Dispatch::Handled)
    }

    fn dispatch_routing(&mut self, cmd: CoreCommand, tx: &mut Tx) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::SetIsoRecorderInputs { inputs } => {
                let mut unique: Vec<InputId> = Vec::with_capacity(inputs.len());
                for id in inputs {
                    self.require_input(id)?;
                    if !unique.contains(&id) {
                        unique.push(id);
                    }
                }
                let iso = &mut self.state.outputs.iso_recorder;
                if iso.selected_inputs != unique {
                    iso.selected_inputs = unique;
                    tx.dirty();
                }
            }
            CoreCommand::SetFullscreen {
                output_index,
                active,
            } => {
                validate_channel(output_index, &FULLSCREEN_OUTPUT_RANGE)?;
                let fullscreen = &mut self.state.outputs.fullscreen;
                let flag = if output_index == 1 {
                    &mut fullscreen.active
                } else {
                    &mut fullscreen.output_2_active
                };
                if *flag != active {
                    *flag = active;
                    tx.event(output_event(OutputEventKind::Fullscreen {
                        output_index,
                        active,
                    }));
                }
            }
            CoreCommand::SetFullscreenSource {
                output_index,
                source,
            } => {
                validate_channel(output_index, &FULLSCREEN_OUTPUT_RANGE)?;
                if let OutputRoutingSource::Input(id) = source {
                    self.require_input(id)?;
                }
                let fullscreen = &mut self.state.outputs.fullscreen;
                let slot = if output_index == 1 {
                    &mut fullscreen.source_1
                } else {
                    &mut fullscreen.source_2
                };
                if *slot != source {
                    *slot = source;
                    tx.dirty();
                }
            }
            CoreCommand::SetFullscreenMonitor {
                output_index,
                monitor_index,
            } => {
                validate_channel(output_index, &FULLSCREEN_OUTPUT_RANGE)?;
                let fullscreen = &mut self.state.outputs.fullscreen;
                let monitor = if output_index == 1 {
                    &mut fullscreen.monitor_1
                } else {
                    &mut fullscreen.monitor_2
                };
                if *monitor != monitor_index {
                    *monitor = monitor_index;
                    tx.dirty();
                }
            }
            CoreCommand::SetPlaylistActive {
                active,
                playlist_name,
            } => {
                let playlist = &mut self.state.outputs.playlist;
                let activated = active && !playlist.active;
                if playlist.active != active || playlist.active_playlist_name != playlist_name {
                    if activated {
                        playlist.current_item_index = 0;
                    }
                    playlist.active_playlist_name = playlist_name;
                    let changed_flag = playlist.active != active;
                    playlist.active = active;
                    if changed_flag {
                        tx.event(output_event(OutputEventKind::Playlist { active }));
                    } else {
                        tx.touch();
                    }
                }
            }
            CoreCommand::SetSessionPlaylistIndex { index } => {
                let playlist = &mut self.state.outputs.playlist;
                if playlist.current_item_index != index {
                    playlist.current_item_index = index;
                    tx.touch();
                }
            }
            other => return self.dispatch_output_config(other, tx),
        }
        Ok(Dispatch::Handled)
    }

    fn dispatch_output_config(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::SetMultiviewConfig { config } => {
                config.validate(|id| self.require_input(id).map(|_| ()))?;
                if config != self.state.outputs.multiview {
                    self.state.outputs.multiview = config;
                    tx.dirty();
                    tx.event(StudioEventKind::MultiviewConfigUpdated);
                }
            }
            CoreCommand::SetMultiviewLayout { layout } => {
                if self.state.outputs.multiview.layout != layout {
                    self.state.outputs.multiview.layout = layout;
                    tx.dirty();
                    tx.event(StudioEventKind::MultiviewConfigUpdated);
                }
            }
            CoreCommand::SetMultiviewCellOverride { cell, source } => {
                let mut config = self.state.outputs.multiview.clone();
                if cell == 0 || usize::from(cell) > crate::multiview::MAX_CELLS {
                    return Err(CoreError::InvalidParameter {
                        field: "cell",
                        detail: "expected cell index 1 through 26".into(),
                    });
                }
                let key = cell.to_string();
                if source == crate::MultiviewCellSource::Auto {
                    config.cell_overrides.remove(&key);
                } else {
                    config.cell_overrides.insert(key, source);
                }
                return self.dispatch_output_config(CoreCommand::SetMultiviewConfig { config }, tx);
            }
            CoreCommand::SetIsoAudioBuses {
                audio_buses,
                per_input_audio_buses,
            } => {
                let iso = &self.state.outputs.iso_recorder;
                if iso.audio_buses != audio_buses
                    || iso.per_input_audio_buses != per_input_audio_buses
                {
                    if iso.active {
                        return Err(CoreError::IsoAudioBusesActive);
                    }
                    for id in crate::validate_iso_audio_buses(&audio_buses, &per_input_audio_buses)?
                    {
                        self.require_input(id)?;
                    }
                    let iso = &mut self.state.outputs.iso_recorder;
                    iso.audio_buses = audio_buses;
                    iso.per_input_audio_buses = per_input_audio_buses;
                    tx.dirty();
                    tx.event(StudioEventKind::IsoAudioBusesUpdated);
                }
            }
            other => return self.dispatch_canvas(other, tx),
        }
        Ok(Dispatch::Handled)
    }

    fn dispatch_canvas(&mut self, cmd: CoreCommand, tx: &mut Tx) -> Result<Dispatch, CoreError> {
        use CoreCommand as C;
        let config = match cmd {
            C::SetDualRecordingEnabled { enabled } => {
                let rec = &mut self.state.outputs.recording;
                if rec.dual_record != enabled {
                    if rec.active {
                        return Err(CoreError::Conflict(
                            "ProtectedOutputs: recording is active.".into(),
                        ));
                    }
                    rec.dual_record = enabled;
                    tx.dirty();
                    tx.event(StudioEventKind::DualRecordingUpdated);
                }
                return Ok(Dispatch::Handled);
            }
            C::SetDualCanvasConfig { config } => config,
            C::SetDualCanvasEnabled { enabled } => crate::DualCanvasConfig {
                enabled,
                ..self.state.outputs.dual_canvas.clone()
            },
            C::SetDualCanvasProgram { input } => crate::DualCanvasConfig {
                program_input: input,
                ..self.state.outputs.dual_canvas.clone()
            },
            C::SetDualCanvasSafeArea { safe_area } => crate::DualCanvasConfig {
                safe_area,
                ..self.state.outputs.dual_canvas.clone()
            },
            C::SetDualCanvasInputFraming { input, framing } => {
                let mut v = self.state.outputs.dual_canvas.clone();
                v.input_framings.insert(input.to_string(), framing);
                v
            }
            C::ClearDualCanvasInputFraming { input } => {
                self.require_input(input)?;
                let mut v = self.state.outputs.dual_canvas.clone();
                v.input_framings.remove(&input.to_string());
                v
            }
            other => return self.dispatch_dynamic(other, tx),
        };
        self.state.protect_dual_canvas(&config)?;
        config.validate(|id| self.require_input(id).map(|_| ()))?;
        if config != self.state.outputs.dual_canvas {
            self.state.outputs.dual_canvas = config;
            tx.dirty();
            tx.event(StudioEventKind::DualCanvasUpdated);
        }
        Ok(Dispatch::Handled)
    }

    fn dispatch_dynamic(&mut self, cmd: CoreCommand, tx: &mut Tx) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::SetDynamicInput {
                dynamic_slot,
                input,
            } => {
                if let Some(id) = input {
                    self.require_input(id)?;
                }
                let slot = &mut self.state.dynamic_slots.inputs[dynamic_slot.index()];
                if *slot != input {
                    *slot = input;
                    tx.event(StudioEventKind::DynamicSlotChanged { dynamic_slot });
                    tx.dirty();
                }
            }
            CoreCommand::SetDynamicValue {
                dynamic_slot,
                value,
            } => {
                let slot = &mut self.state.dynamic_slots.values[dynamic_slot.index()];
                if *slot != value {
                    *slot = value;
                    tx.event(StudioEventKind::DynamicSlotChanged { dynamic_slot });
                    tx.dirty();
                }
            }
            other => return Ok(Dispatch::Unhandled(other)),
        }
        Ok(Dispatch::Handled)
    }

    fn stream_status(&self, channel: u8) -> StreamStatus {
        self.state.outputs.streaming.channels[usize::from(channel - 1)]
            .status
            .clone()
    }

    /// Updates one (validated) stream channel. Leaving `Live`/`Reconnecting` keeps the
    /// session timer; stopping resets it.
    fn set_stream_status(&mut self, channel: u8, status: StreamStatus, tx: &mut Tx) {
        let index = usize::from(channel - 1);
        let stream = &mut self.state.outputs.streaming.channels[index];
        if stream.status == status {
            return;
        }
        let starting = !stream.status.is_active() && status.is_active();
        if starting {
            stream.start_revision = self.state.revision.saturating_add(1);
        }
        if status == StreamStatus::Stopped || starting {
            stream.elapsed_ms = 0;
            self.timers.stream_us[index] = 0;
        }
        stream.status = status.clone();
        tx.event(output_event(OutputEventKind::Streaming { channel, status }));
    }

    /// Advances elapsed output timers with microsecond remainder accumulation.
    pub(super) fn tick_outputs(&mut self, dt_us: u64) {
        let outputs = &mut self.state.outputs;
        let timers = &mut self.timers;
        if outputs.recording.active && !outputs.recording.paused {
            advance_elapsed(
                &mut timers.recording_us,
                &mut outputs.recording.elapsed_ms,
                dt_us,
            );
        }
        for (stream, total_us) in outputs
            .streaming
            .channels
            .iter_mut()
            .zip(timers.stream_us.iter_mut())
        {
            if stream.status == StreamStatus::Live {
                advance_elapsed(total_us, &mut stream.elapsed_ms, dt_us);
            }
        }
        if outputs.external.active {
            advance_elapsed(
                &mut timers.external_us,
                &mut outputs.external.elapsed_ms,
                dt_us,
            );
        }
        if outputs.iso_recorder.active {
            advance_elapsed(
                &mut timers.iso_us,
                &mut outputs.iso_recorder.elapsed_ms,
                dt_us,
            );
        }
    }
}
