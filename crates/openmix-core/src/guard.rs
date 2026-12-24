//! Live output and dependency checks shared by the writer and presentation clients.
use std::collections::BTreeSet;

use crate::{InputId, InputSourceConfig, OutputRoutingSource as Route, StudioSnapshot};

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct ProtectedOutputs: u16 {
        const STREAM_1 = 1 << 0;
        const STREAM_2 = 1 << 1;
        const STREAM_3 = 1 << 2;
        const RECORDING = 1 << 3;
        const ISO = 1 << 4;
        const EXTERNAL = 1 << 5;
        const FULLSCREEN_1 = 1 << 6;
        const FULLSCREEN_2 = 1 << 7;
        const REPLAY = 1 << 8;
        // The runtime knows which backend serves external output.
        const VIRTUAL_CAMERA = 1 << 9;
    }
}

impl ProtectedOutputs {
    pub const STREAMS: [Self; 3] = [Self::STREAM_1, Self::STREAM_2, Self::STREAM_3];
}

impl StudioSnapshot {
    /// Explicit shutdown intents for an operator-confirmed replacement. The host
    /// must still wait for the output backends to acknowledge shutdown.
    #[must_use]
    pub fn output_stop_commands(&self) -> Vec<crate::CoreCommand> {
        use crate::CoreCommand as C;
        let mut commands = Vec::new();
        let o = &self.outputs;
        if o.recording.active {
            commands.push(C::SetRecording { active: false });
        }
        if o.streaming.any_active() {
            commands.push(C::SetStreaming {
                channel: None,
                active: false,
            });
        }
        if o.iso_recorder.active {
            commands.push(C::SetIsoRecorder { active: false });
        }
        if o.external.active {
            commands.push(C::SetExternalOutput { active: false });
        }
        if self.replay.recording {
            commands.push(C::SetReplayRecording { active: false });
        }
        for (output_index, active) in [(1, o.fullscreen.active), (2, o.fullscreen.output_2_active)]
        {
            if active {
                commands.push(C::SetFullscreen {
                    output_index,
                    active: false,
                });
            }
        }
        commands
    }

    #[must_use]
    pub fn has_protected_output(&self) -> bool {
        !self.protected_outputs().is_empty()
    }

    #[must_use]
    pub fn protected_outputs(&self) -> ProtectedOutputs {
        use ProtectedOutputs as P;
        let o = &self.outputs;
        let mut mask = P::empty();
        for (channel, flag) in o.streaming.channels.iter().zip(P::STREAMS) {
            mask.set(flag, channel.status.is_active());
        }
        mask.set(P::RECORDING, o.recording.active);
        mask.set(P::ISO, o.iso_recorder.active);
        mask.set(P::EXTERNAL, o.external.active);
        mask.set(P::FULLSCREEN_1, o.fullscreen.active);
        mask.set(P::FULLSCREEN_2, o.fullscreen.output_2_active);
        mask.set(P::REPLAY, self.replay.recording);
        mask
    }

    /// Includes direct sends and live submixes routed into Master.
    #[must_use]
    pub fn input_feeds_audio_bus(&self, id: InputId, bus: crate::AudioBusId) -> bool {
        let Some(record) = self.input_by_id(id) else {
            return false;
        };
        let audio = &record.audio;
        let destination = self.audio.bus(bus);
        audio.effective_on_air
            && destination.enabled
            && !destination.muted
            && (audio.buses.routes_to(bus)
                || (bus == crate::AudioBusId::Master
                    && self.audio.buses.iter().any(|sub| {
                        sub.enabled
                            && !sub.muted
                            && sub.send_to_master
                            && audio.buses.routes_to(sub.id)
                    })))
    }

