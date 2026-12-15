//! Capture presence without opening an audio stream.

use openmix_core::{AppAudioTarget, preflight::CheckCode};

#[must_use]
pub fn capture_status(id: &str, loopback: bool, application: Option<&AppAudioTarget>) -> CheckCode {
    if let Some(application) = application {
        let applications = crate::enumerate_audio_applications();
        if applications.is_empty() {
            return CheckCode::DeviceUnknown;
        }
        return if applications.iter().any(|entry| {
            application.pid.is_some_and(|pid| pid == entry.pid)
                || (!application.process_name.is_empty()
                    && application
                        .process_name
                        .eq_ignore_ascii_case(&entry.process_name))
        }) {
            CheckCode::DevicePresent
        } else {
            CheckCode::DeviceMissing
        };
    }
    endpoint_status(id, loopback)
}

#[cfg(all(windows, feature = "wasapi-backend"))]
fn endpoint_status(id: &str, loopback: bool) -> CheckCode {
    crate::wasapi_backend::readiness_capture(id, loopback)
}

#[cfg(all(not(windows), feature = "cpal-backend"))]
fn endpoint_status(id: &str, loopback: bool) -> CheckCode {
    use cpal::traits::{DeviceTrait as _, HostTrait as _};
    let host = cpal::default_host();
    if id.is_empty() || id == "default" {
        let device = if loopback {
            host.default_output_device()
        } else {
            host.default_input_device()
        };
        return if device.is_some() {
            CheckCode::DevicePresent
        } else {
            CheckCode::DeviceMissing
        };
    }
    let devices = if loopback {
        host.output_devices()
    } else {
        host.input_devices()
    };
    match devices {
        Ok(mut devices) => {
            if devices.any(|device| device.name().is_ok_and(|name| name == id)) {
                CheckCode::DevicePresent
            } else {
                CheckCode::DeviceMissing
            }
        }
        Err(_) => CheckCode::DeviceUnknown,
    }
}

#[cfg(not(any(
    all(windows, feature = "wasapi-backend"),
    all(not(windows), feature = "cpal-backend")
)))]
fn endpoint_status(_id: &str, _loopback: bool) -> CheckCode {
    CheckCode::DeviceUnknown
}
