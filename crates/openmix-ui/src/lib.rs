//! Desktop broadcast studio interface for OpenMix.
#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

mod app;
mod backend;
mod deck;
mod dialogs;
mod fullscreen;
pub mod i18n;
mod inputs;
mod mixer;
mod palette;
mod preflight_model;
mod texture;

#[cfg(feature = "desktop")]
pub mod desktop;
#[cfg(feature = "desktop")]
mod updates;

pub use app::{Breakpoint, StudioApp};
pub use backend::*;
pub use fullscreen::{MonitorDescriptor, request_fullscreen_repaint, resolve_monitor_index};
pub use palette::*;
pub use preflight_model::*;
pub use texture::*;

#[cfg(test)]
mod test_backend;

#[cfg(test)]
mod tests;

/// High-level studio layout mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StudioLayout {
    #[default]
    Standard,
    Multiview,
    AudioFocus,
}
