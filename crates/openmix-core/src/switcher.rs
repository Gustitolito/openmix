//! Switcher buses, Fade-to-Black, tally, transition bank, and T-Bar data model.

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::ids::{InputId, MixId, StingerSlot, TransitionSlotIndex};
use crate::validate::{MAX_DURATION_MS, duration_ms, float_range, int_range};

/// One Mix/Effects switcher bus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MixBusState {
    pub id: MixId,
    pub program: Option<InputId>,
    pub preview: Option<InputId>,
    pub active_transition: Option<ActiveTransition>,
    pub tbar: TBarState,
    /// Only functional on `MixId::Main`; always inactive on Mix 2..4.
    pub fade_to_black: FadeToBlackState,
}

impl MixBusState {
    /// Empty bus with default T-Bar and Fade-to-Black state.
    #[must_use]
    pub fn new(id: MixId) -> Self {
        Self {
            id,
            program: None,
            preview: None,
            active_transition: None,
            tbar: TBarState::default(),
            fade_to_black: FadeToBlackState::default(),
        }
    }

    /// True when `id` is visible on this bus output (Program or an active
    /// transition's `from` / `to`).
    #[must_use]
    pub fn is_on_output(&self, id: InputId) -> bool {
        self.program == Some(id)
            || self
                .active_transition
                .as_ref()
                .is_some_and(|t| t.from == Some(id) || t.to == Some(id))
    }
}

/// Fade-to-Black state (Main Mix only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FadeToBlackState {
    /// True when FTB is engaged or fading toward black.
    pub active: bool,
    /// `0.0` = normal output, `1.0` = full black.
    pub progress: f32,
    /// Default 500 ms (`0..=30_000`).
    pub duration_ms: u32,
    /// True while animating toward `0.0` or `1.0`.
    pub transitioning: bool,
    /// Default true: scales Master gain by `(1.0 - progress)` without altering `Master.muted`.
    pub mute_master_audio: bool,
}

impl Default for FadeToBlackState {
    fn default() -> Self {
        Self {
            active: false,
            progress: 0.0,
            duration_ms: 500,
            transitioning: false,
            mute_master_audio: true,
        }
    }
}

impl FadeToBlackState {
    /// Master gain multiplier applied by Fade-to-Black.
    #[must_use]
    pub fn master_gain(&self) -> f32 {
        if self.mute_master_audio {
            1.0 - self.progress
        } else {
            1.0
        }
    }
}

/// Per-input tally light state. Precedence: `Program (1) > Preview (2) > Off (0)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TallyState {
    Off = 0,
    Program = 1,
    Preview = 2,
}

impl TallyState {
    /// ASCII digit used by `tally_string()` (`'0'`, `'1'`, `'2'`).
    #[must_use]
    pub const fn as_char(self) -> char {
        match self {
            Self::Off => '0',
            Self::Program => '1',
            Self::Preview => '2',
        }
    }
}

bitflags::bitflags! {
    /// Bitmask indicating which Overlay channels (1..8) currently display an input.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct OverlayMask: u8 {
        const OVERLAY_1 = 1 << 0;
        const OVERLAY_2 = 1 << 1;
        const OVERLAY_3 = 1 << 2;
        const OVERLAY_4 = 1 << 3;
        const OVERLAY_5 = 1 << 4;
        const OVERLAY_6 = 1 << 5;
        const OVERLAY_7 = 1 << 6;
        const OVERLAY_8 = 1 << 7;
        const ALL = u8::MAX;
    }
}

/// All 23 supported broadcast transition effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TransitionKind {
    Cut,
    #[default]
    Fade,
    Zoom,
    Wipe,
    Slide,
    Fly,
    CrossZoom,
    FlyRotate,
    Cube,
    CubeZoom,
    VerticalWipe,
    VerticalSlide,
    Merge,
    WipeReverse,
    SlideReverse,
    Stinger1,
    Stinger2,
    Stinger3,
    Stinger4,
    Stinger5,
    Stinger6,
    Stinger7,
    Stinger8,
}

impl TransitionKind {
    /// Every transition kind in declaration order.
    pub const ALL: [Self; 23] = [
        Self::Cut,
        Self::Fade,
        Self::Zoom,
        Self::Wipe,
        Self::Slide,
        Self::Fly,
        Self::CrossZoom,
        Self::FlyRotate,
        Self::Cube,
        Self::CubeZoom,
        Self::VerticalWipe,
        Self::VerticalSlide,
        Self::Merge,
        Self::WipeReverse,
        Self::SlideReverse,
        Self::Stinger1,
        Self::Stinger2,
        Self::Stinger3,
        Self::Stinger4,
        Self::Stinger5,
        Self::Stinger6,
        Self::Stinger7,
        Self::Stinger8,
    ];

