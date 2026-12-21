//! Validation and command error type shared by every `openmix-core` API.

use crate::ids::{InputId, MixId, OverlayChannel, StingerSlot};
use crate::preset::PresetFormat;

/// Every failure a [`crate::CoreCommand`] or preset operation can report.
///
/// Failed commands never partially mutate state, never increment the revision,
/// and emit zero events or audio deltas.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CoreError {
    #[error("{0}")]
    Conflict(String),
    #[error("Stop the active outputs before replacing this session.")]
    ProtectedOutput,
    #[error("This input feeds a live output. Reroute it or stop the output before removal.")]
    ProtectedInput,
    #[error("Stop ISO recording before changing its audio buses.")]
    IsoAudioBusesActive,
    #[error("{0}")]
    Validation(String),
    #[error("input not found: {0}")]
    InputNotFound(InputId),

    #[error("duplicate input id: {0}")]
    DuplicateInputId(InputId),

    #[error("slot number {slot} out of valid range 1..={max}")]
    SlotOutOfRange { slot: u32, max: u32 },

    #[error("cannot perform cut or transition on {mix:?}: preview bus is empty")]
    EmptyPreview { mix: MixId },

    #[error("transition already in progress on {mix:?}")]
    TransitionInProgress { mix: MixId },

    #[error("no active transition on {mix:?}")]
    NoActiveTransition { mix: MixId },

    #[error("stinger {slot:?} has no configured valid source input")]
    StingerNotConfigured { slot: StingerSlot },

    #[error("operation is only supported on Main mix, not {mix:?}")]
    UnsupportedOnAuxMix { mix: MixId },

    #[error("mix input cannot reference Main mix (feedback loop prohibited)")]
    FeedbackMixProhibited,

    #[error(
        "overlay channel {channel:?} is currently active/transitioning and cannot enter preview"
    )]
    OverlayChannelBusy { channel: OverlayChannel },

    #[error("overlay channel {channel:?} has no previous input to recall")]
    NoPreviousOverlayInput { channel: OverlayChannel },

    #[error("input {0} is not a Playlist input")]
    NotAPlaylistInput(InputId),

    #[error("invalid operation: {0}")]
    InvalidOperation(String),

    #[error("layer cycle detected: attaching {target} under {parent} creates a cycle")]
    LayerCycleDetected { parent: InputId, target: InputId },

    #[error("non-finite floating point value for parameter '{field}'")]
    NonFiniteFloat { field: &'static str },

    #[error("parameter '{field}' out of range: {detail}")]
    InvalidParameter { field: &'static str, detail: String },

    #[error("invalid crop rectangle: left+right and top+bottom must be strictly < 1.0")]
    InvalidCropRect,

    #[error("invalid channel index {channel}: expected {min}..={max}")]
    ChannelOutOfRange { channel: u8, min: u8, max: u8 },

    #[error("preset parse error ({format:?}): {message}")]
    PresetParseError {
        format: PresetFormat,
        message: String,
    },

    #[error("unsupported preset schema version {found} (max supported: {max_supported})")]
    UnsupportedPresetVersion { found: u32, max_supported: u32 },

    #[error("preset validation failed: {reason}")]
    PresetValidationError { reason: String },
}
