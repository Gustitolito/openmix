use std::{
    io::Write as _,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

use openmix_core::{
    InputSourceConfig, StudioSnapshot,
    preflight::{Check, CheckCode as C, CheckTarget as T, Codec, Encoder},
};
use openmix_ui::MediaIssue;
use openmix_video::{
    DiskSpace as _, EncoderPreference, FfmpegCliBackend, MIN_START_DISK_BYTES, OutputSinkConfig,
    SystemDiskSpace, VideoCodec, VideoEncodeSettings, WARN_DISK_BYTES, preflight::Tools,
};

use super::media::{self, Kind};

pub(super) fn assess(
    snapshot: &StudioSnapshot,
    config: &OutputSinkConfig,
    deadline: Instant,
    stop: &AtomicBool,
) -> (Vec<Check>, Vec<MediaIssue>) {
    let backend = FfmpegCliBackend::new(openmix_video::FfmpegPaths::default());
    let tools = Tools::probe(&backend, stop);
    let mut checks = Vec::new();
    let mut issues = Vec::new();
    for (target, (origin, available)) in [(T::Ffmpeg, tools.ffmpeg), (T::Ffprobe, tools.ffprobe)] {
        let mut check = Check::new(
            if available {
                C::ToolAvailable
            } else {
                C::ToolUnavailable
            },
            target,
        );
        check.details.tool_origin = Some(origin);
        checks.push(check);
    }

    let mut reports = vec![
        (T::ProgramRecording, None, &config.recording.video),
        (T::IsoRecording, None, &config.iso_recorder.video),
    ];
    if let Some(dual) = &config.dual_recording {
        reports.push((T::DualRecording, None, &dual.video));
    }
    for stream in config.streams.iter().filter(|profile| profile.enabled) {
        reports.push((T::Stream, Some(u32::from(stream.channel)), &stream.video));
    }
    for (target, channel, video) in reports {
        let mut check = encoder(&tools, target, video);
        check.details.channel = channel;
        checks.push(check);
    }

    let mut directories = vec![
        (T::ProgramRecording, config.recording.directory.as_path()),
        (T::IsoRecording, config.iso_recorder.directory.as_path()),
    ];
    if let Some(dual) = &config.dual_recording {
        directories.push((T::DualRecording, dual.directory.as_path()));
    }
    for (target, directory) in directories {
        if timed_out(deadline, stop) {
            return (checks, issues);
        }
        checks.push(destination(target, directory));
    }

    let video = snapshot
        .inputs
        .iter()
        .any(|input| matches!(input.source, InputSourceConfig::CaptureDevice { .. }))
        .then(|| openmix_video::preflight::video_inventory(&backend))
        .flatten();
    for input in &snapshot.inputs {
        if timed_out(deadline, stop) {
            return (checks, issues);
        }
        let mut check = match &input.source {
            InputSourceConfig::CaptureDevice { device_id, .. } => {
                Check::new(video_status(video.as_deref(), device_id), T::VideoCapture)
            }
            InputSourceConfig::AudioDevice {
                device_id,
                app_audio,
                loopback,
                ..
            } => Check::new(
                openmix_audio::preflight::capture_status(device_id, *loopback, app_audio.as_ref()),
                T::AudioCapture,
            ),
            _ => continue,
        };
        check.item_id = Some(input.id);
        checks.push(check);
    }
    let assets = media::assets(snapshot, stop);
    for asset in assets {
        if timed_out(deadline, stop) {
            return (checks, issues);
        }
        let code = media::probe(&asset, &backend, tools.ffprobe.1, stop);
        if code != C::MediaReadable
            && let Some(target) = asset.target
        {
            issues.push(MediaIssue {
                check_index: checks.len(),
                target,
                path: asset.path,
                directory: asset.kind == Kind::Sequence,
            });
        }
        let mut check = Check::new(code, asset.category);
        check.item_id = Some(asset.item);
        check.details.channel = asset.channel;
        checks.push(check);
    }
    (checks, issues)
}

pub(super) fn timed_out(deadline: Instant, stop: &AtomicBool) -> bool {
    if Instant::now() >= deadline {
        stop.store(true, Ordering::Relaxed);
    }
    stop.load(Ordering::Relaxed)
}

fn video_status(inventory: Option<&[String]>, id: &str) -> C {
    if id.is_empty() {
        return C::DeviceUnknown;
    }
    let Some(inventory) = inventory else {
        return C::DeviceUnknown;
    };
    if !inventory.iter().any(|entry| {
        if cfg!(windows) {
            entry.eq_ignore_ascii_case(id)
        } else {
            entry == id
        }
    }) {
        return C::DeviceMissing;
    }
    #[cfg(target_os = "linux")]
    {
        // Check permissions using effective IDs without opening the capture device.
        if let Err(error) = rustix::fs::accessat(
            rustix::fs::CWD,
            id,
            rustix::fs::Access::READ_OK | rustix::fs::Access::WRITE_OK,
            rustix::fs::AtFlags::EACCESS,
        ) {
            return match error {
                rustix::io::Errno::NOENT => C::DeviceMissing,
                rustix::io::Errno::ACCESS | rustix::io::Errno::PERM => C::DevicePermissionDenied,
                rustix::io::Errno::BUSY => C::DeviceBusy,
                _ => C::DeviceUnknown,
            };
        }
    }
    C::DevicePresent
}

fn destination(target: T, configured: &Path) -> Check {
    if !media::local_path(configured) {
        return Check::new(C::DestinationInaccessible, target);
    }
    let available = SystemDiskSpace.available_bytes(configured).ok();
    let writable = tempfile::Builder::new()
        .prefix(".openmix-preflight-")
        .tempfile_in(configured)
        .and_then(|mut file| {
            file.write_all(&[0])?;
            file.close()
        });
    let code = disk_code(available);
    let mut check = Check::new(
        if writable.is_err() && code != C::DiskInsufficient {
            C::DestinationInaccessible
        } else {
            code
        },
        target,
    );
    check.details.available_bytes = available;
    check.details.required_bytes = Some(MIN_START_DISK_BYTES);
    check.details.warning_bytes = Some(WARN_DISK_BYTES);
    check
}

fn disk_code(available: Option<u64>) -> C {
    match available {
        None => C::DiskUnknown,
        Some(bytes) if bytes < MIN_START_DISK_BYTES => C::DiskInsufficient,
        Some(bytes) if bytes < WARN_DISK_BYTES => C::DiskLow,
        Some(_) => C::DestinationWritable,
    }
}

fn encoder(tools: &Tools, target: T, settings: &VideoEncodeSettings) -> Check {
    let listed = tools.listed_choices(settings.encoder, settings.codec);
    let available = tools.ffmpeg.1 && listed.is_none_or(|(first, _)| first.is_some());
    let mut check = Check::new(
        if available {
            C::EncoderHeadroomUnknown
        } else {
            C::EncoderUnavailable
        },
        target,
    );
    check.details.preferred_encoder = Some(encoder_name(settings.encoder));
    check.details.codec = Some(match settings.codec {
        VideoCodec::H264 => Codec::H264,
        VideoCodec::Hevc => Codec::Hevc,
        VideoCodec::Av1 => Codec::Av1,
        VideoCodec::ProRes422 => Codec::ProRes422,
    });
    check.details.listed_encoder = listed.and_then(|(first, _)| first.map(encoder_name));
    check.details.software_fallback_listed = listed.map(|(_, software)| software);
    check
}

const fn encoder_name(preference: EncoderPreference) -> Encoder {
    match preference {
        EncoderPreference::AutoHw => Encoder::Auto,
        EncoderPreference::Nvenc => Encoder::Nvenc,
        EncoderPreference::Qsv => Encoder::Qsv,
        EncoderPreference::Amf => Encoder::Amf,
        EncoderPreference::Vaapi => Encoder::Vaapi,
        EncoderPreference::VideoToolbox => Encoder::VideoToolbox,
        EncoderPreference::Software => Encoder::Software,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_limits_match_recorder_boundaries() {
        assert_eq!(disk_code(None), C::DiskUnknown);
        assert_eq!(
            disk_code(Some(MIN_START_DISK_BYTES - 1)),
            C::DiskInsufficient
        );
        assert_eq!(disk_code(Some(MIN_START_DISK_BYTES)), C::DiskLow);
        assert_eq!(disk_code(Some(WARN_DISK_BYTES - 1)), C::DiskLow);
        assert_eq!(disk_code(Some(WARN_DISK_BYTES)), C::DestinationWritable);
    }

    #[test]
    fn removal_is_distinct_from_a_failed_inventory() {
        let inventory = vec!["camera-1".into()];
        assert_eq!(video_status(Some(&inventory), "camera-2"), C::DeviceMissing);
        assert_eq!(video_status(None, "camera-2"), C::DeviceUnknown);
    }
}
