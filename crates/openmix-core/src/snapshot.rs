//! Immutable point-in-time view of the studio control plane plus query helpers
//! (lookup, target resolution, tally, AFV eligibility).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::audio::AudioControlState;
use crate::call::CallRuntimeStatus;
use crate::ids::{InputId, InputTarget, MixId, OverlayChannel, ProductionSettings, SlotNumber};
use crate::input::InputRecord;
use crate::outputs::{DynamicSlotsState, OutputsState};
use crate::overlay::{OverlayChannelState, OverlayState};
use crate::switcher::{MixBusState, OverlayMask, TallyState, TransitionBankState};

/// Available configuration history in the current session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigHistorySummary {
    pub can_undo: bool,
    pub can_redo: bool,
    pub undo_depth: usize,
    pub redo_depth: usize,
    pub undo_action: Option<String>,
    pub redo_action: Option<String>,
}

/// Immutable point-in-time read-only view of the entire studio control plane.
/// Wrapped in `Arc<StudioSnapshot>` for lock-free sharing across UI, API, and Compositor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StudioSnapshot {
    #[serde(default)]
    pub captions: crate::CaptionState,
    #[serde(default)]
    pub replay: crate::ReplayState,
    #[serde(default)]
    pub history: ConfigHistorySummary,
    pub revision: u64,
    /// Local generation for runtime resources which must not follow a preset swap.
    #[serde(skip)]
    pub session_revision: u64,
    pub clock_us: u64,
    pub preset_dirty: bool,
    pub production: ProductionSettings,
    /// Ordered by `SlotNumber` `1..=N`. Each record is `Arc`-wrapped for O(1) structural
    /// sharing across snapshot revisions when only unrelated state mutates.
    pub inputs: Vec<Arc<InputRecord>>,
    #[serde(default)]
    pub data_sources: Vec<crate::DataSourceRecord>,
    #[serde(default)]
    pub data_bindings: Vec<crate::DataFieldBinding>,
    /// Indexed by `MixId as usize` (`0..=3`).
    pub mixes: [MixBusState; 4],
    /// Indexed by `OverlayChannel::index()`.
    pub overlays: [OverlayChannelState; 8],
    pub transitions: TransitionBankState,
    pub audio: AudioControlState,
    pub outputs: OutputsState,
    pub dynamic_slots: DynamicSlotsState,
    /// Live Call telemetry, excluded from studio presets.
    #[serde(default)]
    pub calls: BTreeMap<InputId, CallRuntimeStatus>,
    /// Live show rundown definition and ephemeral execution state.
    #[serde(default)]
    pub rundown: crate::RundownState,
    /// Voice-activity director configuration and coarse status.
    #[serde(default)]
    pub auto_switch: crate::AutoSwitchState,
    /// Persisted multi-step macros, shortcuts, activators, and MIDI/OSC settings.
    #[serde(default, skip_serializing_if = "crate::AutomationConfig::is_default")]
    pub automation: crate::AutomationConfig,
}

impl StudioSnapshot {
    /// A clean studio: empty rack, default buses, transitions, and outputs.
    #[must_use]
    pub fn new(production: ProductionSettings) -> Self {
        Self {
            revision: 0,
            history: ConfigHistorySummary::default(),
            session_revision: 0,
            clock_us: 0,
            preset_dirty: false,
            production,
            inputs: Vec::new(),
            data_sources: Vec::new(),
            replay: crate::ReplayState::default(),
            data_bindings: Vec::new(),
            mixes: MixId::ALL.map(MixBusState::new),
            overlays: OverlayChannel::ALL.map(OverlayChannelState::new),
            transitions: TransitionBankState::default(),
            audio: AudioControlState::default(),
            outputs: OutputsState::default(),
            dynamic_slots: DynamicSlotsState::default(),
            calls: BTreeMap::new(),
            captions: crate::CaptionState::default(),
            rundown: crate::RundownState::default(),
            auto_switch: crate::AutoSwitchState::default(),
            automation: crate::AutomationConfig::default(),
        }
    }

    /// A channel's independent quad monitor is needed by the desktop or `MultiView`.
    #[must_use]
    pub fn wants_replay_quad(&self, channel: crate::ReplayChannel) -> bool {
        self.replay.channels[channel.index()].quad_view
            || self
                .outputs
                .multiview
                .cell_overrides
                .values()
                .any(|source| *source == crate::MultiviewCellSource::ReplayQuad(channel))
    }