    /// The stinger slot used by `Stinger1..8`, if any.
    #[must_use]
    pub const fn stinger_slot(self) -> Option<StingerSlot> {
        match self {
            Self::Stinger1 => Some(StingerSlot::Stinger1),
            Self::Stinger2 => Some(StingerSlot::Stinger2),
            Self::Stinger3 => Some(StingerSlot::Stinger3),
            Self::Stinger4 => Some(StingerSlot::Stinger4),
            Self::Stinger5 => Some(StingerSlot::Stinger5),
            Self::Stinger6 => Some(StingerSlot::Stinger6),
            Self::Stinger7 => Some(StingerSlot::Stinger7),
            Self::Stinger8 => Some(StingerSlot::Stinger8),
            _ => None,
        }
    }

    /// Transition kind associated with a stinger slot.
    #[must_use]
    pub const fn from_stinger_slot(slot: StingerSlot) -> Self {
        match slot {
            StingerSlot::Stinger1 => Self::Stinger1,
            StingerSlot::Stinger2 => Self::Stinger2,
            StingerSlot::Stinger3 => Self::Stinger3,
            StingerSlot::Stinger4 => Self::Stinger4,
            StingerSlot::Stinger5 => Self::Stinger5,
            StingerSlot::Stinger6 => Self::Stinger6,
            StingerSlot::Stinger7 => Self::Stinger7,
            StingerSlot::Stinger8 => Self::Stinger8,
        }
    }
}

/// Configurable quick-transition button slot (Transition 1..4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitionSlotConfig {
    pub slot: TransitionSlotIndex,
    pub effect: TransitionKind,
    /// `0..=30_000` ms.
    pub duration_ms: u32,
}

impl TransitionSlotConfig {
    /// Validates the duration bound.
    pub fn validate(&self) -> Result<(), CoreError> {
        duration_ms("duration_ms", self.duration_ms)
    }
}

/// Stinger graphic & cut-point definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StingerConfig {
    pub slot: StingerSlot,
    pub input_id: Option<InputId>,
    /// Default 1000 ms (valid `1..=30_000`).
    pub duration_ms: u32,
    /// Normalized cut point (`0.0..=1.0`, default `0.5`) at which the underlying
    /// Program/Preview cut executes while the stinger graphic covers the frame.
    pub cut_point: f32,
}

impl StingerConfig {
    /// Default (unconfigured) stinger for the given slot.
    #[must_use]
    pub const fn new(slot: StingerSlot) -> Self {
        Self {
            slot,
            input_id: None,
            duration_ms: 1000,
            cut_point: 0.5,
        }
    }

    /// Validates duration and cut point (referential checks are done by the engine).
    pub fn validate(&self) -> Result<(), CoreError> {
        float_range("cut_point", self.cut_point, 0.0, 1.0)?;
        int_range("duration_ms", self.duration_ms, 1, MAX_DURATION_MS)
    }
}

/// Quick-transition slots, stingers, and default effects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitionBankState {
    /// Defaults: Slot1=Fade(500ms), Slot2=Merge(1000ms), Slot3=Wipe(500ms), Slot4=CubeZoom(1000ms).
    pub slots: [TransitionSlotConfig; 4],
    pub stingers: [StingerConfig; 4],
    /// Default `Fade`.
    pub quick_play_effect: TransitionKind,
    /// Default 500 ms.
    pub quick_play_duration_ms: u32,
    /// Default `Fade`.
    pub tbar_effect: TransitionKind,
    /// Configured slots 5 through 8, keyed by slot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extended_stingers: Vec<StingerConfig>,
}

impl Default for TransitionBankState {
    fn default() -> Self {
        let slot = |slot, effect, duration_ms| TransitionSlotConfig {
            slot,
            effect,
            duration_ms,
        };
        Self {
            slots: [
                slot(TransitionSlotIndex::Slot1, TransitionKind::Fade, 500),
                slot(TransitionSlotIndex::Slot2, TransitionKind::Merge, 1000),
                slot(TransitionSlotIndex::Slot3, TransitionKind::Wipe, 500),
                slot(TransitionSlotIndex::Slot4, TransitionKind::CubeZoom, 1000),
            ],
            stingers: std::array::from_fn(|index| StingerConfig::new(StingerSlot::ALL[index])),
            extended_stingers: Vec::new(),
            quick_play_effect: TransitionKind::Fade,
            quick_play_duration_ms: 500,
            tbar_effect: TransitionKind::Fade,
        }
    }
}

impl TransitionBankState {
    /// Configuration of a quick-transition slot.
    #[must_use]
    pub fn slot(&self, slot: TransitionSlotIndex) -> &TransitionSlotConfig {
        &self.slots[slot.index()]
    }

    /// Configuration of a stinger slot.
    #[must_use]
    pub fn stinger(&self, slot: StingerSlot) -> &StingerConfig {
        const DEFAULTS: [StingerConfig; 4] = [
            StingerConfig::new(StingerSlot::Stinger5),
            StingerConfig::new(StingerSlot::Stinger6),
            StingerConfig::new(StingerSlot::Stinger7),
            StingerConfig::new(StingerSlot::Stinger8),
        ];
        if let Some(config) = self.stingers.get(slot.index()) {
            return config;
        }
        self.extended_stingers
            .iter()
            .find(|config| config.slot == slot)
            .unwrap_or(&DEFAULTS[slot.index() - self.stingers.len()])
    }

