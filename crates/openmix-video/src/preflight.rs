//! Non-opening asset and encoder inventory probes for preflight.

use std::{collections::BTreeSet, path::Path, sync::atomic::AtomicBool, time::Duration};

use openmix_core::preflight::ToolOrigin;

use crate::{EncoderPreference, FfmpegCliBackend, HwAccelProbe, VideoCodec, ffmpeg, hardware};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalProbe {
    Readable,
    Unsupported,
    Unknown,
}

#[derive(Debug)]
pub struct Tools {
    pub ffmpeg: (ToolOrigin, bool),
    pub ffprobe: (ToolOrigin, bool),
    encoders: Option<BTreeSet<String>>,
}

impl Tools {
    /// Uses the FFmpeg list of compiled encoders. Never opens an encoding session.
    #[must_use]
    pub fn probe(backend: &FfmpegCliBackend, cancelled: &AtomicBool) -> Self {
        let run = |path: &Path| {
            ffmpeg::capture(
                ffmpeg::command(path).arg("-version"),
                Duration::from_secs(2),
                cancelled,
            )
            .is_some()
        };
        let ffmpeg_ok = run(&backend.ffmpeg);
        let ffprobe_ok = run(&backend.ffprobe);
        let encoders = ffmpeg_ok
            .then(|| {
                let bytes = ffmpeg::capture(
                    backend.ffmpeg().args(["-hide_banner", "-encoders"]),
                    Duration::from_secs(2),
                    cancelled,
                )?;
                Some(
                    String::from_utf8_lossy(&bytes)
                        .lines()
                        .filter_map(|line| {
                            let mut words = line.split_whitespace();
                            let flags = words.next()?;
                            let name = words.next()?;
                            (flags.len() == 6 && flags.starts_with('V')).then(|| name.to_owned())
                        })
                        .collect(),
                )
            })
            .flatten();
        Self {
            ffmpeg: (origin(&backend.ffmpeg, "OPENMIX_FFMPEG_PATH"), ffmpeg_ok),
            ffprobe: (origin(&backend.ffprobe, "OPENMIX_FFPROBE_PATH"), ffprobe_ok),
            encoders,
        }
    }

    #[must_use]
    pub fn listed_choices(
        &self,
        preference: EncoderPreference,
        codec: VideoCodec,
    ) -> Option<(Option<EncoderPreference>, bool)> {
        let encoders = self.encoders.as_ref()?;
        let listed = |kind| {
            hardware::encoder_names(kind, codec)
                .iter()
                .any(|name| encoders.contains(*name))
        };
        let first = HwAccelProbe::encoder_candidates(preference, codec)
            .into_iter()
            .find(|&kind| listed(kind));
        Some((first, listed(EncoderPreference::Software)))
    }
}

fn origin(path: &Path, variable: &str) -> ToolOrigin {
    if std::env::var_os(variable).is_some() {
        ToolOrigin::Override
    } else if path.is_absolute() {
        ToolOrigin::Bundled
    } else {
        ToolOrigin::SearchPath
    }
}

/// Check container/stream metadata without decoding or allowing referenced network protocols.
#[must_use]
pub fn local_media(
    backend: &FfmpegCliBackend,
    path: &Path,
    audio: bool,
    cancelled: &AtomicBool,
) -> LocalProbe {
    let mut command = ffmpeg::command(&backend.ffprobe);
    command
        .args([
            "-v",
            "quiet",
            "-protocol_whitelist",
            "file",
            "-probesize",
            "1000000",
            "-analyzeduration",
            "1000000",
            "-select_streams",
            if audio { "a" } else { "V" },
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
            "-i",
        ])
        .arg(path);
    // A timeout or an unavailable subprocess is indeterminate. A normal
    // probe failure or a container with no compatible stream is unsupported.
    match ffmpeg::capture_result(&mut command, Duration::from_secs(2), cancelled) {
        Ok(bytes)
            if String::from_utf8_lossy(&bytes).lines().any(|line| {
                let codec = line.trim();
                !codec.is_empty() && codec != "unknown"
            }) =>
        {
            LocalProbe::Readable
        }
        Ok(_) | Err(ffmpeg::CaptureFailure::Exit) => LocalProbe::Unsupported,
        Err(ffmpeg::CaptureFailure::Unknown) => LocalProbe::Unknown,
    }
}

