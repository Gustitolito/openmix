//! Downstream overlay channel (1–4) data model.

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::ids::{InputId, OverlayChannel, StingerSlot};
use crate::switcher::TransitionKind;
use crate::validate::duration_ms;
use crate::visual::{CropRect, Transform2D3D};

/// Overlay channel lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum OverlayState {
    #[default]
    Off,
    Previewing,
    TransitionIn,
    OnAir,
    TransitionOut,
}

impl OverlayState {
    /// True for `TransitionIn | OnAir | TransitionOut` (visible on Program output).
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::TransitionIn | Self::OnAir | Self::TransitionOut)
    }
}

/// Placement of an overlay input when not zoomed to full screen.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OverlayLayout {
    /// Default `true`; `false` = Picture-in-Picture rect.
    pub full_screen: bool,
    pub transform: Transform2D3D,
    pub crop: CropRect,
}

impl Default for OverlayLayout {
    fn default() -> Self {
        Self {
            full_screen: true,
            transform: Transform2D3D::default(),
            crop: CropRect::default(),
        }
    }
}

impl OverlayLayout {
    /// Validates the `PiP` transform and crop.
    pub fn validate(&self) -> Result<(), CoreError> {
        self.transform.validate()?;
        self.crop.validate()
    }
}

/// Complete state of one overlay channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayChannelState {
    pub channel: OverlayChannel,
    pub state: OverlayState,
    pub input: Option<InputId>,
    /// Queued replacement input when a new input is triggered on an already-OnAir channel.
    pub pending_input: Option<InputId>,
    /// Most recent input placed on this channel (recalled by `OverlayLast`).
    pub last_input: Option<InputId>,
    /// Default `TransitionKind::Fade`.
    pub effect: TransitionKind,
    /// Default 500 (`0..=30_000`).
    pub duration_ms: u32,
    /// `0.0` = hidden, `1.0` = fully visible.
    pub progress: f32,
    /// True if overlay plays a stinger graphic animation.
    pub is_stinger: bool,
    pub stinger_slot: Option<StingerSlot>,
    pub layout: OverlayLayout,
    /// PiP-to-FullScreen zoom toggle state.
    pub zoomed: bool,
    /// Optional auto-dismiss duration while `OnAir`.
    pub auto_off_ms: Option<u32>,
    /// Ephemeral timer incremented by `tick(dt)` while `OnAir`.
    pub elapsed_on_air_ms: u64,
}

impl OverlayChannelState {
    /// Default (`Off`) state for the given channel.
    #[must_use]
    pub fn new(channel: OverlayChannel) -> Self {
        Self {
            channel,
            state: OverlayState::Off,
            input: None,
            pending_input: None,
            last_input: None,
            effect: TransitionKind::Fade,
            duration_ms: 500,
            progress: 0.0,
            is_stinger: false,
            stinger_slot: None,
            layout: OverlayLayout::default(),
            zoomed: false,
            auto_off_ms: None,
            elapsed_on_air_ms: 0,
        }
    }

    /// True when the channel displays its input on the Program output.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.state.is_active()
    }

    /// Validates the persisted configuration fields.
    pub fn validate_config(
        duration: u32,
        is_stinger: bool,
        stinger_slot: Option<StingerSlot>,
        layout: &OverlayLayout,
    ) -> Result<(), CoreError> {
        duration_ms("duration_ms", duration)?;
        if is_stinger && stinger_slot.is_none() {
            return Err(CoreError::InvalidParameter {
                field: "stinger_slot",
                detail: "a stinger overlay requires a stinger_slot".to_owned(),
            });
        }
        layout.validate()
    }
}
