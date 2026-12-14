//! Video ingest, production timing, encoding and media outputs.
#![cfg_attr(windows, deny(unsafe_code))]
#![cfg_attr(not(windows), forbid(unsafe_code))]

pub mod bridge;
mod call;
pub mod capture;
#[cfg(target_os = "linux")]
mod capture_linux;
#[cfg(windows)]
#[allow(unsafe_code)]
mod capture_win;
pub mod clock;
pub mod config;
pub mod data;
pub mod engine;
pub mod error;
pub mod ffmpeg;
pub mod frame;
pub mod hardware;
mod iso_audio;
pub mod pool;
pub mod queues;
pub mod recording;
mod replay;
pub mod router;
pub mod source;
pub mod streaming;
pub mod synthetic;
pub mod title;
pub mod visual;

pub use bridge::*;
pub use capture::*;
pub use clock::*;
pub use config::*;
pub use data::*;
pub use engine::*;
pub use error::*;
pub use ffmpeg::*;
pub use frame::*;
pub use hardware::*;
pub use pool::*;
pub use queues::*;
pub use recording::*;
pub use router::*;
pub use source::*;
pub use streaming::*;
pub use synthetic::*;
pub use title::*;
pub use visual::*;

#[cfg(test)]
mod tests;