#[must_use]
pub fn image_media(path: &Path, title: bool) -> LocalProbe {
    let Ok(mut reader) = image::ImageReader::open(path) else {
        return LocalProbe::Unknown;
    };
    // Stills and sequences use image::open, which selects by extension.
    // The title binder instead inspects the bytes before embedding the image.
    if title {
        let Ok(guessed) = reader.with_guessed_format() else {
            return LocalProbe::Unknown;
        };
        reader = guessed;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let supported = if title {
        matches!(
            reader.format(),
            Some(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP)
        )
    } else {
        crate::visual::is_image(path)
    };
    if supported && reader.decode().is_ok() {
        LocalProbe::Readable
    } else {
        LocalProbe::Unsupported
    }
}

/// Match the playlist and image sequence source dispatch exactly.
#[must_use]
pub fn is_still(path: &Path) -> bool {
    crate::visual::is_image(path)
}

#[must_use]
pub fn playlist_media(
    backend: &FfmpegCliBackend,
    path: &Path,
    cancelled: &AtomicBool,
) -> LocalProbe {
    let video = local_media(backend, path, false, cancelled);
    if video == LocalProbe::Unsupported && !cancelled.load(std::sync::atomic::Ordering::Relaxed) {
        return local_media(backend, path, true, cancelled);
    }
    video
}

/// Discover identifiers without activating cameras or changing capture modes.
#[cfg(windows)]
#[must_use]
pub fn video_inventory(backend: &FfmpegCliBackend) -> Option<Vec<String>> {
    crate::capture_win::readiness_camera_inventory(backend)
        .map(|devices| devices.into_iter().map(|device| device.device_id).collect())
}

#[cfg(target_os = "linux")]
#[must_use]
pub fn video_inventory(_backend: &FfmpegCliBackend) -> Option<Vec<String>> {
    match std::fs::read_dir("/sys/class/video4linux") {
        Ok(entries) => Some(
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    let name = entry.file_name();
                    let name = name.to_str()?;
                    name.strip_prefix("video")
                        .and_then(|index| index.parse::<u32>().ok())?;
                    Some(format!("/dev/{name}"))
                })
                .collect(),
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
        Err(_) => None,
    }
}

#[cfg(target_os = "macos")]
#[must_use]
pub fn video_inventory(backend: &FfmpegCliBackend) -> Option<Vec<String>> {
    crate::capture_macos::readiness_cameras(backend)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
#[must_use]
pub fn video_inventory(_backend: &FfmpegCliBackend) -> Option<Vec<String>> {
    None
}

// FFmpeg reports the device list on stderr and then exits with an input error.
#[cfg(target_os = "macos")]
pub(crate) fn avfoundation_listing(backend: &FfmpegCliBackend) -> Option<Vec<u8>> {
    ffmpeg::device_listing(
        backend.ffmpeg().args([
            "-hide_banner",
            "-f",
            "avfoundation",
            "-list_devices",
            "true",
            "-i",
            "",
        ]),
        Duration::from_secs(2),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stills_require_decodable_pixels_and_the_playback_extension() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("frame.png");
        image::RgbaImage::new(32, 32).save(&path).unwrap();
        assert!(is_still(&path));
        assert_eq!(image_media(&path, false), LocalProbe::Readable);
        let bytes = std::fs::read(&path).unwrap();
        let renamed = path.with_extension("jpg");
        std::fs::write(&renamed, &bytes).unwrap();
        assert_eq!(image_media(&renamed, false), LocalProbe::Unsupported);
        assert_eq!(image_media(&renamed, true), LocalProbe::Readable);
        std::fs::write(&path, &bytes[..41]).unwrap();
        assert_eq!(image_media(&path, false), LocalProbe::Unsupported);
        assert_eq!(image_media(&path, true), LocalProbe::Unsupported);
    }

    #[test]
    fn playlist_accepts_audio_only_entries() {
        let Some(backend) = crate::tests::ffmpeg() else {
            return;
        };
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("audio.wav");
        let stop = AtomicBool::new(false);
        let mut command = backend.ffmpeg();
        command
            .args(["-v", "error", "-f", "lavfi", "-i", "anullsrc", "-t", "0.1"])
            .arg(&path);
        ffmpeg::capture(&mut command, Duration::from_secs(5), &stop).unwrap();
        assert_eq!(
            local_media(&backend, &path, false, &stop),
            LocalProbe::Unsupported
        );
        assert_eq!(playlist_media(&backend, &path, &stop), LocalProbe::Readable);
    }

    #[test]
    fn missing_tools_have_no_encoder_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let backend = FfmpegCliBackend::new(crate::FfmpegPaths {
            ffmpeg: Some(temp.path().join("missing-ffmpeg")),
            ffprobe: Some(temp.path().join("missing-ffprobe")),
        });
        let tools = Tools::probe(&backend, &AtomicBool::new(false));
        assert!(!tools.ffmpeg.1);
        assert!(!tools.ffprobe.1);
        assert_eq!(
            tools.listed_choices(EncoderPreference::AutoHw, VideoCodec::H264),
            None
        );
    }

    #[test]
    fn listed_encoder_inventory_exposes_fallback_without_opening_an_encoder() {
        let tools = Tools {
            ffmpeg: (ToolOrigin::Bundled, true),
            ffprobe: (ToolOrigin::Bundled, true),
            encoders: Some(BTreeSet::from(["libx264".to_owned()])),
        };
        assert_eq!(
            tools.listed_choices(EncoderPreference::AutoHw, VideoCodec::H264),
            Some((Some(EncoderPreference::Software), true)),
        );
        assert_eq!(
            tools.listed_choices(EncoderPreference::AutoHw, VideoCodec::Hevc),
            Some((None, false))
        );
    }
}
