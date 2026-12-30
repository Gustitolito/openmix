//! Real-time multi-bus audio mixer and DSP engine for OpenMix.
//!
//! The default build includes the deterministic and wall-clock Null drivers.
//! Enable `cpal-backend` for portable hardware output or `wasapi-backend` on
//! Windows for native rendering, endpoint taps, and desktop loopback capture.

#![warn(clippy::undocumented_unsafe_blocks)]
// DSP conversions are between validated sample rates, bounded indices and amplitudes.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::float_cmp
)]

mod app_audio;
pub use app_audio::*;
mod backend;
mod control;
mod dsp;
mod error;
mod graph;
mod meter;
mod pcm;
#[cfg(any(target_os = "linux", test))]
pub mod pipewire_app;
pub mod preflight;
mod signal;
mod types;
#[cfg(all(windows, feature = "wasapi-backend"))]
mod wasapi_process;

pub use backend::*;
pub use control::AudioController;
pub use dsp::{AudioEffect, compressor_gain_reduction_db, eq_response_db};
pub use error::AudioError;
pub use graph::AudioGraph;
pub use meter::MeterReader;
pub use openmix_core::AudioBusId;
pub use pcm::{AudioBusConsumer, AudioClock, AudioHeadphonesConsumer, AudioInputProducer};
pub use types::*;
