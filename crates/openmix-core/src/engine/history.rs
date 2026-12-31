//! Bounded configuration checkpoints and in-place restoration of live sessions.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

use crate::{
    ConfigHistorySummary, CoreCommand, CoreError, InputId, MixId, RundownState, StudioEventKind,
    StudioPreset, StudioSnapshot, preset::preset_to_input,
};

use super::{StudioEngine, Tx};

pub const MAX_UNDO_DEPTH: usize = 64;

macro_rules! actions {
    ($command:expr, $($variant:ident $pattern:tt),+ $(,)?) => {
        match $command {
            $(CoreCommand::$variant $pattern => Some(stringify!($variant)),)+
            _ => None,
        }
    };
}

impl CoreCommand {
    #[must_use]
    pub fn is_undoable_config_command(&self) -> bool {
        self.config_history_action().is_some()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exhaustive undoable command allowlist"
    )]
    pub(super) fn config_history_action(&self) -> Option<&'static str> {
        actions!(
            self,
            AddInput { .. },
            DuplicateInput { .. },
            RemoveInput { .. },
            ReorderInput { .. },
            RenameInput { .. },
            SetInputCategory { .. },
            UpdateWebBrowserConfig { .. },
            SetInputPtzConfig { .. },
            PtzRemovePreset { .. },
            SetInputTransform { .. },
            ResetInputTransform { .. },
            SetInputCrop { .. },
            SetInputFitMode { .. },
            SetInputChromaKey { .. },
            SetInputLumaKey { .. },
            SetInputColorCorrection { .. },
            ResetInputColorCorrection { .. },
            SetLayer { .. },
            SetLayerVisibility { .. },
            SetLayerTransform { .. },
            SetLayerCrop { .. },
            SetInputTrim { .. },
            SetInputMarkPoints { .. },
            SetInputLoop { .. },
            SetInputPlaybackRate { .. },
            SetInputAutoPlayback { .. },
            SetInputVolume { .. },
            SetInputGainDb { .. },
            SetInputBalance { .. },
            SetInputMute { .. },
            ToggleInputMute { .. },
            SetInputSolo { .. },
            SetInputSoloPfl { .. },
            SetInputAutoMix { .. },
            SetInputAudioBuses { .. },
            ToggleInputAudioBus { .. },
            SetInputAudioDelay { .. },
            SetInputAudioChannelMode { .. },
            SetInputAudioDsp { .. },
            SetBusVolume { .. },
            SetBusGainDb { .. },
            SetBusMute { .. },
            ToggleBusMute { .. },
            SetBusSolo { .. },
            SetBusSendToMaster { .. },
            SetBusDsp { .. },
            SetAudioDuckingConfig { .. },
            SetAudioDuckingEnabled { .. },
            SetLoudnessTarget { .. },
            ApplyInputAudioDspPreset { .. },
            ApplyBusAudioDspPreset { .. },
            SetHeadphones { .. },
            ConfigureOverlay { .. },
            ConfigureTransitionSlot { .. },
            ConfigureStinger { .. },
            SetTBarEffect { .. },
            SetProductionSettings(..),
            SetInputTextField { .. },
            SetInputImageField { .. },
            SetInputColorField { .. },
            SetInputFieldVisibility { .. },
            SetTitleConfig { .. },
            UpsertDataSource { .. },
            RemoveDataSource { .. },
            UpsertDataBinding { .. },
            RemoveDataBinding { .. },
            RundownAddCue { .. },
            RundownUpdateCue { .. },
            RundownRemoveCue { .. },
            RundownReorderCue { .. },
            RundownSetName { .. },
            RundownReplace { .. },
            RundownSetAutoAdvance { .. },
            RundownToggleAutoAdvance { .. },
            RundownSetAutoPreviewNext { .. },
            RundownSetCueSkipped { .. },
            SetCaptionConfig { .. },
            SetCaptionsEnabled { .. },
            SetDualCanvasConfig { .. },
            SetDualCanvasEnabled { .. },
            SetDualCanvasInputFraming { .. },
            ClearDualCanvasInputFraming { .. },
            SetDualCanvasSafeArea { .. },
            SetMultiviewConfig { .. },
            SetMultiviewLayout { .. },
            SetMultiviewCellOverride { .. },
            SetIsoAudioBuses { .. },
            SetIsoRecorderInputs { .. },
            SetReplayConfig { .. },
            SetVirtualCameraName { .. },
            SetExternalOutputSource { .. },
            SetFullscreenSource { .. },
            SetFullscreenMonitor { .. },
            SetDynamicInput { .. },
            SetDynamicValue { .. },
            SetCallReturnVideo { .. },
            SetCallReturnAudio { .. },
            SetCallVideoPreset { .. },
            SetCallRelayOnly { .. },
            SetAutoSwitchConfig { .. },
            SetAutoSwitchEnabled { .. },
            UpsertMacro { .. },
            RemoveMacro { .. },
            UpsertAutomationShortcut { .. },
            RemoveAutomationShortcut { .. },
            UpsertAutomationActivator { .. },
            RemoveAutomationActivator { .. },
            SetMidiOscSettings { .. },
            ReplaceAutomationConfig { .. },
        )
    }
}

