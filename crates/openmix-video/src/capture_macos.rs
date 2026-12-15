//! `AVFoundation` device discovery through FFmpeg.
#![forbid(unsafe_code)]

#[derive(Debug, Default, PartialEq, Eq)]
struct Devices {
    cameras: Vec<(u32, String)>,
    displays: Vec<(u32, u32)>,
    audio: Vec<(u32, String)>,
}

fn parse_devices(stderr: &str) -> Devices {
    let mut devices = Devices::default();
    let mut video = None;
    for line in stderr.lines() {
        let Some((context, message)) = line.trim_start().split_once(']') else {
            continue;
        };
        let Some((source, _)) = context.strip_prefix('[').and_then(|s| s.split_once(" @ ")) else {
            continue;
        };
        if !source.eq_ignore_ascii_case("avfoundation indev")
            && !source.eq_ignore_ascii_case("avfoundation")
        {
            continue;
        }
        let message = message.trim();
        match message {
            "AVFoundation video devices:" => video = Some(true),
            "AVFoundation audio devices:" => video = Some(false),
            _ => {
                let Some((index, name)) = message.strip_prefix('[').and_then(|s| s.split_once(']'))
                else {
                    continue;
                };
                let (Ok(index), name) = (index.trim().parse::<u32>(), name.trim()) else {
                    continue;
                };
                if name.is_empty() {
                    continue;
                }
                match video {
                    Some(true) => {
                        if let Some(screen) = name
                            .strip_prefix("Capture screen ")
                            .and_then(|number| number.parse::<u32>().ok())
                        {
                            devices.displays.push((screen, index));
                        } else {
                            devices.cameras.push((index, name.into()));
                        }
                    }
                    Some(false) => devices.audio.push((index, name.into())),
                    None => {}
                }
            }
        }
    }
    devices
}

#[cfg(target_os = "macos")]
pub(crate) fn readiness_cameras(backend: &crate::FfmpegCliBackend) -> Option<Vec<String>> {
    let bytes = crate::preflight::avfoundation_listing(backend)?;
    let listing = String::from_utf8_lossy(&bytes);
    listing.contains("AVFoundation video devices:").then(|| {
        parse_devices(&listing)
            .cameras
            .into_iter()
            .map(|(index, _)| index.to_string())
            .collect()
    })
}

#[cfg(target_os = "macos")]
mod platform {
    use std::process::Stdio;

    use super::{Devices, parse_devices};
    use crate::{CaptureDeviceDescriptor, DisplayCaptureDescriptor, FfmpegCliBackend};

    const BACKEND: &str = "avfoundation";

    fn devices(backend: &FfmpegCliBackend) -> Devices {
        backend
            .ffmpeg()
            .args([
                "-hide_banner",
                "-f",
                BACKEND,
                "-list_devices",
                "true",
                "-i",
                "",
            ])
            .stderr(Stdio::piped())
            .output()
            // The listing command exits with an input error after printing devices.
            .map_or_else(
                |_| Devices::default(),
                |out| parse_devices(&String::from_utf8_lossy(&out.stderr)),
            )
    }

    pub(crate) fn enumerate_cameras(backend: &FfmpegCliBackend) -> Vec<CaptureDeviceDescriptor> {
        devices(backend)
            .cameras
            .into_iter()
            .map(|(index, name)| CaptureDeviceDescriptor {
                device_id: index.to_string(),
                display_name: name,
                backend: BACKEND,
                formats: Vec::new(),
            })
            .collect()
    }

    pub(crate) fn enumerate_displays(backend: &FfmpegCliBackend) -> Vec<DisplayCaptureDescriptor> {
        devices(backend)
            .displays
            .into_iter()
            .map(|(screen, _)| DisplayCaptureDescriptor {
                index: screen,
                name: format!("Capture screen {screen}"),
                // FFmpeg reports indices only. The capture stream supplies the size.
                width: 0,
                height: 0,
                is_primary: screen == 0,
                backend: BACKEND,
            })
            .collect()
    }

    pub(crate) fn display_device(backend: &FfmpegCliBackend, screen: u32) -> Option<u32> {
        devices(backend)
            .displays
            .into_iter()
            .find_map(|(display, device)| (display == screen).then_some(device))
    }
}

#[cfg(target_os = "macos")]
pub(crate) use platform::{display_device, enumerate_cameras, enumerate_displays};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_camera_display_and_audio_indices() {
        let stderr = concat!(
            "[AVFoundation indev @ 0xabc] AVFoundation video devices:\r\n",
            "[AVFoundation indev @ 0xabc] [0] FaceTime HD Camera\r\n",
            "[AVFoundation indev @ 0xabc] [1] Câmera [USB]\r\n",
            "[AVFoundation indev @ 0xabc] [2] Capture screen 0\r\n",
            "[AVFoundation indev @ 0xabc] [3] Capture screen 1\r\n",
            "[AVFoundation indev @ 0xabc] AVFoundation audio devices:\r\n",
            "[AVFoundation indev @ 0xabc] [0] MacBook Microphone\r\n",
            "[avfoundation @ 0xabc] [1] USB Audio\r\n",
            "[in#0 @ 0xabc] Error opening input: Input/output error\r\n",
        );
        assert_eq!(
            parse_devices(stderr),
            Devices {
                cameras: vec![(0, "FaceTime HD Camera".into()), (1, "Câmera [USB]".into())],
                displays: vec![(0, 2), (1, 3)],
                audio: vec![(0, "MacBook Microphone".into()), (1, "USB Audio".into())],
            }
        );
    }

    #[test]
    fn ignores_unrelated_and_malformed_lines() {
        let stderr = "\
[avfoundation @ 0x1] [0] entry before header
[avfoundation @ 0x1] AVFoundation video devices:
[other @ 0x1] [0] Wrong backend
[avfoundation @ 0x1] [-1] Invalid number
[avfoundation @ 0x1] [0]
[avfoundation @ 0x1] [not an index] Not a camera
[avfoundation @ 0x1] unrelated message
[avfoundation @ 0x1] AVFoundation audio devices:
[avfoundation @ 0x1] [7] Capture screen 42";
        assert_eq!(
            parse_devices(stderr),
            Devices {
                audio: vec![(7, "Capture screen 42".into())],
                ..Devices::default()
            }
        );
    }

    #[test]
    fn handles_empty_device_lists_and_missing_avfoundation() {
        for stderr in [
            "",
            "Unknown input format: 'avfoundation'",
            "[avfoundation @ 0x1] AVFoundation video devices:\n[avfoundation @ 0x1] AVFoundation audio devices:",
        ] {
            assert_eq!(parse_devices(stderr), Devices::default());
        }
    }
}
