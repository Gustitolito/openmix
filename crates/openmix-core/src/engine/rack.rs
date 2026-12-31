//! Input rack management: add, duplicate, remove (with cascading cleanup),
//! reorder, rename, and categorize.

use std::sync::Arc;

use crate::audio::InputAudioState;
use crate::call::CallSourceConfig;
use crate::command::CoreCommand;
use crate::error::CoreError;
use crate::event::{AudioControlDelta, StudioEventKind};
use crate::graph;
use crate::ids::{InputId, MixId, SlotNumber};
use crate::input::{
    InputCategory, InputDynamicFields, InputKind, InputRecord, InputSourceConfig, PlaybackState,
    SourceHealth,
};
use crate::outputs::OutputRoutingSource;
use crate::overlay::OverlayState;
use crate::visual::{
    AspectFitMode, ChromaKeyConfig, ColorCorrectionConfig, CropRect, LayerStack, LumaKeyConfig,
    Transform2D3D,
};

use super::tx::Tx;
use super::{Dispatch, StudioEngine};

/// Parameters of `CoreCommand::AddInput`.
struct NewInput {
    id: Option<InputId>,
    title: String,
    short_title: Option<String>,
    category: InputCategory,
    source: InputSourceConfig,
    insert_at: Option<SlotNumber>,
    auto_assign_bus: bool,
}

/// `"Input {slot}"` when `title` is blank, otherwise `title`.
fn sanitize_title(title: String, slot: SlotNumber) -> String {
    if title.trim().is_empty() {
        format!("Input {slot}")
    } else {
        title
    }
}

/// `short_title` when non-blank, otherwise `title`.
fn sanitize_short_title(short_title: Option<String>, title: &str) -> String {
    match short_title {
        Some(short) if !short.trim().is_empty() => short,
        _ => title.to_owned(),
    }
}