#[derive(Debug, Clone)]
struct Edit {
    action: &'static str,
    before: Arc<StudioPreset>,
    after: Arc<StudioPreset>,
}

#[derive(Debug, Clone)]
pub(super) struct History {
    saved: Option<StudioPreset>,
    undo: VecDeque<Edit>,
    redo: VecDeque<Edit>,
}

fn checkpoint(state: &StudioSnapshot) -> StudioPreset {
    StudioPreset::from_snapshot(state, "", "")
}

impl History {
    pub(super) fn new(state: &StudioSnapshot) -> Self {
        Self {
            saved: Some(checkpoint(state)),
            undo: VecDeque::new(),
            redo: VecDeque::new(),
        }
    }

    pub(super) fn mark_saved(&mut self, state: &StudioSnapshot) {
        self.saved = Some(checkpoint(state));
    }

    pub(super) fn clear_saved_checkpoint(&mut self) {
        self.saved = None;
    }

    fn summary(&self) -> ConfigHistorySummary {
        ConfigHistorySummary {
            can_undo: !self.undo.is_empty(),
            can_redo: !self.redo.is_empty(),
            undo_depth: self.undo.len(),
            redo_depth: self.redo.len(),
            undo_action: self.undo.back().map(|edit| edit.action.into()),
            redo_action: self.redo.back().map(|edit| edit.action.into()),
        }
    }
}

impl StudioEngine {
    pub(super) fn config_checkpoint(&self) -> StudioPreset {
        checkpoint(&self.state)
    }

    pub(super) fn record_config_edit(&mut self, action: &'static str, before: StudioPreset) {
        let after = self.config_checkpoint();
        if before == after {
            return;
        }
        if self.history.undo.len() == MAX_UNDO_DEPTH {
            self.history.undo.pop_front();
        }
        self.history.undo.push_back(Edit {
            action,
            before: Arc::new(before),
            after: Arc::new(after),
        });
        self.history.redo.clear();
        self.state.history = self.history.summary();
    }

    /// Preview history restoration so hosts can protect routes opened outside the core.
    pub fn config_history_candidate(
        &self,
        undo: bool,
    ) -> Result<Option<StudioSnapshot>, CoreError> {
        let Some(edit) = (if undo {
            &self.history.undo
        } else {
            &self.history.redo
        })
        .back() else {
            return Ok(None);
        };
        let (from, to) = if undo {
            (&edit.after, &edit.before)
        } else {
            (&edit.before, &edit.after)
        };
        let candidate = restore(&self.state, from, to);
        protect(&self.state, &candidate)?;
        checkpoint(&candidate).validate().map_err(|_| {
            CoreError::Conflict("The configuration edit conflicts with the current studio.".into())
        })?;
        Ok(Some(candidate))
    }

    pub(super) fn apply_config_history(
        &mut self,
        undo: bool,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        let Some(candidate) = self.config_history_candidate(undo)? else {
            return Ok(());
        };
        let (source, destination) = if undo {
            (&mut self.history.undo, &mut self.history.redo)
        } else {
            (&mut self.history.redo, &mut self.history.undo)
        };
        let edit = source
            .pop_back()
            .expect("candidate requires a history entry");
        let action = edit.action;
        destination.push_back(edit);
        if self.state.captions.config != candidate.captions.config {
            tx.event(StudioEventKind::CaptionsUpdated);
        }
        if self.state.outputs.dual_canvas != candidate.outputs.dual_canvas {
            tx.event(StudioEventKind::DualCanvasUpdated);
        }
        let replay_changed = self.state.replay.config != candidate.replay.config;
        if self.state.audio.ducking != candidate.audio.ducking {
            tx.event(StudioEventKind::AudioDuckingUpdated);
        }
        if self.state.audio.loudness_target != candidate.audio.loudness_target {
            tx.event(StudioEventKind::LoudnessTargetUpdated);
        }
        let auto_changed = self.state.auto_switch.config != candidate.auto_switch.config;
        let automation_changed = self.state.automation != candidate.automation;
        let prev_auto = self.state.auto_switch.config.clone();
        self.state = candidate;
        if auto_changed {
            self.reconcile_auto_switch(&prev_auto, tx);
        }
        if automation_changed {
            tx.event(StudioEventKind::AutomationUpdated);
        }
        self.timers
            .playback
            .retain(|id, _| self.state.contains_input(*id));
        self.state.history = self.history.summary();
        tx.full_sync = true;
        tx.dirty();
        tx.clean = self
            .history
            .saved
            .as_ref()
            .is_some_and(|saved| matches_saved(&self.state, saved));
        tx.event(StudioEventKind::ConfigHistoryApplied {
            action: action.into(),
            undo,
        });
        if replay_changed {
            tx.event(StudioEventKind::ReplayStateChanged);
        }
        Ok(())
    }
}

