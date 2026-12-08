#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]
//! External control protocols and shortcut configuration.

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
