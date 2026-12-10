use crate::{MAX_INPUT_SLOTS, MAX_MIX_MINUS_SINKS, MAX_SINKS_PER_BUS};
use openmix_core::{AudioBusId, InputId};
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AudioError {
    #[error("unsupported sample rate: {0} Hz (supported: 44100, 48000, 96000)")]
    InvalidSampleRate(u32),
    #[error("unsupported block size: {0} frames (supported: 128, 256, 512)")]
    InvalidBlockSize(usize),
    #[error("non-finite floating-point value for parameter '{field}'")]
    NonFiniteParameter { field: &'static str },
    #[error("invalid value for parameter '{field}': {detail}")]
    InvalidParameter { field: &'static str, detail: String },
    #[error("input slot {slot} out of range (max {max})")]
    SlotOutOfRange { slot: u16, max: u16 },
    #[error("no free input audio slots available (max {MAX_INPUT_SLOTS})")]
    NoFreeInputSlots,
    #[error("unknown input id: {0}")]
    UnknownInput(InputId),
    #[error("real-time audio command ring is full")]
    CommandQueueFull,
    #[error("audio bus sink limit reached for {bus:?} (max {MAX_SINKS_PER_BUS})")]
    BusSinkLimitReached { bus: AudioBusId },

    #[error("mix-minus sink limit reached (max {MAX_MIX_MINUS_SINKS})")]
    MixMinusSinkLimitReached,
    #[error("invalid backend state transition: {0}")]
    InvalidBackendState(&'static str),
    #[error("audio device not found: {0}")]
    DeviceNotFound(String),
    #[error("failed to open audio device '{device}': {reason}")]
    DeviceOpenFailed { device: String, reason: String },
    #[error("audio backend unavailable: {0}")]
    BackendUnavailable(String),
}
