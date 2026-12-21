//! Identifiers, canonical indexed enums, production settings, and input targets.

use std::fmt;
use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::CoreError;

/// Stable globally unique identifier for an input within a production and across presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InputId(pub Uuid);

impl InputId {
    /// Generates a fresh random (UUID v4) input identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for InputId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for InputId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// Stable globally unique identifier for a rolling replay event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReplayEventId(pub Uuid);

impl ReplayEventId {
    /// Generates a fresh random (UUID v4) event identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for ReplayEventId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for ReplayEventId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::str::FromStr for ReplayEventId {
    type Err = uuid::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse().map(Self)
    }
}
/// 1-based contiguous rack position (`1..=N`) of an input in the production.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SlotNumber(pub NonZeroU32);

impl SlotNumber {
    /// Slot number `1`, the first rack position.
    pub const FIRST: Self = Self(NonZeroU32::MIN);

    /// Returns `None` for `0`.
    #[must_use]
    pub const fn new(slot: u32) -> Option<Self> {
        match NonZeroU32::new(slot) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    /// The 1-based slot number.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get()
    }

    /// The 0-based internal array index (`slot - 1`).
    #[must_use]
    pub const fn index(self) -> usize {
        (self.0.get() - 1) as usize
    }

    /// Converts a 0-based array index into a 1-based slot number.
    #[must_use]
    pub fn from_index(index: usize) -> Option<Self> {
        u32::try_from(index)
            .ok()
            .and_then(|i| i.checked_add(1))
            .and_then(Self::new)
    }
}

impl fmt::Display for SlotNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl TryFrom<u32> for SlotNumber {
    type Error = std::num::TryFromIntError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        NonZeroU32::try_from(value).map(Self)
    }
}

impl From<SlotNumber> for u32 {
    fn from(value: SlotNumber) -> Self {
        value.get()
    }
}

/// Generates the shared helper API for 1-based `#[repr(u8)]` index enums.
macro_rules! one_based_index_enum {
    ($ty:ident, $count:literal, [$($variant:ident),+ $(,)?]) => {
        impl $ty {
            /// Every variant in ascending order.
            pub const ALL: [$ty; $count] = [$($ty::$variant),+];

            /// The 0-based internal array index.
            #[must_use]
            pub const fn index(self) -> usize {
                (self as usize) - 1
            }

            /// The 1-based display / wire number.
            #[must_use]
            pub const fn number(self) -> u8 {
                self as u8
            }

            /// Looks up a variant by its 1-based display / wire number.
            #[must_use]
            pub fn from_number(number: u8) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.number() == number)
            }

            /// Looks up a variant by its 0-based internal array index.
            #[must_use]
            pub fn from_index(index: usize) -> Option<Self> {
                Self::ALL.get(index).copied()
            }
        }

        impl TryFrom<u8> for $ty {
            type Error = CoreError;

            fn try_from(value: u8) -> Result<Self, Self::Error> {
                Self::from_number(value).ok_or_else(|| CoreError::InvalidParameter {
                    field: stringify!($ty),
                    detail: format!("{value} is not in 1..={}", $count),
                })
            }
        }
    };
}

/// 1-based `MultiView` layer index (`1..=10`) inside an input's layer stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum LayerSlot {
    L1 = 1,
    L2 = 2,
    L3 = 3,
    L4 = 4,
    L5 = 5,
    L6 = 6,
    L7 = 7,
    L8 = 8,
    L9 = 9,
    L10 = 10,
}

one_based_index_enum!(LayerSlot, 10, [L1, L2, L3, L4, L5, L6, L7, L8, L9, L10]);

impl LayerSlot {
    /// Canonical string key (`"L1"`..`"L10"`) used by the sparse preset encoding.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::L1 => "L1",
            Self::L2 => "L2",
            Self::L3 => "L3",
            Self::L4 => "L4",
            Self::L5 => "L5",
            Self::L6 => "L6",
            Self::L7 => "L7",
            Self::L8 => "L8",
            Self::L9 => "L9",
            Self::L10 => "L10",
        }
    }

    /// Parses a canonical `"L1"`..`"L10"` key.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|slot| slot.key() == key)
    }
}

impl fmt::Display for LayerSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}

/// Identifies one of the 4 switcher Mix buses.
/// Wire API compatibility: `0 = Main (Mix 1)`, `1 = Mix 2`, `2 = Mix 3`, `3 = Mix 4`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[repr(u8)]
pub enum MixId {
    #[default]
    Main = 0,
    Mix2 = 1,
    Mix3 = 2,
    Mix4 = 3,
}

impl MixId {
    /// Every mix bus in index order.
    pub const ALL: [Self; 4] = [Self::Main, Self::Mix2, Self::Mix3, Self::Mix4];

    /// The 0-based internal array index (also the wire `Mix` number).
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Looks up a mix by its 0-based index / wire number.
    #[must_use]
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }
}

impl TryFrom<u8> for MixId {
    type Error = CoreError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::from_index(usize::from(value)).ok_or_else(|| CoreError::InvalidParameter {
            field: "MixId",
            detail: format!("{value} is not in 0..=3"),
        })
    }
}

/// One of the 8 downstream overlay channels (`Channel1` bottommost).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum OverlayChannel {
    Channel1 = 1,
    Channel2 = 2,
    Channel3 = 3,
    Channel4 = 4,
    Channel5 = 5,
    Channel6 = 6,
    Channel7 = 7,
    Channel8 = 8,
}

