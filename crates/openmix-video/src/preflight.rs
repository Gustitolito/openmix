//! Non-opening asset and encoder inventory probes for preflight.

use std::{collections::BTreeSet, path::Path, sync::atomic::AtomicBool, time::Duration};

use openmix_core::preflight::ToolOrigin;
use serde::Deserialize;

use crate::{EncoderPreference, FfmpegCliBackend, HwAccelProbe, VideoCodec, ffmpeg, hardware};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalProbe {
    Readable,
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalMediaProbe {
    pub status: LocalProbe,
    pub duration_ms: Option<u64>,
}

impl LocalMediaProbe {
    #[must_use]
    pub const fn new(status: LocalProbe, duration_ms: Option<u64>) -> Self {
        Self {
            status,
            duration_ms,
        }
    }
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

/// Check container/stream metadata and optional duration without decoding or
/// allowing referenced network protocols.
#[must_use]
pub fn local_media_probe(
    backend: &FfmpegCliBackend,
    path: &Path,
    audio: bool,
    cancelled: &AtomicBool,
) -> LocalMediaProbe {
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
            "stream=codec_name,duration:format=duration",
            "-of",
            "json",
            "-i",
        ])
        .arg(path);
    // A timeout or an unavailable subprocess is indeterminate. A normal
    // probe failure or a container with no compatible stream is unsupported.
    match ffmpeg::capture_result(&mut command, Duration::from_secs(2), cancelled) {
        Ok(bytes) => parse_local_media_probe(&bytes),
        Err(ffmpeg::CaptureFailure::Exit) => LocalMediaProbe::new(LocalProbe::Unsupported, None),
        Err(ffmpeg::CaptureFailure::Unknown) => LocalMediaProbe::new(LocalProbe::Unknown, None),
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
    local_media_probe(backend, path, audio, cancelled).status
}

#[derive(Default, Deserialize)]
struct PreflightProbeJson {
    #[serde(default)]
    streams: Vec<PreflightStreamJson>,
    #[serde(default)]
    format: PreflightFormatJson,
}

#[derive(Default, Deserialize)]
struct PreflightFormatJson {
    duration: Option<String>,
}

#[derive(Default, Deserialize)]
struct PreflightStreamJson {
    codec_name: Option<String>,
    duration: Option<String>,
}

fn parse_local_media_probe(bytes: &[u8]) -> LocalMediaProbe {
    let Ok(parsed) = serde_json::from_slice::<PreflightProbeJson>(bytes) else {
        return LocalMediaProbe::new(LocalProbe::Unsupported, None);
    };
    let Some(stream) = parsed.streams.iter().find(|stream| {
        stream
            .codec_name
            .as_deref()
            .map(str::trim)
            .is_some_and(|codec| !codec.is_empty() && codec != "unknown")
    }) else {
        return LocalMediaProbe::new(LocalProbe::Unsupported, None);
    };
    let duration_ms = parsed
        .format
        .duration
        .as_deref()
        .and_then(parse_duration_ms)
        .or_else(|| stream.duration.as_deref().and_then(parse_duration_ms));
    LocalMediaProbe::new(LocalProbe::Readable, duration_ms)
}

fn parse_duration_ms(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    let (seconds, part) = raw.split_once('.').unwrap_or((raw, ""));
    let whole = seconds.parse::<u64>().ok()?.checked_mul(1_000)?;
    let mut millis = 0_u64;
    for (index, digit) in part.bytes().take(3).enumerate() {
        if !digit.is_ascii_digit() {
            return None;
        }
        millis += u64::from(digit - b'0') * [100, 10, 1][index];
    }
    if part.bytes().skip(3).any(|digit| !digit.is_ascii_digit()) {
        return None;
    }
    whole.checked_add(millis).filter(|&ms| ms > 0)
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
pub fn playlist_media_probe(
    backend: &FfmpegCliBackend,
    path: &Path,
    cancelled: &AtomicBool,
) -> LocalMediaProbe {
    let video = local_media_probe(backend, path, false, cancelled);
    if video.status == LocalProbe::Unsupported
        && !cancelled.load(std::sync::atomic::Ordering::Relaxed)
    {
        return local_media_probe(backend, path, true, cancelled);
    }
    video
}

#[must_use]
pub fn playlist_media(
    backend: &FfmpegCliBackend,
    path: &Path,
    cancelled: &AtomicBool,
) -> LocalProbe {
    playlist_media_probe(backend, path, cancelled).status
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
        let probed = playlist_media_probe(&backend, &path, &stop);
        assert_eq!(probed.status, LocalProbe::Readable);
        assert!(
            probed
                .duration_ms
                .is_some_and(|duration| (50..=250).contains(&duration)),
            "unexpected probed duration: {probed:?}"
        );
        assert_eq!(playlist_media(&backend, &path, &stop), LocalProbe::Readable);
    }

    #[test]
    fn local_media_probe_parses_stream_and_duration_metadata() {
        let with_format = br#"{"streams":[{"codec_name":"h264","duration":"2.0"}],"format":{"duration":"1.2509"}}"#;
        assert_eq!(
            parse_local_media_probe(with_format),
            LocalMediaProbe::new(LocalProbe::Readable, Some(1_250))
        );

        let stream_fallback =
            br#"{"streams":[{"codec_name":"aac","duration":"3.5"}],"format":{"duration":"N/A"}}"#;
        assert_eq!(
            parse_local_media_probe(stream_fallback),
            LocalMediaProbe::new(LocalProbe::Readable, Some(3_500))
        );

        let zero_duration =
            br#"{"streams":[{"codec_name":"h264"}],"format":{"duration":"0.000000"}}"#;
        assert_eq!(
            parse_local_media_probe(zero_duration),
            LocalMediaProbe::new(LocalProbe::Readable, None)
        );

        let unknown_codec =
            br#"{"streams":[{"codec_name":"unknown"}],"format":{"duration":"5.0"}}"#;
        assert_eq!(
            parse_local_media_probe(unknown_codec),
            LocalMediaProbe::new(LocalProbe::Unsupported, None)
        );

        assert_eq!(
            parse_local_media_probe(b"not json"),
            LocalMediaProbe::new(LocalProbe::Unsupported, None)
        );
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
