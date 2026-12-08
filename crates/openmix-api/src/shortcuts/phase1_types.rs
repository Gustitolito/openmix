//! Wire-compatible identifiers until the core crate is integrated.
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use uuid::Uuid;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InputId(pub Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SlotNumber(pub NonZeroU32);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InputTarget {
    Id(InputId),
    Slot(SlotNumber),
    Active,               // Current Program input on the target MixId
    Preview,              // Current Preview input on the target MixId
    Title(String),        // Exact match on `title` or `short_title` (case-insensitive fallback)
    Dynamic(DynamicSlot), // DynamicInput1..4
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum OverlayChannel {
    Channel1 = 1,
    Channel2 = 2,
    Channel3 = 3,
    Channel4 = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum DynamicSlot {
    Slot1 = 1,
    Slot2 = 2,
    Slot3 = 3,
    Slot4 = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum AudioBusId {
    Master = 0,
    BusA = 1,
    BusB = 2,
    BusC = 3,
    BusD = 4,
    BusE = 5,
    BusF = 6,
    BusG = 7,
}