one_based_index_enum!(
    OverlayChannel,
    8,
    [
        Channel1, Channel2, Channel3, Channel4, Channel5, Channel6, Channel7, Channel8
    ]
);

/// Configurable quick-transition button slot (Transition 1..4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TransitionSlotIndex {
    Slot1 = 1,
    Slot2 = 2,
    Slot3 = 3,
    Slot4 = 4,
}

one_based_index_enum!(TransitionSlotIndex, 4, [Slot1, Slot2, Slot3, Slot4]);

/// Stinger graphic & cut-point definition slot (Stinger 1..8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum StingerSlot {
    Stinger1 = 1,
    Stinger2 = 2,
    Stinger3 = 3,
    Stinger4 = 4,
    Stinger5 = 5,
    Stinger6 = 6,
    Stinger7 = 7,
    Stinger8 = 8,
}

one_based_index_enum!(
    StingerSlot,
    8,
    [
        Stinger1, Stinger2, Stinger3, Stinger4, Stinger5, Stinger6, Stinger7, Stinger8
    ]
);

/// Dynamic input / value register (`DynamicInput1..4`, `DynamicValue1..4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum DynamicSlot {
    Slot1 = 1,
    Slot2 = 2,
    Slot3 = 3,
    Slot4 = 4,
}

one_based_index_enum!(DynamicSlot, 4, [Slot1, Slot2, Slot3, Slot4]);

/// Production video frame rate represented as an exact rational (`num / den`).
/// Common standards: 24000/1001, 24/1, 25/1, 30000/1001, 30/1, 50/1, 60000/1001, 60/1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameRate {
    /// Must be `> 0`.
    pub num: u32,
    /// Must be `> 0`.
    pub den: u32,
}

impl FrameRate {
    /// Creates a frame rate from an exact rational.
    #[must_use]
    pub const fn new(num: u32, den: u32) -> Self {
        Self { num, den }
    }

    /// True when both numerator and denominator are non-zero.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.num > 0 && self.den > 0
    }

    /// Floating point frames per second (`num / den`).
    #[must_use]
    pub fn as_f64(self) -> f64 {
        f64::from(self.num) / f64::from(self.den)
    }
}

impl Default for FrameRate {
    fn default() -> Self {
        Self { num: 60, den: 1 }
    }
}

/// Master production canvas, timing, and global switcher behavior settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductionSettings {
    /// Default `1920` (valid `64..=7680`).
    pub width: u32,
    /// Default `1080` (valid `64..=4320`).
    pub height: u32,
    /// Default `60/1`.
    pub frame_rate: FrameRate,
    /// Default `48000` (valid `44100 | 48000`).
    pub sample_rate_hz: u32,
    /// Default `true`.
    pub tally_includes_layers: bool,
}

impl ProductionSettings {
    /// Valid canvas width range.
    pub const WIDTH_RANGE: std::ops::RangeInclusive<u32> = 64..=7680;
    /// Valid canvas height range.
    pub const HEIGHT_RANGE: std::ops::RangeInclusive<u32> = 64..=4320;
    /// Supported production sample rates.
    pub const SAMPLE_RATES: [u32; 2] = [44_100, 48_000];

    /// Validates every documented bound.
    pub fn validate(&self) -> Result<(), CoreError> {
        if !Self::WIDTH_RANGE.contains(&self.width) {
            return Err(CoreError::InvalidParameter {
                field: "width",
                detail: format!("{} is not in 64..=7680", self.width),
            });
        }
        if !Self::HEIGHT_RANGE.contains(&self.height) {
            return Err(CoreError::InvalidParameter {
                field: "height",
                detail: format!("{} is not in 64..=4320", self.height),
            });
        }
        if !self.frame_rate.is_valid() {
            return Err(CoreError::InvalidParameter {
                field: "frame_rate",
                detail: format!(
                    "{}/{} must have num > 0 and den > 0",
                    self.frame_rate.num, self.frame_rate.den
                ),
            });
        }
        if !Self::SAMPLE_RATES.contains(&self.sample_rate_hz) {
            return Err(CoreError::InvalidParameter {
                field: "sample_rate_hz",
                detail: format!("{} is not 44100 or 48000", self.sample_rate_hz),
            });
        }
        Ok(())
    }
}

impl Default for ProductionSettings {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            frame_rate: FrameRate::default(),
            sample_rate_hz: 48_000,
            tally_includes_layers: true,
        }
    }
}

/// Runtime engine options (not persisted in presets).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EngineConfig {
    /// When true, `StudioEngine::tick(dt)` advances `position_ms` for `Running` time-based
    /// inputs (useful for deterministic headless CI tests). In production with `openmix-video`,
    /// keep false and drive playhead via `CoreCommand::ReportInputPlayback`.
    pub simulate_playback_on_tick: bool,
}

/// Typed reference to an input, resolved against a snapshot and mix bus.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InputTarget {
    Id(InputId),
    Slot(SlotNumber),
    /// Current Program input on the target `MixId`.
    Active,
    /// Current Preview input on the target `MixId`.
    Preview,
    /// Exact match on `title` or `short_title` (case-insensitive fallback).
    Title(String),
    /// `DynamicInput1..4`.
    Dynamic(DynamicSlot),
}
