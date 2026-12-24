#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]
//! External control protocols and shortcut configuration.

/// Version of the frozen v1 wire contract.
pub const API_CONTRACT_VERSION: &str = "1.0";
/// Major version used in HTTP paths and response headers.
pub const API_MAJOR_VERSION: u32 = 1;

pub mod auth;
pub mod config;
pub mod error;
pub mod http;
pub mod shortcuts;
pub mod tcp;
pub mod xml;

pub use config::{ApiAuthConfig, ApiConfig, AuthMode, HttpErrorMode, XmlRootMode};
pub use error::{ApiDispatchError, ApiError};

#[cfg(test)]
mod tests {
    mod config_auth;
    mod protocol;
    mod xml_shortcuts;
}
mod ecosystem;
pub use ecosystem::{
    ExternalOutputBackend, ExternalOutputPixelFormat, ExternalOutputRequest, ExternalOutputStatus,
    VirtualCameraConfig, VirtualCameraPixelFormat, VirtualCameraStatus,
};
pub mod engine;
pub mod functions;
pub mod server;
pub use engine::{
    BoxFuture, CallControlAction, CommandSink, DispatchResult, EngineActor, EngineCommandSink,
    ReplayControlAction, SnapshotCaptureSink, TestEngineActor,
};
pub use functions::ApiDispatcher;
pub use server::{ApiServer, ApiServerHandle};
mod outbound;
mod replay_params;