    /// Mutably accesses a slot, materializing an extended default on demand.
    pub fn stinger_mut(&mut self, slot: StingerSlot) -> &mut StingerConfig {
        if slot.index() < self.stingers.len() {
            return &mut self.stingers[slot.index()];
        }
        self.extended_stingers
            .sort_unstable_by_key(|config| config.slot.index());
        let index = self
            .extended_stingers
            .iter()
            .position(|config| config.slot.index() >= slot.index())
            .unwrap_or(self.extended_stingers.len());
        if self
            .extended_stingers
            .get(index)
            .is_none_or(|config| config.slot != slot)
        {
            self.extended_stingers
                .insert(index, StingerConfig::new(slot));
        }
        &mut self.extended_stingers[index]
    }

    /// All slots in ascending order, including implicit defaults.
    pub fn all_stingers(&self) -> impl ExactSizeIterator<Item = &StingerConfig> {
        StingerSlot::ALL.into_iter().map(|slot| self.stinger(slot))
    }

    pub(crate) fn canonicalize_extended_stingers(&mut self) {
        self.extended_stingers
            .retain(|config| *config != StingerConfig::new(config.slot));
        self.extended_stingers
            .sort_unstable_by_key(|config| config.slot.index());
    }

    pub(crate) fn stored_stingers_mut(&mut self) -> impl Iterator<Item = &mut StingerConfig> {
        self.stingers.iter_mut().chain(&mut self.extended_stingers)
    }

    /// Validates slot ordering and every per-slot bound.
    pub fn validate(&self) -> Result<(), CoreError> {
        for (index, config) in self.slots.iter().enumerate() {
            if config.slot.index() != index {
                return Err(CoreError::PresetValidationError {
                    reason: format!("transition slot at index {index} is {:?}", config.slot),
                });
            }
            config.validate()?;
        }
        for (index, config) in self.stingers.iter().enumerate() {
            if config.slot.index() != index {
                return Err(CoreError::PresetValidationError {
                    reason: format!("stinger at index {index} is {:?}", config.slot),
                });
            }
            config.validate()?;
        }
        let mut seen = 0_u8;
        for config in &self.extended_stingers {
            let bit = 1 << config.slot.index();
            if config.slot.index() < self.stingers.len() || seen & bit != 0 {
                return Err(CoreError::PresetValidationError {
                    reason: format!("invalid or duplicate extended stinger {:?}", config.slot),
                });
            }
            seen |= bit;
            config.validate()?;
        }
        duration_ms("quick_play_duration_ms", self.quick_play_duration_ms)
    }
}

/// Direction of an active transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransitionDirection {
    /// Progress `0.0 -> 1.0` (completes swap).
    Forward,
    /// Progress `-> 0.0` (cancels without swapping).
    Reverse,
}

/// What drives an active transition's progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransitionDriver {
    Auto,
    ManualTBar,
}

/// In-flight transition on a mix bus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveTransition {
    pub from: Option<InputId>,
    pub to: Option<InputId>,
    pub kind: TransitionKind,
    pub duration_ms: u32,
    /// Normalized transition progress in `0.0..=1.0` (`0.0` = 100% `from`, `1.0` = 100% `to`).
    pub progress: f32,
    pub direction: TransitionDirection,
    pub driver: TransitionDriver,
    /// True once a `Stinger1..8` transition crosses `cut_point` and performs the underlying cut.
    pub stinger_cut_executed: bool,
}

/// Default transition duration when `StartTransition.duration_ms` is `None` for non-stinger,
/// non-Cut transition kinds.
pub const DEFAULT_TRANSITION_DURATION_MS: u32 = 500;

/// Core-authoritative T-Bar state. UI and external API controllers both read
/// `StudioSnapshot.mixes[mix].tbar` and mutate it exclusively via `CoreCommand::SetTBar`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct TBarState {
    /// Logical normalized transition progress (`0.0..=1.0`).
    pub position: f32,
    /// Alternating physical lever orientation flag: flips on every completed
    /// manual T-Bar transition so operators can pull down then push up smoothly.
    pub inverted: bool,
}

impl TBarState {
    /// Converts a physical lever reading (`0.0..=1.0`, e.g. `raw_u8 / 255.0` or UI drag Y)
    /// into the logical normalized `position` expected by `CoreCommand::SetTBar`.
    #[must_use]
    pub fn raw_to_logical(self, raw_0_1: f32) -> f32 {
        let clamped = raw_0_1.clamp(0.0, 1.0);
        if self.inverted {
            1.0 - clamped
        } else {
            clamped
        }
    }
}