fn matches_saved(state: &StudioSnapshot, saved: &StudioPreset) -> bool {
    let mut current = checkpoint(state);
    // Source probing may update this persisted compatibility field after a save.
    for input in &mut current.inputs {
        if let Some(old) = saved.inputs.iter().find(|old| old.id == input.id) {
            input.audio.has_audio = old.audio.has_audio;
        }
    }
    current == *saved
}

// Apply only fields changed by the edit. Commands outside the allowlist may
// legitimately have changed other persisted settings since the checkpoint.
macro_rules! patch {
    ($out:expr, $from:expr, $to:expr; $($field:ident),+ $(,)?) => {
        $(if PartialEq::ne(&$from.$field, &$to.$field) {
            $out.$field.clone_from(&$to.$field);
        })+
    };
}

fn restore(state: &StudioSnapshot, from: &StudioPreset, to: &StudioPreset) -> StudioSnapshot {
    let mut next = state.clone();
    patch!(next, from, to; production, transitions, audio, dynamic_slots, data_bindings, automation);
    patch!(next.replay, from.replay, to.replay; config);
    if from.captions != to.captions {
        next.captions.configure(to.captions.clone());
    }
    if from.auto_switch != to.auto_switch {
        // A manual-override Disarm is not part of history: keep the live arm
        // state unless the edit itself changed it.
        let armed = next.auto_switch.config.enabled;
        next.auto_switch.config.clone_from(&to.auto_switch);
        if from.auto_switch.enabled == to.auto_switch.enabled {
            next.auto_switch.config.enabled = armed;
        }
    }
    restore_rundown(&mut next.rundown, &from.rundown, &to.rundown);
    restore_inputs(&mut next, state, from, to);
    restore_routes(&mut next, from, to);
    restore_data(&mut next, from, to);
    if next
        .rundown
        .next_cue_id
        .is_some_and(|id| next.rundown.cue_by_id(id).is_none())
    {
        next.rundown.next_cue_id = None;
    }
    RundownState::refresh_health(&mut next);
    next
}

fn restore_rundown(
    state: &mut RundownState,
    from: &crate::RundownDefinition,
    to: &crate::RundownDefinition,
) {
    if from == to {
        return;
    }
    let definition = Arc::make_mut(&mut state.definition);
    patch!(definition, from, to; name, auto_advance_enabled, auto_preview_next);
    if from.cues != to.cues {
        definition.cues = to
            .cues
            .iter()
            .map(|cue| {
                let mut restored = cue.clone();
                if let Some(old) = from.cues.iter().find(|old| old.id == cue.id)
                    && old.skipped == cue.skipped
                    && let Some(live) = definition.cues.iter().find(|live| live.id == cue.id)
                {
                    // An operator's live Skip is independent of a definition edit.
                    restored.skipped = live.skipped;
                }
                restored
            })
            .collect();
    }
    state.show_planned_total_ms = definition.planned_total_ms();
}

fn patch_map<T: Clone + PartialEq>(
    out: &mut BTreeMap<String, T>,
    from: &BTreeMap<String, T>,
    to: &BTreeMap<String, T>,
) {
    for key in from.keys() {
        if !to.contains_key(key) {
            out.remove(key);
        }
    }
    for (key, value) in to {
        if from.get(key) != Some(value) {
            out.insert(key.clone(), value.clone());
        }
    }
}

