use std::{
    io::Write as _,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

use openmix_core::{
    CueHealthIssue, InputId, InputSourceConfig, StudioSnapshot,
    preflight::{Check, CheckCode as C, CheckTarget as T, Codec, Encoder},
};
use openmix_ui::MediaIssue;
use openmix_video::{
    DiskSpace as _, EncoderPreference, FfmpegCliBackend, MIN_START_DISK_BYTES, OutputSinkConfig,
    SystemDiskSpace, VideoCodec, VideoEncodeSettings, WARN_DISK_BYTES, preflight::Tools,
};

use super::media::{self, Kind};

fn vertical_checks(snapshot: &StudioSnapshot, config: &OutputSinkConfig) -> Vec<Check> {
    let mut checks = Vec::new();
    if snapshot.outputs.dual_canvas.enabled {
        return checks;
    }
    let vertical = openmix_core::OutputRoutingSource::VerticalProgram;
    let mut warn = |target, channel| {
        let mut check = Check::new(C::DualCanvasDisabledForRoute, target);
        check.details.channel = channel;
        checks.push(check);
    };
    for stream in &config.streams {
        if stream.enabled && stream.video_source == vertical {
            warn(T::Stream, Some(u32::from(stream.channel)));
        }
    }
    if config.recording.video_source == vertical {
        warn(T::ProgramRecording, None);
    }
    if snapshot.outputs.recording.dual_record
        && config
            .dual_recording
            .as_ref()
            .is_some_and(|p| p.video_source == vertical)
    {
        warn(T::DualRecording, None);
    }
    if config.external.video_source == vertical || snapshot.outputs.external.source == vertical {
        warn(T::ExternalOutput, None);
    }
    checks
}

#[test]
fn disabled_canvas_warns_for_each_selected_output() {
    use openmix_core::{
        OutputRoutingSource::VerticalProgram, ProductionSettings, preflight::Severity,
    };
    let mut snapshot = StudioSnapshot::new(ProductionSettings::default());
    let mut config = OutputSinkConfig::default();
    config.recording.video_source = VerticalProgram;
    config.dual_recording = Some(config.recording.clone());
    snapshot.outputs.recording.dual_record = true;
    config.streams[1].enabled = true;
    config.streams[1].video_source = VerticalProgram;
    config.external.video_source = VerticalProgram;
    let checks = vertical_checks(&snapshot, &config);
    assert_eq!(checks.len(), 4);
    assert_eq!(checks[0].details.channel, Some(2));
    assert!(
        checks
            .iter()
            .all(|c| c.code == C::DualCanvasDisabledForRoute
                && c.code.severity() == Severity::Warning)
    );
    snapshot.outputs.dual_canvas.enabled = true;
    assert_eq!(vertical_checks(&snapshot, &config), Vec::<Check>::new());
}

pub(super) fn assess(
    snapshot: &StudioSnapshot,
    config: &OutputSinkConfig,
    deadline: Instant,
    stop: &AtomicBool,
) -> (Vec<Check>, Vec<MediaIssue>) {
    let backend = FfmpegCliBackend::new(openmix_video::FfmpegPaths::default());
    let tools = Tools::probe(&backend, stop);
    let mut checks = vertical_checks(snapshot, config);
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

    for (directory, cameras) in replay_directories(&snapshot.replay.config) {
        if timed_out(deadline, stop) {
            return (checks, issues);
        }
        let check = replay_destination(&snapshot.replay.config, directory, cameras);
        checks.push(check);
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
    append_media_checks(
        snapshot,
        &backend,
        tools.ffprobe.1,
        deadline,
        stop,
        &mut checks,
        &mut issues,
    );
    if timed_out(deadline, stop) {
        return (checks, issues);
    }
    append_rundown_checks(snapshot, &mut checks);
    (checks, issues)
}

fn append_media_checks(
    snapshot: &StudioSnapshot,
    backend: &FfmpegCliBackend,
    ffprobe: bool,
    deadline: Instant,
    stop: &AtomicBool,
    checks: &mut Vec<Check>,
    issues: &mut Vec<MediaIssue>,
) {
    let assets = media::assets(snapshot, stop);
    for asset in assets {
        if timed_out(deadline, stop) {
            return;
        }
        let result = media::probe(&asset, backend, ffprobe, stop);
        let stale_duration = matches!(result.code, C::MediaReadable | C::MediaUnchecked)
            .then(|| media::stale_trim_duration(snapshot, &asset, result.duration_ms))
            .flatten();
        if result.code != C::MediaReadable
            && let Some(target) = asset.target
        {
            issues.push(MediaIssue {
                check_index: checks.len(),
                target,
                path: asset.path,
                directory: asset.kind == Kind::Sequence,
            });
        }
        let mut check = Check::new(result.code, asset.category);
        check.item_id = Some(asset.item);
        check.details.channel = asset.channel;
        checks.push(check);
        if let Some(duration_ms) = stale_duration {
            let mut warning = Check::new(C::MediaTrimStale, asset.category);
            warning.item_id = Some(asset.item);
            warning.details.channel = asset.channel;
            warning.details.media_duration_ms = Some(duration_ms);
            checks.push(warning);
        }
    }
}

fn append_rundown_checks(snapshot: &StudioSnapshot, checks: &mut Vec<Check>) {
    if snapshot.rundown.cue_faults.is_empty() {
        return;
    }
    for (index, cue) in snapshot.rundown.definition.cues.iter().enumerate() {
        if cue.skipped {
            continue;
        }
        let Some(&issue) = snapshot.rundown.cue_health(cue.id) else {
            continue;
        };
        let mut check = Check::new(C::RundownTargetMissing, T::RundownCue);
        check.item_id = cue_issue_input_id(issue);
        check.details.channel = u32::try_from(index + 1).ok();
        check.details.cue_id = Some(cue.id);
        check.details.rundown_issue = Some(issue);
        checks.push(check);
    }
}

const fn cue_issue_input_id(issue: CueHealthIssue) -> Option<InputId> {
    use CueHealthIssue as I;
    match issue {
        I::MissingInput { input_id }
        | I::NotAPlaylistInput { input_id }
        | I::PlaylistIndexOutOfRange { input_id, .. }
        | I::MissingCuePoint { input_id, .. }
        | I::NotATitleInput { input_id }
        | I::NotAMediaInput { input_id } => Some(input_id),
        I::MissingDataSource { .. } | I::StingerNotConfigured { .. } => None,
    }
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

fn replay_destination(
    config: &openmix_core::ReplayConfig,
    directory: std::path::PathBuf,
    cameras: Vec<u8>,
) -> Check {
    let target = T::ReplayStorage;
    let minimum = u64::from(config.min_free_disk_mb) << 20;
    let mut check = if directory.canonicalize().is_ok_and(|resolved| {
        openmix_core::ReplayConfig::is_safe_resolved_storage_directory(&resolved)
    }) {
        destination_with_limits(target, &directory, minimum, None)
    } else {
        Check::new(C::DestinationInaccessible, target)
    };
    check.details.channel = cameras.first().copied().map(u32::from);
    check.details.cameras = cameras;
    check.details.directory = Some(directory);
    check
}

fn replay_directories(
    config: &openmix_core::ReplayConfig,
) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut directories = std::collections::BTreeMap::<_, Vec<_>>::new();
    if config.storage_mode == openmix_core::ReplayStorageMode::Disk {
        for (camera, input) in (1_u8..=4).zip(config.camera_inputs) {
            let path = Path::new(config.storage_directory_for_camera(camera).trim());
            if input.is_some()
                || config
                    .camera_storage_directories
                    .contains_key(&camera.to_string())
            {
                directories
                    .entry(path.to_path_buf())
                    .or_default()
                    .push(camera);
            }
        }
    }
    directories
}

fn destination(target: T, configured: &Path) -> Check {
    destination_with_limits(
        target,
        configured,
        MIN_START_DISK_BYTES,
        Some(WARN_DISK_BYTES),
    )
}

fn destination_with_limits(
    target: T,
    configured: &Path,
    minimum: u64,
    warning: Option<u64>,
) -> Check {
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
    let code = disk_code(available, minimum, warning);
    let mut check = Check::new(
        if writable.is_err() && code != C::DiskInsufficient {
            C::DestinationInaccessible
        } else {
            code
        },
        target,
    );
    check.details.available_bytes = available;
    check.details.required_bytes = Some(minimum);
    check.details.warning_bytes = warning;
    check
}

fn disk_code(available: Option<u64>, minimum: u64, warning: Option<u64>) -> C {
    match available {
        None => C::DiskUnknown,
        Some(bytes) if bytes < minimum || (warning.is_none() && bytes == minimum) => {
            C::DiskInsufficient
        }
        Some(bytes) if warning.is_some_and(|threshold| bytes < threshold) => C::DiskLow,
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
        assert_eq!(
            disk_code(None, MIN_START_DISK_BYTES, Some(WARN_DISK_BYTES)),
            C::DiskUnknown
        );
        assert_eq!(
            disk_code(
                Some(MIN_START_DISK_BYTES - 1),
                MIN_START_DISK_BYTES,
                Some(WARN_DISK_BYTES)
            ),
            C::DiskInsufficient
        );
        assert_eq!(
            disk_code(
                Some(MIN_START_DISK_BYTES),
                MIN_START_DISK_BYTES,
                Some(WARN_DISK_BYTES)
            ),
            C::DiskLow
        );
        assert_eq!(
            disk_code(
                Some(WARN_DISK_BYTES - 1),
                MIN_START_DISK_BYTES,
                Some(WARN_DISK_BYTES)
            ),
            C::DiskLow
        );
        assert_eq!(
            disk_code(
                Some(WARN_DISK_BYTES),
                MIN_START_DISK_BYTES,
                Some(WARN_DISK_BYTES)
            ),
            C::DestinationWritable
        );
    }

    #[test]
    fn removal_is_distinct_from_a_failed_inventory() {
        let inventory = vec!["camera-1".into()];
        assert_eq!(video_status(Some(&inventory), "camera-2"), C::DeviceMissing);
        assert_eq!(video_status(None, "camera-2"), C::DeviceUnknown);
    }

    const BMP_1X1: [u8; 58] = [
        0x42, 0x4D, 58, 0, 0, 0, 0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1,
        0, 24, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0,
    ];

    #[test]
    fn stale_trim_bounds_emit_nonblocking_warnings_without_media_relink_issues() {
        use openmix_core::{
            CoreCommand, FrameRate, InputCategory, PlaylistEntry, ProductionSettings, StudioEngine,
            preflight::Severity,
        };

        let temp = tempfile::tempdir().unwrap();
        let seq_dir = temp.path().join("seq");
        std::fs::create_dir(&seq_dir).unwrap();
        for frame in 0..5 {
            std::fs::write(seq_dir.join(format!("frame_{frame:02}.bmp")), BMP_1X1).unwrap();
        }
        let still = temp.path().join("slide.bmp");
        std::fs::write(&still, BMP_1X1).unwrap();

        let mut engine = StudioEngine::new(ProductionSettings::default());
        let seq_id = InputId::new();
        engine
            .apply(CoreCommand::AddInput {
                id: Some(seq_id),
                title: "Short Sequence".into(),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::ImageSequence {
                    directory: seq_dir.to_str().unwrap().to_owned(),
                    fps: FrameRate { num: 10, den: 1 },
                },
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();
        engine
            .apply(CoreCommand::SetInputTrim {
                input: seq_id,
                entry: None,
                mark_in_ms: None,
                mark_out_ms: Some(1_000),
                skip_segments: Vec::new(),
                cues: Vec::new(),
            })
            .unwrap();

        let playlist_id = InputId::new();
        let mut stale_entry = PlaylistEntry::new(still.to_str().unwrap(), "Stale Slide", 2_000);
        stale_entry.mark_out_ms = Some(5_000);
        let mut ok_entry = PlaylistEntry::new(still.to_str().unwrap(), "Valid Slide", 5_000);
        ok_entry.mark_out_ms = Some(4_000);
        engine
            .apply(CoreCommand::AddInput {
                id: Some(playlist_id),
                title: "Slides".into(),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::Playlist {
                    items: vec![stale_entry, ok_entry],
                    shuffle: false,
                },
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();

        let snapshot = engine.snapshot();
        let backend = FfmpegCliBackend::new(openmix_video::FfmpegPaths::default());
        let stop = AtomicBool::new(false);
        let mut checks = Vec::new();
        let mut issues = Vec::new();
        append_media_checks(
            &snapshot,
            &backend,
            false,
            Instant::now() + super::super::PROBE_LIMIT,
            &stop,
            &mut checks,
            &mut issues,
        );

        assert!(issues.is_empty());
        let stale: Vec<_> = checks
            .iter()
            .filter(|check| check.code == C::MediaTrimStale)
            .collect();
        assert_eq!(stale.len(), 2);
        assert_eq!(stale[0].severity, Severity::Warning);
        assert_eq!(stale[0].target, T::InputMedia);
        assert_eq!(stale[0].item_id, Some(seq_id));
        assert_eq!(stale[0].details.media_duration_ms, Some(500));

        assert_eq!(stale[1].severity, Severity::Warning);
        assert_eq!(stale[1].target, T::PlaylistEntry);
        assert_eq!(stale[1].item_id, Some(playlist_id));
        assert_eq!(stale[1].details.channel, Some(1));
        assert_eq!(stale[1].details.media_duration_ms, Some(2_000));
    }

    #[test]
    fn missing_rundown_targets_emit_nonblocking_warnings_and_ignore_skipped_cues() {
        use openmix_core::{
            CoreCommand, CueId, DataSourceId, InputCategory, ProductionSettings, RundownCue,
            RundownCueAction, RundownDataRowOperation, StudioEngine, TestPatternKind,
            preflight::Severity,
        };

        let mut engine = StudioEngine::new(ProductionSettings::default());
        let live_input = InputId::new();
        engine
            .apply(CoreCommand::AddInput {
                id: Some(live_input),
                title: "Camera 1".into(),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::TestPattern {
                    pattern: TestPatternKind::SmpteBars,
                    animated: false,
                },
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();

        let healthy_cue = CueId::new();
        let missing_input = InputId::new();
        let broken_input_cue = CueId::new();
        let missing_source = DataSourceId::new();
        let broken_data_cue = CueId::new();
        let skipped_cue = CueId::new();

        let switch_cue = |id, title: &str, input_id| {
            RundownCue::new(
                id,
                title,
                RundownCueAction::SwitchProgram {
                    input_id,
                    playlist_index: None,
                    cue_point_id: None,
                    overlay_action: None,
                },
            )
        };
        let mut skipped = switch_cue(skipped_cue, "Skipped Broken Cue", missing_input);
        skipped.skipped = true;
        for cue in [
            switch_cue(healthy_cue, "Take Cam 1", live_input),
            switch_cue(broken_input_cue, "Take Missing Cam", missing_input),
            RundownCue::new(
                broken_data_cue,
                "Advance Score",
                RundownCueAction::DataSourceRow {
                    source_id: missing_source,
                    operation: RundownDataRowOperation::Step { delta: 1 },
                },
            ),
            skipped,
        ] {
            engine
                .apply(CoreCommand::RundownAddCue {
                    cue,
                    insert_at: None,
                })
                .unwrap();
        }

        let mut checks = Vec::new();
        append_rundown_checks(engine.state(), &mut checks);
        assert_eq!(checks.len(), 2);

        assert_eq!(checks[0].code, C::RundownTargetMissing);
        assert_eq!(checks[0].severity, Severity::Warning);
        assert_eq!(checks[0].target, T::RundownCue);
        assert_eq!(checks[0].item_id, Some(missing_input));
        assert_eq!(checks[0].details.channel, Some(2));
        assert_eq!(checks[0].details.cue_id, Some(broken_input_cue));
        assert_eq!(
            checks[0].details.rundown_issue,
            Some(CueHealthIssue::MissingInput {
                input_id: missing_input,
            })
        );

        assert_eq!(checks[1].code, C::RundownTargetMissing);
        assert_eq!(checks[1].severity, Severity::Warning);
        assert_eq!(checks[1].target, T::RundownCue);
        assert_eq!(checks[1].item_id, None);
        assert_eq!(checks[1].details.channel, Some(3));
        assert_eq!(checks[1].details.cue_id, Some(broken_data_cue));
        assert_eq!(
            checks[1].details.rundown_issue,
            Some(CueHealthIssue::MissingDataSource {
                source_id: missing_source,
            })
        );

        engine
            .apply(CoreCommand::RundownSetCueSkipped {
                cue_id: broken_input_cue,
                skipped: true,
            })
            .unwrap();
        checks.clear();
        append_rundown_checks(engine.state(), &mut checks);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].details.cue_id, Some(broken_data_cue));
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;

    #[test]
    fn preflight_checks_each_distinct_replay_destination() {
        let root = tempfile::tempdir().unwrap();
        let primary = root.path().join("primary");
        let secondary = root.path().join("secondary");
        let inaccessible = root.path().join("file");
        std::fs::create_dir(&primary).unwrap();
        std::fs::create_dir(&secondary).unwrap();
        std::fs::write(&inaccessible, b"file").unwrap();
        let mut config = openmix_core::ReplayConfig {
            storage_mode: openmix_core::ReplayStorageMode::Disk,
            storage_directory: primary.to_string_lossy().into_owned(),
            camera_inputs: std::array::from_fn(|_| Some(InputId::new())),
            min_free_disk_mb: 256,
            ..openmix_core::ReplayConfig::default()
        };
        config
            .camera_storage_directories
            .insert("2".into(), secondary.to_string_lossy().into_owned());
        config
            .camera_storage_directories
            .insert("4".into(), inaccessible.to_string_lossy().into_owned());
        let checks: Vec<_> = replay_directories(&config)
            .into_iter()
            .map(|(directory, cameras)| replay_destination(&config, directory, cameras))
            .collect();
        assert_eq!(checks.len(), 3);
        for (path, cameras) in [(&primary, &[1, 3][..]), (&secondary, &[2][..])] {
            let check = checks
                .iter()
                .find(|check| check.details.cameras == cameras)
                .unwrap();
            let free = check.details.available_bytes.unwrap();
            assert_eq!(
                check.code,
                if free > 256 << 20 {
                    C::DestinationWritable
                } else {
                    C::DiskInsufficient
                }
            );
            assert_eq!(check.details.directory.as_deref(), Some(path.as_path()));
            assert_eq!(check.details.required_bytes, Some(256 << 20));
        }
        let failed = checks
            .iter()
            .find(|check| check.details.cameras == [4])
            .unwrap();
        assert_eq!(failed.code, C::DestinationInaccessible);
        assert_eq!(
            failed.details.directory.as_deref(),
            Some(inaccessible.as_path())
        );
    }
}