    /// State of the given mix bus.
    #[must_use]
    pub fn mix(&self, mix: MixId) -> &MixBusState {
        &self.mixes[mix.index()]
    }

    /// State of the given overlay channel.
    #[must_use]
    pub fn overlay(&self, channel: OverlayChannel) -> &OverlayChannelState {
        &self.overlays[channel.index()]
    }

    /// 0-based rack index of an input.
    #[must_use]
    pub fn input_index(&self, id: InputId) -> Option<usize> {
        self.inputs.iter().position(|record| record.id == id)
    }

    /// True when the rack contains `id`.
    #[must_use]
    pub fn contains_input(&self, id: InputId) -> bool {
        self.input_index(id).is_some()
    }

    /// Looks up an input by id.
    #[must_use]
    pub fn input_by_id(&self, id: InputId) -> Option<&InputRecord> {
        self.inputs
            .iter()
            .find(|record| record.id == id)
            .map(AsRef::as_ref)
    }

    /// Looks up an input by its 1-based rack slot (O(1)).
    #[must_use]
    pub fn input_by_slot(&self, slot: SlotNumber) -> Option<&InputRecord> {
        self.inputs.get(slot.index()).map(AsRef::as_ref)
    }

    /// Resolves a typed target against the given mix bus.
    #[must_use]
    pub fn resolve_target(&self, target: &InputTarget, mix: MixId) -> Option<InputId> {
        match target {
            InputTarget::Id(id) => self.contains_input(*id).then_some(*id),
            InputTarget::Slot(slot) => self.input_by_slot(*slot).map(|record| record.id),
            InputTarget::Active => self.mix(mix).program,
            InputTarget::Preview => self.mix(mix).preview,
            InputTarget::Title(title) => self.find_by_title(title),
            InputTarget::Dynamic(slot) => self
                .dynamic_slots
                .input(*slot)
                .filter(|id| self.contains_input(*id)),
        }
    }

    /// Resolves an untyped wire reference using the deterministic order:
    /// `""`/`"0"` Preview, `"-1"` Program, UUID, 1-based slot, exact title, then
    /// case-insensitive title (lowest slot wins on ties).
    #[must_use]
    pub fn resolve_input_ref(&self, raw: &str, mix: MixId) -> Option<InputId> {
        if raw.is_empty() || raw == "0" {
            return self.mix(mix).preview;
        }
        if raw == "-1" {
            return self.mix(mix).program;
        }
        if let Ok(uuid) = Uuid::parse_str(raw) {
            let id = InputId(uuid);
            if self.contains_input(id) {
                return Some(id);
            }
        }
        if let Ok(number) = raw.parse::<u32>()
            && let Some(record) = SlotNumber::new(number).and_then(|slot| self.input_by_slot(slot))
        {
            return Some(record.id);
        }
        self.find_by_title(raw)
    }

    /// Exact (case-sensitive) then case-insensitive match on `title` / `short_title`,
    /// iterating in slot order so the lowest slot wins on ties.
    fn find_by_title(&self, raw: &str) -> Option<InputId> {
        self.inputs
            .iter()
            .find(|record| record.title == raw || record.short_title == raw)
            .or_else(|| {
                let needle = raw.to_lowercase();
                self.inputs.iter().find(|record| {
                    record.title.to_lowercase() == needle
                        || record.short_title.to_lowercase() == needle
                })
            })
            .map(|record| record.id)
    }

    /// Inputs directly visible on the Main Program output: Main Program, both sides of an
    /// active Main transition, and inputs on overlays in `TransitionIn | OnAir | TransitionOut`.
    pub(crate) fn main_output_roots(&self) -> Vec<InputId> {
        let main = self.mix(MixId::Main);
        let mut roots: Vec<InputId> = main.program.into_iter().collect();
        if let Some(transition) = &main.active_transition {
            roots.extend(transition.from);
            roots.extend(transition.to);
        }
        roots.extend(
            self.overlays
                .iter()
                .filter(|overlay| overlay.is_active())
                .filter_map(|overlay| overlay.input),
        );
        roots
    }