fn slot_count(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

impl StudioEngine {
    pub(super) fn dispatch_rack(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::AddInput {
                id,
                title,
                short_title,
                category,
                source,
                insert_at,
                auto_assign_bus,
            } => self.add_input(
                NewInput {
                    id,
                    title,
                    short_title,
                    category,
                    source,
                    insert_at,
                    auto_assign_bus,
                },
                tx,
            )?,
            CoreCommand::DuplicateInput {
                source,
                new_id,
                title,
            } => self.duplicate_input(source, new_id, title, tx)?,
            CoreCommand::RemoveInput { id } => self.remove_input(id, tx)?,
            CoreCommand::ReorderInput { id, new_slot } => self.reorder_input(id, new_slot, tx)?,
            CoreCommand::RenameInput {
                id,
                title,
                short_title,
            } => {
                let index = self.require_input(id)?;
                let title = sanitize_title(title, self.state.inputs[index].slot);
                let short_title = sanitize_short_title(short_title, &title);
                self.update_input_config(id, tx, |r| {
                    r.title = title;
                    r.short_title = short_title;
                })?;
            }
            CoreCommand::SetInputCategory { id, category } => {
                self.update_input_config(id, tx, |r| r.category = category)?;
            }
            CoreCommand::SetCallReturnVideo { id, source } => {
                self.require_call(id)?;
                if let OutputRoutingSource::Input(target) = source {
                    self.require_input(target)?;
                }
                self.update_call(id, tx, |config| config.return_video = source)?;
            }
            CoreCommand::SetCallReturnAudio { id, audio } => {
                self.update_call(id, tx, |config| config.return_audio = audio)?;
            }
            CoreCommand::SetCallVideoPreset { id, preset } => {
                self.update_call(id, tx, |config| config.return_video_preset = preset)?;
            }
            CoreCommand::SetCallRelayOnly { id, relay_only } => {
                self.update_call(id, tx, |config| config.relay_only = relay_only)?;
            }
            CoreCommand::ReportCallStatus { id, status } => {
                self.require_call(id)?;
                if self.state.calls.get(&id) != Some(&status) {
                    self.state.calls.insert(id, status);
                    tx.touch();
                }
            }
            other => return Ok(Dispatch::Unhandled(other)),
        }
        Ok(Dispatch::Handled)
    }

    fn require_call(&self, id: InputId) -> Result<(), CoreError> {
        let index = self.require_input(id)?;
        if self.state.inputs[index].kind() != InputKind::Call {
            return Err(CoreError::InvalidOperation(format!(
                "input {id} is not a Call input"
            )));
        }
        Ok(())
    }

    fn update_call(
        &mut self,
        id: InputId,
        tx: &mut Tx,
        update: impl FnOnce(&mut CallSourceConfig),
    ) -> Result<(), CoreError> {
        self.require_call(id)?;
        self.update_input_config(id, tx, |record| {
            if let InputSourceConfig::Call(config) = &mut record.source {
                update(config);
            }
        })
    }

    /// Validates a source configuration for an input with id `owner`.
    fn validate_source(&self, owner: InputId, source: &InputSourceConfig) -> Result<(), CoreError> {
        source.validate()?;
        if matches!(source, InputSourceConfig::Replay(_))
            && self
                .state
                .inputs
                .iter()
                .any(|i| i.id != owner && i.source == *source)
        {
            return Err(CoreError::Validation(
                "replay channel already assigned to an input".into(),
            ));
        }
        if let Some(target) = source.virtual_source() {
            if target == owner {
                return Err(CoreError::LayerCycleDetected {
                    parent: owner,
                    target,
                });
            }
            self.require_input(target)?;
            graph::check_attach(&self.state.inputs, owner, target)?;
        }
        if let InputSourceConfig::Call(config) = source
            && let OutputRoutingSource::Input(target) = config.return_video
            && target != owner
        {
            self.require_input(target)?;
        }
        Ok(())
    }

    fn add_input(&mut self, new: NewInput, tx: &mut Tx) -> Result<(), CoreError> {
        let id = new.id.unwrap_or_default();
        if self.state.contains_input(id) {
            return Err(CoreError::DuplicateInputId(id));
        }
        let count = self.state.inputs.len();
        let max = slot_count(count).saturating_add(1);
        let index = match new.insert_at {
            Some(slot) if slot.get() > max => {
                return Err(CoreError::SlotOutOfRange {
                    slot: slot.get(),
                    max,
                });
            }
            Some(slot) => slot.index(),
            None => count,
        };
        self.validate_source(id, &new.source)?;

        let slot = SlotNumber::from_index(index).unwrap_or(SlotNumber::FIRST);
        let title = sanitize_title(new.title, slot);
        let short_title = sanitize_short_title(new.short_title, &title);
        let kind = new.source.kind();
        let record = InputRecord {
            id,
            slot,
            title,
            short_title,
            category: new.category,
            playback: PlaybackState::for_source(&new.source),
            ptz: None,
            ptz_status: crate::PtzRuntimeStatus::default(),
            source: new.source,
            health: SourceHealth::Ready,
            transform: Transform2D3D::default(),
            crop: CropRect::default(),
            fit_mode: AspectFitMode::default(),
            chroma_key: ChromaKeyConfig::default(),
            luma_key: LumaKeyConfig::default(),
            color_correction: ColorCorrectionConfig::default(),
            layers: LayerStack::default(),
            dynamic_fields: InputDynamicFields::default(),
            title_config: crate::TitleConfig::default(),
            audio: InputAudioState::for_kind(kind),
        };
        self.state.inputs.insert(index, Arc::new(record));
        if kind == InputKind::Call {
            self.state.calls.entry(id).or_default();
        }
        self.renumber_slots(index);

        if new.auto_assign_bus {
            let main = self.mix_mut(MixId::Main);
            if count == 0 && main.program.is_none() {
                main.program = Some(id);
            } else if main.preview.is_none() && main.active_transition.is_none() {
                main.preview = Some(id);
            }
        }
        tx.event(StudioEventKind::InputAdded { id, slot });
        tx.added_inputs.push(id);
        tx.dirty();
        Ok(())
    }

    fn duplicate_input(
        &mut self,
        source: InputId,
        new_id: Option<InputId>,
        title: Option<String>,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        let original = Arc::clone(&self.state.inputs[self.require_input(source)?]);
        let id = new_id.unwrap_or_default();
        if self.state.contains_input(id) {
            return Err(CoreError::DuplicateInputId(id));
        }
        let index = self.state.inputs.len();
        let slot = SlotNumber::from_index(index).unwrap_or(SlotNumber::FIRST);
        let title = match title {
            Some(title) if !title.trim().is_empty() => title,
            _ => format!("{} Copy", original.title),
        };
        self.validate_source(id, &original.source)?;
        let mut record = InputRecord::clone(&original);
        record.id = id;
        record.slot = slot;
        record.short_title.clone_from(&title);
        record.title = title;
        record.playback.reset_ephemeral(&record.source);
        record.health = SourceHealth::Ready;
        record.ptz_status = crate::PtzRuntimeStatus::default();
        record.audio.effective_on_air = false;
        if record.kind() == InputKind::Call {
            self.state.calls.entry(id).or_default();
        }
        self.state.inputs.push(Arc::new(record));
        tx.event(StudioEventKind::InputAdded { id, slot });
        tx.added_inputs.push(id);
        tx.dirty();
        Ok(())
    }

    fn reorder_input(
        &mut self,
        id: InputId,
        new_slot: SlotNumber,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        let from = self.require_input(id)?;
        let max = slot_count(self.state.inputs.len());
        if new_slot.get() > max {
            return Err(CoreError::SlotOutOfRange {
                slot: new_slot.get(),
                max,
            });
        }
        let to = new_slot.index();
        if from == to {
            return Ok(());
        }
        let from_slot = self.state.inputs[from].slot;
        let record = self.state.inputs.remove(from);
        self.state.inputs.insert(to, record);
        self.renumber_slots(from.min(to));
        tx.event(StudioEventKind::InputReordered {
            id,
            from_slot,
            to_slot: new_slot,
        });
        tx.dirty();
        Ok(())
    }

    /// Re-establishes contiguous `1..=N` slot numbers from `start` onward.
    fn renumber_slots(&mut self, start: usize) {
        for index in start..self.state.inputs.len() {
            let Some(slot) = SlotNumber::from_index(index) else {
                continue;
            };
            if self.state.inputs[index].slot != slot {
                Arc::make_mut(&mut self.state.inputs[index]).slot = slot;
            }
        }
    }

    /// Removes an input and atomically clears every reference to it.
    fn remove_input(&mut self, id: InputId, tx: &mut Tx) -> Result<(), CoreError> {
        let index = self.require_input(id)?;
        if self.state.vertical_live()
            && self
                .state
                .input_feeds_route(id, crate::OutputRoutingSource::VerticalProgram)
        {
            return Err(CoreError::Conflict(
                "ProtectedOutputs: input feeds vertical program.".into(),
            ));
        }
        if self.state.has_protected_output() && self.state.input_feeds_output(id) {
            return Err(CoreError::ProtectedInput);
        }
        let former_slot = self.state.inputs[index].slot;

        let r = &mut self.state.replay;
        for input in r
            .config
            .camera_inputs
            .iter_mut()
            .chain(std::iter::once(&mut r.return_input_id))
        {
            if *input == Some(id) {
                *input = None;
                tx.event(StudioEventKind::ReplayStateChanged);
            }
        }
        if r.config.camera_inputs == [None; 4] {
            r.recording = false;
        }
        self.detach_from_mixes(id, tx);
        self.detach_from_overlays(id, tx);
        self.detach_from_inputs(id, tx);
        for (slot, input) in crate::ids::DynamicSlot::ALL
            .iter()
            .zip(self.state.dynamic_slots.inputs.iter_mut())
        {
            if *input == Some(id) {
                *input = None;
                tx.event(StudioEventKind::DynamicSlotChanged {
                    dynamic_slot: *slot,
                });
            }
        }
        for stinger in self.state.transitions.stored_stingers_mut() {
            if stinger.input_id == Some(id) {
                stinger.input_id = None;
            }
        }
        self.state.transitions.canonicalize_extended_stingers();
        if self.state.captions.config.audio_source == crate::CaptionAudioSource::Input(id) {
            self.state.captions.config.audio_source = crate::CaptionAudioSource::Master;
            tx.event(StudioEventKind::CaptionsUpdated);
        }
        self.detach_from_outputs_and_automation(id, tx);

        self.state.inputs.remove(index);
        self.state.calls.remove(&id);
        self.state.data_bindings.retain(|b| b.input_id != id);
        self.renumber_slots(index);
        self.timers.playback.remove(&id);
        tx.event(StudioEventKind::InputRemoved { id, former_slot });
        tx.audio(AudioControlDelta::InputRemoved { id });
        let endpoint = crate::AudioDuckEndpoint::Input(id);
        let rules = &mut self.state.audio.ducking.rules;
        let count = rules.len();
        rules.retain(|r| r.source != endpoint && r.target != endpoint);
        if rules.len() != count {
            self.ducking_changed(tx);
        }
        tx.dirty();
        Ok(())
    }

    fn detach_from_outputs_and_automation(&mut self, id: InputId, tx: &mut Tx) {
        let outputs = &mut self.state.outputs;
        outputs
            .iso_recorder
            .selected_inputs
            .retain(|input| *input != id);
        if outputs
            .iso_recorder
            .per_input_audio_buses
            .remove(&id.to_string())
            .is_some()
        {
            tx.event(StudioEventKind::IsoAudioBusesUpdated);
        }
        let vertical = &mut outputs.dual_canvas;
        let removed = vertical.input_framings.remove(&id.to_string()).is_some();
        if removed || vertical.program_input == Some(id) {
            vertical.program_input = vertical.program_input.filter(|&input| input != id);
            tx.event(StudioEventKind::DualCanvasUpdated);
        }
        self.auto_machine.on_input_removed(id);
        let prev_auto = self.state.auto_switch.config.clone();
        if self.state.auto_switch.config.prune_input(id) {
            self.reconcile_auto_switch(&prev_auto, tx);
        }
        if self.state.automation.prune_input(id) {
            tx.event(StudioEventKind::AutomationUpdated);
        }
        let outputs = &mut self.state.outputs;
        let overrides = &mut outputs.multiview.cell_overrides;
        let old_len = overrides.len();
        overrides.retain(|_, source| *source != crate::MultiviewCellSource::Input(id));
        if overrides.len() != old_len {
            tx.event(StudioEventKind::MultiviewConfigUpdated);
        }
        for source in [
            &mut outputs.external.source,
            &mut outputs.fullscreen.source_1,
            &mut outputs.fullscreen.source_2,
        ] {
            if *source == OutputRoutingSource::Input(id) {
                *source = OutputRoutingSource::Program;
            }
        }
    }

    fn detach_from_mixes(&mut self, id: InputId, tx: &mut Tx) {
        for mix in MixId::ALL {
            let involved = self
                .state
                .mix(mix)
                .active_transition
                .as_ref()
                .is_some_and(|t| t.from == Some(id) || t.to == Some(id));
            if involved {
                self.cancel_active_transition(mix, tx);
            }
            let bus = self.mix_mut(mix);
            if bus.program == Some(id) {
                bus.program = None;
                tx.tally(mix);
            }
            if bus.preview == Some(id) {
                bus.preview = None;
                tx.tally(mix);
            }
        }
    }

    fn detach_from_overlays(&mut self, id: InputId, tx: &mut Tx) {
        for index in 0..self.state.overlays.len() {
            let overlay = &mut self.state.overlays[index];
            if overlay.input == Some(id) {
                overlay.state = OverlayState::Off;
                overlay.input = None;
                overlay.pending_input = None;
                overlay.progress = 0.0;
                overlay.elapsed_on_air_ms = 0;
                overlay.zoomed = false;
                self.timers.overlay_on_air_us[index] = 0;
                self.emit_overlay_state(index, tx);
            }
            let overlay = &mut self.state.overlays[index];
            if overlay.pending_input == Some(id) {
                overlay.pending_input = None;
                tx.touch();
            }
            if overlay.last_input == Some(id) {
                overlay.last_input = None;
                tx.touch();
            }
        }
    }

    /// Clears layer references and downgrades `Virtual` inputs sourcing `id`.
    fn detach_from_inputs(&mut self, id: InputId, tx: &mut Tx) {
        for index in 0..self.state.inputs.len() {
            let record = &self.state.inputs[index];
            if record.id == id {
                continue;
            }
            let references_layer = record.layers.slots.iter().flatten().any(|l| l.source == id);
            let virtual_of_removed = record.source.virtual_source() == Some(id);
            let call_return_of_removed = matches!(&record.source, InputSourceConfig::Call(config)
                if config.return_video == OutputRoutingSource::Input(id));
            if !references_layer && !virtual_of_removed && !call_return_of_removed {
                continue;
            }
            let parent = record.id;
            let had_audio = record.audio.has_audio;
            self.modify_input_at(index, |r| {
                for slot in &mut r.layers.slots {
                    if slot.as_ref().is_some_and(|layer| layer.source == id) {
                        *slot = None;
                    }
                }
                if virtual_of_removed {
                    r.source = InputSourceConfig::Blank;
                    r.playback.reset_ephemeral(&r.source);
                    r.audio.has_audio = false;
                }
                if call_return_of_removed && let InputSourceConfig::Call(config) = &mut r.source {
                    config.return_video = OutputRoutingSource::Program;
                }
            });
            if virtual_of_removed && had_audio {
                tx.input_audio(parent);
            }
            tx.event(StudioEventKind::InputUpdated { id: parent });
        }
    }
}