fn restore_inputs(
    next: &mut StudioSnapshot,
    state: &StudioSnapshot,
    from: &StudioPreset,
    to: &StudioPreset,
) {
    let current = checkpoint(state);
    next.inputs = to.inputs.iter().map(|target| {
        let Some(live) = state.input_by_id(target.id) else {
            return Arc::new(preset_to_input(target.clone()));
        };
        let mut config = current.inputs.iter().find(|input| input.id == target.id)
            .expect("live input is in checkpoint").clone();
        if let Some(previous) = from.inputs.iter().find(|input| input.id == target.id) {
            patch!(config, previous, target; slot, title, short_title, category, source, ptz,
                transform, crop, fit_mode, chroma_key, luma_key, color_correction, layers, title_config);
            let (out, from, to) = (&mut config.dynamic_fields, &previous.dynamic_fields, &target.dynamic_fields);
            patch_map(&mut out.text, &from.text, &to.text);
            patch_map(&mut out.image, &from.image, &to.image);
            patch_map(&mut out.color, &from.color, &to.color);
            patch!(out, from, to; hidden_fields);
            patch!(config.playback, previous.playback, target.playback; loop_enabled, playback_rate,
                mark_in_ms, mark_out_ms, skip_segments, cues, auto_play_on_transition,
                auto_restart_on_transition, auto_pause_on_transition_out);
            patch!(config.audio, previous.audio, target.audio; volume, gain_db, balance,
                muted, solo, solo_pfl, auto_mix, buses, delay_ms, channel_mode, dsp);
        }
        let mut input = preset_to_input(config);
        input.playback.position_ms = live.playback.position_ms;
        input.playback.duration_ms = live.playback.duration_ms;
        input.playback.state = live.playback.state;
        input.playback.active_playlist_index = live.playback.active_playlist_index;
        input.audio.effective_on_air = live.audio.effective_on_air;
        input.health = live.health.clone();
        input.ptz_status = live.ptz_status.clone();
        Arc::new(input)
    }).collect();
    next.calls
        .retain(|id, _| to.inputs.iter().any(|input| input.id == *id));
    let exists = |id| to.inputs.iter().any(|input| input.id == id);
    for mix in &mut next.mixes {
        mix.preview = mix.preview.filter(|&id| exists(id));
    }
    for overlay in &mut next.overlays {
        overlay.last_input = overlay.last_input.filter(|&id| exists(id));
        if overlay.state == crate::OverlayState::Previewing
            && overlay.input.is_some_and(|id| !exists(id))
        {
            overlay.state = crate::OverlayState::Off;
            overlay.input = None;
        }
    }
}

fn restore_routes(next: &mut StudioSnapshot, from: &StudioPreset, to: &StudioPreset) {
    for (index, overlay) in next.overlays.iter_mut().enumerate() {
        let config = |preset: &StudioPreset| {
            preset
                .overlays
                .get(index)
                .or_else(|| {
                    preset
                        .extended_overlays
                        .iter()
                        .find(|config| config.channel.index() == index)
                })
                .cloned()
                .unwrap_or_else(|| {
                    crate::preset::overlay_preset(&crate::OverlayChannelState::new(overlay.channel))
                })
        };
        let (before, after) = (config(from), config(to));
        patch!(overlay, before, after; effect, duration_ms, is_stinger, stinger_slot, layout, auto_off_ms);
    }
    let (before, after) = (&from.outputs_config, &to.outputs_config);
    patch!(next.outputs, before, after; multiview);
    let v = &mut next.outputs.dual_canvas;
    patch!(v, before.dual_canvas, after.dual_canvas; enabled,width,height,follow_main_program,default_fit_mode,overlay_mask,safe_area,input_framings);
    if v.program_input == before.dual_canvas.program_input {
        v.program_input = after.dual_canvas.program_input;
    }
    v.program_input = v
        .program_input
        .filter(|id| next.inputs.iter().any(|i| i.id == *id));
    patch!(next.outputs.iso_recorder, before, after; audio_buses, per_input_audio_buses);
    if before.iso_recorder_inputs != after.iso_recorder_inputs {
        next.outputs
            .iso_recorder
            .selected_inputs
            .clone_from(&after.iso_recorder_inputs);
    }
    if before.external_source != after.external_source {
        next.outputs.external.source = after.external_source;
    }
    patch!(next.outputs.external, before, after; virtual_camera_name);
    let fs = &mut next.outputs.fullscreen;
    if before.fullscreen_source_1 != after.fullscreen_source_1 {
        fs.source_1 = after.fullscreen_source_1;
    }
    if before.fullscreen_source_2 != after.fullscreen_source_2 {
        fs.source_2 = after.fullscreen_source_2;
    }
    if before.fullscreen_monitor_1 != after.fullscreen_monitor_1 {
        fs.monitor_1 = after.fullscreen_monitor_1;
    }
    if before.fullscreen_monitor_2 != after.fullscreen_monitor_2 {
        fs.monitor_2 = after.fullscreen_monitor_2;
    }
}