    /// Expands `roots` through visible `LayerConfig`s recursively.
    pub(crate) fn expand_visible_layers(&self, roots: Vec<InputId>) -> BTreeSet<InputId> {
        let mut visited: BTreeSet<InputId> = BTreeSet::new();
        let mut stack = roots;
        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            if let Some(record) = self.input_by_id(id) {
                stack.extend(
                    record
                        .layers
                        .slots
                        .iter()
                        .flatten()
                        .filter(|layer| layer.visible)
                        .map(|layer| layer.source),
                );
            }
        }
        visited
    }

    /// Every input that is AFV-eligible (on Main Program, an active Main transition,
    /// an active overlay, or a visible layer of any of those, recursively).
    #[must_use]
    pub fn afv_eligible_inputs(&self) -> BTreeSet<InputId> {
        self.expand_visible_layers(self.main_output_roots())
    }

    fn program_roots(&self) -> Vec<InputId> {
        let mut roots = self.main_output_roots();
        let config = &self.outputs.dual_canvas;
        if config.enabled && !config.follow_main_program {
            roots.extend(config.program_input);
        }
        roots
    }

    /// Inputs whose tally is `Program`.
    #[must_use]
    pub fn tally_program_set(&self) -> BTreeSet<InputId> {
        let roots = self.program_roots();
        if self.production.tally_includes_layers {
            self.expand_visible_layers(roots)
        } else {
            roots.into_iter().collect()
        }
    }

    /// Inputs whose tally is `Preview` before applying `Program` precedence.
    #[must_use]
    pub fn tally_preview_set(&self) -> BTreeSet<InputId> {
        self.mix(MixId::Main)
            .preview
            .into_iter()
            .chain(
                self.overlays
                    .iter()
                    .filter(|overlay| overlay.state == OverlayState::Previewing)
                    .filter_map(|overlay| overlay.input),
            )
            .collect()
    }

    /// Tally of one input on the Main mix (`Program > Preview > Off`).
    #[must_use]
    pub fn tally_for_input(&self, id: InputId) -> TallyState {
        if self.tally_program_set().contains(&id) {
            TallyState::Program
        } else if self.tally_preview_set().contains(&id) {
            TallyState::Preview
        } else {
            TallyState::Off
        }
    }

    /// Overlay channels currently displaying `id` (any non-`Off` state).
    #[must_use]
    pub fn overlay_mask_for_input(&self, id: InputId) -> OverlayMask {
        const BITS: [OverlayMask; 8] = [
            OverlayMask::OVERLAY_1,
            OverlayMask::OVERLAY_2,
            OverlayMask::OVERLAY_3,
            OverlayMask::OVERLAY_4,
            OverlayMask::OVERLAY_5,
            OverlayMask::OVERLAY_6,
            OverlayMask::OVERLAY_7,
            OverlayMask::OVERLAY_8,
        ];
        self.overlays
            .iter()
            .zip(BITS)
            .filter(|(overlay, _)| overlay.state != OverlayState::Off && overlay.input == Some(id))
            .fold(OverlayMask::empty(), |mask, (_, bit)| mask | bit)
    }

    /// ASCII tally digits (`'0'`, `'1'`, `'2'`) ordered by `SlotNumber` `1..=N`.
    #[must_use]
    pub fn tally_string(&self) -> String {
        let program = self.tally_program_set();
        let preview = self.tally_preview_set();
        self.inputs
            .iter()
            .map(|record| {
                if program.contains(&record.id) {
                    TallyState::Program.as_char()
                } else if preview.contains(&record.id) {
                    TallyState::Preview.as_char()
                } else {
                    TallyState::Off.as_char()
                }
            })
            .collect()
    }

    /// True when `id` is visible on any mix output (Program or an active transition),
    /// on an active overlay, or inside a visible layer of any of those.
    #[must_use]
    pub fn is_visible_on_any_output(&self, id: InputId) -> bool {
        let mut roots = self.program_roots();
        for mix in &self.mixes[1..] {
            roots.extend(mix.program);
            if let Some(transition) = &mix.active_transition {
                roots.extend(transition.from);
                roots.extend(transition.to);
            }
        }
        self.expand_visible_layers(roots).contains(&id)
    }
}