    /// Program, transitions and active overlays count even for an offline studio.
    /// Also consult any runtime-specific stream or recording routes via
    /// [`Self::input_feeds_route`] when available.
    #[must_use]
    pub fn input_feeds_output(&self, id: InputId) -> bool {
        let o = &self.outputs;
        let mut roots = Vec::new();
        for mix in &self.mixes {
            roots.extend(mix.program);
            if let Some(transition) = &mix.active_transition {
                roots.extend(transition.from);
                roots.extend(transition.to);
                if let Some(slot) = transition.kind.stinger_slot() {
                    roots.extend(self.transitions.stinger(slot).input_id);
                }
            }
        }
        for overlay in self.overlays.iter().filter(|overlay| overlay.is_active()) {
            roots.extend(overlay.input);
            roots.extend(overlay.pending_input);
            if overlay.is_stinger
                && let Some(slot) = overlay.stinger_slot
            {
                roots.extend(self.transitions.stinger(slot).input_id);
            }
        }
        if o.iso_recorder.active {
            roots.extend(&o.iso_recorder.selected_inputs);
        }
        if self.replay.recording {
            roots.extend(self.replay.config.camera_inputs.iter().flatten().copied());
        }
        self.depends_on(roots, id)
            || [
                (o.external.active, o.external.source),
                (o.fullscreen.active, o.fullscreen.source_1),
                (o.fullscreen.output_2_active, o.fullscreen.source_2),
            ]
            .into_iter()
            .any(|(active, route)| active && self.input_feeds_route(id, route))
    }

    #[must_use]
    pub fn input_feeds_route(&self, id: InputId, route: Route) -> bool {
        match route {
            Route::Input(input) => self.depends_on(vec![input], id),
            Route::Preview => self.depends_on(self.tally_preview_set().into_iter().collect(), id),
            Route::Multiview => self.contains_input(id),
            Route::Program => self.depends_on(self.main_output_roots(), id),
            Route::VerticalProgram => {
                let config = &self.outputs.dual_canvas;
                if !config.enabled {
                    return false;
                }
                let mut roots = Vec::new();
                if config.follow_main_program {
                    let main = self.mix(crate::MixId::Main);
                    roots.extend(main.program);
                    if let Some(t) = &main.active_transition {
                        roots.extend(t.from);
                        roots.extend(t.to);
                        if let Some(slot) = t.kind.stinger_slot() {
                            roots.extend(self.transitions.stinger(slot).input_id);
                        }
                    }
                } else {
                    roots.extend(config.program_input);
                }
                for o in &self.overlays {
                    if o.is_active() && config.overlay_mask & (1 << o.channel.index()) != 0 {
                        roots.extend(o.input);
                        roots.extend(o.pending_input);
                        if let Some(slot) = o
                            .effect
                            .stinger_slot()
                            .or(o.stinger_slot.filter(|_| o.is_stinger))
                        {
                            roots.extend(self.transitions.stinger(slot).input_id);
                        }
                    }
                }
                self.depends_on(roots, id)
            }
            Route::Mix(mix) => {
                let bus = self.mix(mix);
                let mut roots: Vec<_> = bus.program.into_iter().collect();
                if let Some(transition) = &bus.active_transition {
                    roots.extend(transition.from);
                    roots.extend(transition.to);
                }
                self.depends_on(roots, id)
            }
        }
    }

    pub(crate) fn vertical_live(&self) -> bool {
        let o = &self.outputs;
        [
            (o.external.active, o.external.source),
            (o.fullscreen.active, o.fullscreen.source_1),
            (o.fullscreen.output_2_active, o.fullscreen.source_2),
        ]
        .contains(&(true, Route::VerticalProgram))
    }

    pub(crate) fn protect_dual_canvas(
        &self,
        next: &crate::DualCanvasConfig,
    ) -> Result<(), crate::CoreError> {
        if self.outputs.dual_canvas.disrupts(next) && self.vertical_live() {
            return Err(crate::CoreError::Conflict(
                "ProtectedOutputs: vertical program is live.".into(),
            ));
        }
        Ok(())
    }

    fn depends_on(&self, mut roots: Vec<InputId>, target: InputId) -> bool {
        let mut seen = BTreeSet::new();
        while let Some(id) = roots.pop() {
            if id == target {
                return true;
            }
            if !seen.insert(id) {
                continue;
            }
            if let Some(record) = self.input_by_id(id) {
                roots.extend(
                    record
                        .layers
                        .slots
                        .iter()
                        .flatten()
                        .filter(|layer| layer.visible)
                        .map(|layer| layer.source),
                );
                roots.extend(record.source.virtual_source());
                if let InputSourceConfig::Mix { mix } = &record.source {
                    roots.extend(self.mix(*mix).program);
                }
            }
        }
        false
    }
}