fn restore_data(next: &mut StudioSnapshot, from: &StudioPreset, to: &StudioPreset) {
    if from.data_sources == to.data_sources {
        return;
    }
    next.data_sources = to
        .data_sources
        .iter()
        .map(|target| {
            let Some(mut live) = next
                .data_sources
                .iter()
                .find(|source| source.id == target.id)
                .cloned()
            else {
                return target.clone().into();
            };
            if let Some(previous) = from
                .data_sources
                .iter()
                .find(|source| source.id == target.id)
            {
                patch!(live, previous, target; name, enabled, kind, selected_row);
            }
            live
        })
        .collect();
}

impl StudioSnapshot {
    /// Whether restoration removes an input, replaces its source, or drops a visible layer.
    #[must_use]
    pub fn history_breaks_input(&self, candidate: &Self, id: InputId) -> bool {
        self.input_by_id(id).is_some_and(|live| {
            candidate.input_by_id(id).is_none_or(|next| {
                next.source != live.source
                    || live
                        .layers
                        .slots
                        .iter()
                        .flatten()
                        .filter(|layer| layer.visible)
                        .any(|old| {
                            !next
                                .layers
                                .slots
                                .iter()
                                .flatten()
                                .any(|layer| layer.visible && layer.source == old.source)
                        })
            })
        })
    }
}

fn protect(state: &StudioSnapshot, next: &StudioSnapshot) -> Result<(), CoreError> {
    let conflict = || {
        CoreError::Conflict(
            "ProtectedOutputs: configuration history would disrupt a live output.".into(),
        )
    };
    let o = &state.outputs;
    let n = &next.outputs;
    state.protect_dual_canvas(&n.dual_canvas)?;
    if (state.production != next.production
        && (state.has_protected_output()
            || state
                .inputs
                .iter()
                .any(|input| state.input_feeds_output(input.id))))
        || (o.iso_recorder.active && o.iso_recorder != n.iso_recorder)
        || (o.external.active && o.external != n.external)
        || (o.fullscreen.active
            && (o.fullscreen.source_1 != n.fullscreen.source_1
                || o.fullscreen.monitor_1 != n.fullscreen.monitor_1))
        || (o.fullscreen.output_2_active
            && (o.fullscreen.source_2 != n.fullscreen.source_2
                || o.fullscreen.monitor_2 != n.fullscreen.monitor_2))
        || (state.replay.recording && capture_changed(&state.replay.config, &next.replay.config))
        || state.replay.return_input_id.is_some_and(|id| {
            state
                .replay
                .channels
                .iter()
                .any(|channel| channel.auto_return_armed)
                && state.history_breaks_input(next, id)
        })
    {
        return Err(conflict());
    }
    for (live, restored) in state.overlays.iter().zip(&next.overlays) {
        if live.is_active()
            && (crate::preset::overlay_preset(live) != crate::preset::overlay_preset(restored)
                || (live.is_stinger && stinger_changed(state, next, live.stinger_slot)))
        {
            return Err(conflict());
        }
    }
    for mix in MixId::ALL {
        if let Some(transition) = &state.mix(mix).active_transition
            && stinger_changed(state, next, transition.kind.stinger_slot())
        {
            return Err(conflict());
        }
    }
    if state.inputs.iter().any(|input| {
        (state.input_feeds_output(input.id)
            && (!next.input_feeds_output(input.id) || state.history_breaks_input(next, input.id)))
            || ((o.recording.active || o.streaming.any_active())
                && state.input_feeds_audio_bus(input.id, crate::AudioBusId::Master)
                && state.history_breaks_input(next, input.id))
    }) {
        return Err(conflict());
    }
    if state.rundown.is_active()
        && state
            .rundown
            .active_cue_id
            .is_some_and(|id| next.rundown.cue_by_id(id).is_none())
    {
        return Err(CoreError::Conflict(
            "Configuration history would remove the active rundown cue.".into(),
        ));
    }
    Ok(())
}

fn stinger_changed(
    state: &StudioSnapshot,
    next: &StudioSnapshot,
    slot: Option<crate::StingerSlot>,
) -> bool {
    slot.is_some_and(|slot| state.transitions.stinger(slot) != next.transitions.stinger(slot))
}

fn capture_changed(old: &crate::ReplayConfig, new: &crate::ReplayConfig) -> bool {
    old.camera_inputs != new.camera_inputs
        || old.storage_mode != new.storage_mode
        || old.capture_profile != new.capture_profile
        || old.min_free_disk_mb != new.min_free_disk_mb
        || (1_u8..=4).any(|camera| {
            old.storage_directory_for_camera(camera) != new.storage_directory_for_camera(camera)
        })
}
