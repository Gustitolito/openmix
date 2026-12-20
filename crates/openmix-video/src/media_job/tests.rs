use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use openmix_core::SkipSegment;

use crate::{
    DiskSpace, EncoderPreference, FfmpegCliBackend, FfmpegPaths, MIN_START_DISK_BYTES, VideoCodec,
};

use super::{
    AudioFadeSpec, BlackDetectConfig, DetectionKind, ExportMode, FrameAccurateOptions, JobId,
    JobSignals, JobSnapshot, JobState, JobTable, MediaAnalysisRequest, MediaAnalysisResult,
    MediaAnalyzer, MediaExportRequest, MediaExportResult, MediaExporter, MediaJobError,
    MediaJobService, ProposalRole, SilenceDetectConfig, TimeSpan, TrimSpec,
    analysis::{build_proposals, normalize_spans, parse_detection_lines},
    export::{build_frame_accurate_filtergraph, run_stream_copy},
    path::{ExportContainer, ExportStaging, check_disk_space, validate_destination},
    probe_local,
};

#[derive(Debug)]
struct FixedDisk(AtomicU64);

impl FixedDisk {
    fn new(bytes: u64) -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(bytes)))
    }
}

impl DiskSpace for FixedDisk {
    fn available_bytes(&self, _path: &Path) -> std::io::Result<u64> {
        Ok(self.0.load(Ordering::Relaxed))
    }
}

fn skip(start_ms: u64, end_ms: u64) -> SkipSegment {
    SkipSegment {
        start_ms,
        end_ms,
        label: None,
    }
}

fn wait_until_finished<T: Clone>(poll: impl Fn() -> Option<JobSnapshot<T>>) -> JobSnapshot<T> {
    let start = Instant::now();
    loop {
        let snapshot = poll().expect("submitted job must be tracked");
        if snapshot.state.is_finished() {
            return snapshot;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "media job did not finish within 60s"
        );
        thread::sleep(Duration::from_millis(15));
    }
}

fn assert_no_temp_artifacts(dir: &Path) {
    let entries: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".openmix-") && name != ".openmix-recovery-v1")
        .collect();
    assert!(
        entries.is_empty(),
        "unexpected temporary artifacts left behind: {entries:?}"
    );
}

#[test]
fn black_and_silence_parser_handles_eof_and_scientific_notation() {
    let lines = vec![
        "[blackdetect @ 0x1] black_start:3.33333e-05 black_end:1.00000e+00 black_duration:1".into(),
        "[blackdetect @ 0x1] black_start:2.5 black_end:3.5 black_duration:1".into(),
        "[blackdetect @ 0x1] black_start:4.5 black_end:5.6 black_duration:1.1".into(),
        "[silencedetect @ 0x2] silence_start: -0.00266667".into(),
        "[silencedetect @ 0x2] silence_end: 1.003 | silence_duration: 1.00567".into(),
        "[silencedetect @ 0x2] silence_start: 2.501".into(),
        "[silencedetect @ 0x2] silence_end: 3.502 | silence_duration: 1.001".into(),
        "[silencedetect @ 0x2] silence_start: 4.502".into(),
    ];
    let (raw_black, raw_silence) = parse_detection_lines(&lines, 5_500);
    let black = normalize_spans(raw_black, 5_500);
    let silence = normalize_spans(raw_silence, 5_500);
    assert_eq!(
        black,
        vec![
            TimeSpan {
                start_ms: 0,
                end_ms: 1_000,
            },
            TimeSpan {
                start_ms: 2_500,
                end_ms: 3_500,
            },
            TimeSpan {
                start_ms: 4_500,
                end_ms: 5_500,
            },
        ]
    );
    assert_eq!(
        silence,
        vec![
            TimeSpan {
                start_ms: 0,
                end_ms: 1_003,
            },
            TimeSpan {
                start_ms: 2_501,
                end_ms: 3_502,
            },
            TimeSpan {
                start_ms: 4_502,
                end_ms: 5_500,
            },
        ]
    );

    let (proposals, mark_in, mark_out, skips) = build_proposals(5_500, &black, &silence);
    assert_eq!(proposals.len(), 3);
    assert_eq!(proposals[0].role, ProposalRole::LeadingTrim);
    assert_eq!(proposals[0].kind, DetectionKind::BlackAndSilence);
    assert_eq!(proposals[1].role, ProposalRole::InteriorSkip);
    assert_eq!(proposals[1].kind, DetectionKind::BlackAndSilence);
    assert_eq!(proposals[2].role, ProposalRole::TrailingTrim);
    assert_eq!(proposals[2].kind, DetectionKind::BlackAndSilence);
    assert_eq!(mark_in, Some(1_000));
    assert_eq!(mark_out, Some(4_502));
    assert_eq!(
        skips,
        vec![TimeSpan {
            start_ms: 2_501,
            end_ms: 3_500,
        }]
    );

    let full = [TimeSpan {
        start_ms: 0,
        end_ms: 5_000,
    }];
    let (full_proposals, full_in, full_out, full_skips) = build_proposals(5_000, &full, &[]);
    assert!(
        full_proposals.is_empty(),
        "unexpected entries in {}",
        stringify!(full_proposals)
    );
    assert_eq!(full_in, None);
    assert_eq!(full_out, None);
    assert!(
        full_skips.is_empty(),
        "unexpected entries in {}",
        stringify!(full_skips)
    );
}

#[test]
fn kept_spans_validate_and_split_correctly() {
    let trim = TrimSpec {
        mark_in_ms: Some(1_000),
        mark_out_ms: Some(4_500),
        skip_segments: vec![skip(2_500, 3_500)],
    };
    assert_eq!(
        trim.kept_spans(5_500).unwrap(),
        vec![
            TimeSpan {
                start_ms: 1_000,
                end_ms: 2_500,
            },
            TimeSpan {
                start_ms: 3_500,
                end_ms: 4_500,
            },
        ]
    );

    let contiguous = TrimSpec {
        mark_in_ms: Some(0),
        mark_out_ms: Some(5_000),
        skip_segments: vec![skip(1_000, 2_000), skip(2_000, 3_000)],
    };
    assert_eq!(
        contiguous.kept_spans(5_000).unwrap(),
        vec![
            TimeSpan {
                start_ms: 0,
                end_ms: 1_000,
            },
            TimeSpan {
                start_ms: 3_000,
                end_ms: 5_000,
            },
        ]
    );

    let all_skipped = TrimSpec {
        mark_in_ms: Some(1_000),
        mark_out_ms: Some(2_000),
        skip_segments: vec![skip(1_000, 2_000)],
    };
    assert!(matches!(
        all_skipped.kept_spans(5_000),
        Err(MediaJobError::InvalidParameter { .. })
    ));
}

#[test]
fn validation_rejects_fades_in_stream_copy_and_invalid_params() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("source.mp4");
    fs::write(&src, b"placeholder").unwrap();

    let backend = FfmpegCliBackend::new(FfmpegPaths::default());
    let service = MediaJobService::with_disk_space(backend, FixedDisk::new(4 * 1024 * 1024 * 1024));

    for fades in [
        AudioFadeSpec {
            fade_in_ms: 100,
            ..AudioFadeSpec::default()
        },
        AudioFadeSpec {
            fade_out_ms: 100,
            ..AudioFadeSpec::default()
        },
        AudioFadeSpec {
            splice_crossfade_ms: 15,
            ..AudioFadeSpec::default()
        },
    ] {
        let req = MediaExportRequest {
            source: src.clone(),
            destination: dir.path().join("out.mp4"),
            sandbox_dir: None,
            mode: ExportMode::StreamCopy,
            trim: TrimSpec::default(),
            fades,
            encode: FrameAccurateOptions::default(),
            timeout: None,
        };
        assert!(matches!(
            service.export.submit(req),
            Err(MediaJobError::InvalidParameter { field: "fades", .. })
        ));
    }

    let bad_codec = MediaExportRequest {
        source: src.clone(),
        destination: dir.path().join("out.mp4"),
        sandbox_dir: None,
        mode: ExportMode::FrameAccurate,
        trim: TrimSpec::default(),
        fades: AudioFadeSpec::default(),
        encode: FrameAccurateOptions {
            video_codec: VideoCodec::ProRes422,
            ..FrameAccurateOptions::default()
        },
        timeout: None,
    };
    assert!(matches!(
        service.export.submit(bad_codec),
        Err(MediaJobError::InvalidParameter {
            field: "encode.video_codec",
            ..
        })
    ));

    let bad_analysis = MediaAnalysisRequest {
        source: src.clone(),
        black: None,
        silence: None,
        timeout: None,
    };
    assert!(matches!(
        service.analysis.submit(bad_analysis),
        Err(MediaJobError::InvalidParameter { .. })
    ));

    let bad_black = MediaAnalysisRequest {
        source: src.clone(),
        black: Some(BlackDetectConfig {
            picture_ratio: 1.5,
            ..BlackDetectConfig::default()
        }),
        silence: None,
        timeout: None,
    };
    assert!(matches!(
        service.analysis.submit(bad_black),
        Err(MediaJobError::InvalidParameter {
            field: "black.picture_ratio",
            ..
        })
    ));

    let bad_silence = MediaAnalysisRequest {
        source: src,
        black: None,
        silence: Some(SilenceDetectConfig {
            noise_db: 5.0,
            ..SilenceDetectConfig::default()
        }),
        timeout: None,
    };
    assert!(matches!(
        service.analysis.submit(bad_silence),
        Err(MediaJobError::InvalidParameter {
            field: "silence.noise_db",
            ..
        })
    ));
}

#[test]
fn destination_path_policy_enforces_sandbox_recovery_ads_and_no_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path().join("exports");
    let recovery = sandbox.join(".openmix-recovery-v1");
    fs::create_dir_all(&recovery).unwrap();

    let source = dir.path().join("clip.mp4");
    fs::write(&source, b"source-bytes").unwrap();
    let source_canon = fs::canonicalize(&source).unwrap();

    assert!(matches!(
        validate_destination(
            &source_canon,
            &sandbox.join("../escape.mp4"),
            Some(&sandbox),
        ),
        Err(MediaJobError::ForbiddenPath(_))
    ));
    for bad_name in ["clip.mp4:stream", "clip.mp4.", "clip.mp4 "] {
        assert!(matches!(
            validate_destination(&source_canon, &sandbox.join(bad_name), Some(&sandbox)),
            Err(MediaJobError::ForbiddenPath(_))
        ));
    }
    assert!(matches!(
        validate_destination(&source_canon, &recovery.join("out.mp4"), Some(&sandbox)),
        Err(MediaJobError::ForbiddenPath(_))
    ));
    assert!(matches!(
        validate_destination(
            &source_canon,
            &dir.path().join("outside.mp4"),
            Some(&sandbox),
        ),
        Err(MediaJobError::ForbiddenPath(_))
    ));
    assert!(matches!(
        validate_destination(&source_canon, &sandbox.join("run.exe"), Some(&sandbox)),
        Err(MediaJobError::InvalidParameter {
            field: "destination",
            ..
        })
    ));
    assert!(matches!(
        validate_destination(&source_canon, &source, None),
        Err(MediaJobError::ForbiddenPath(_))
    ));

    let existing = sandbox.join("already.mp4");
    let target = validate_destination(&source_canon, &existing, Some(&sandbox)).unwrap();
    let temp = ExportStaging::create(&target).unwrap();
    temp.write_file(temp.path(), "new-data").unwrap();
    // Another writer wins the destination after our job was admitted.
    fs::write(&existing, b"keep-me").unwrap();
    assert!(matches!(
        validate_destination(&source_canon, &existing, Some(&sandbox)),
        Err(MediaJobError::DestinationExists(_))
    ));
    assert_eq!(fs::read(&existing).unwrap(), b"keep-me");

    assert!(matches!(
        temp.commit_no_overwrite(),
        Err(MediaJobError::DestinationExists(_))
    ));
    drop(temp);
    assert_eq!(fs::read(&existing).unwrap(), b"keep-me");
    assert_no_temp_artifacts(&sandbox);

    let ok =
        validate_destination(&source_canon, &sandbox.join("clean.wav"), Some(&sandbox)).unwrap();
    assert_eq!(ok.container, ExportContainer::Wav);
}

#[cfg(any(unix, windows))]
#[test]
fn sandbox_rejects_a_parent_link_inserted_after_validation() {
    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path().join("exports");
    let parent = sandbox.join("subdir");
    let original = sandbox.join("original");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&parent).unwrap();
    fs::create_dir(&outside).unwrap();
    let source = dir.path().join("source.mp4");
    fs::write(&source, b"source").unwrap();
    let source = fs::canonicalize(source).unwrap();
    let destination = parent.join("out.mp4");
    let target = validate_destination(&source, &destination, Some(&sandbox)).unwrap();
    let temp = ExportStaging::create(&target).unwrap();
    temp.write_file(temp.path(), "export").unwrap();

    fs::rename(&parent, &original).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &parent).unwrap();
    #[cfg(windows)]
    {
        let junction = std::process::Command::new("cmd")
            .args(["/D", "/C", "mklink", "/J", "subdir", r"..\outside"])
            .current_dir(&sandbox)
            .output()
            .unwrap();
        assert!(
            junction.status.success(),
            "{}",
            String::from_utf8_lossy(&junction.stderr)
        );
    }
    let outside_staging = outside.join(temp.dir().file_name().unwrap());
    fs::create_dir(&outside_staging).unwrap();
    let outside_temp = outside_staging.join(temp.path().file_name().unwrap());
    fs::write(&outside_temp, b"outside").unwrap();
    assert!(matches!(
        validate_destination(&source, &destination, Some(&sandbox)),
        Err(MediaJobError::ForbiddenPath(_))
    ));
    assert!(matches!(
        ExportStaging::create(&target),
        Err(MediaJobError::ForbiddenPath(_))
    ));
    assert!(matches!(
        temp.commit_no_overwrite(),
        Err(MediaJobError::ForbiddenPath(_))
    ));
    assert!(!outside.join("out.mp4").exists());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    #[cfg(unix)]
    fs::remove_file(&parent).unwrap();
    #[cfg(windows)]
    fs::remove_dir(&parent).unwrap();
    fs::rename(original, &parent).unwrap();
    drop(temp);
    assert_eq!(fs::read(outside_temp).unwrap(), b"outside");
    assert_no_temp_artifacts(&parent);
}

#[test]
fn disk_space_policy_enforces_minimum_and_warns_below_threshold() {
    let dir = tempfile::tempdir().unwrap();
    let too_low = FixedDisk::new(MIN_START_DISK_BYTES - 1);
    assert!(matches!(
        check_disk_space(too_low.as_ref(), dir.path()),
        Err(MediaJobError::InsufficientDiskSpace {
            required_bytes: MIN_START_DISK_BYTES,
            ..
        })
    ));

    let warn_level = 1_024 * 1024 * 1024;
    let low_warn = FixedDisk::new(warn_level);
    assert_eq!(
        check_disk_space(low_warn.as_ref(), dir.path()).unwrap(),
        Some(warn_level)
    );

    let plenty = FixedDisk::new(4 * 1024 * 1024 * 1024);
    assert_eq!(check_disk_space(plenty.as_ref(), dir.path()).unwrap(), None);
}

#[test]
fn job_table_enforces_concurrency_limit_and_cancels() {
    let table = JobTable::<u32>::new(1);
    let entered = Arc::new(AtomicBool::new(false));
    let entered_worker = entered.clone();
    let id = table
        .spawn("test-blocking", move |signals| {
            entered_worker.store(true, Ordering::Release);
            while !signals.cancelled() {
                thread::sleep(Duration::from_millis(5));
            }
            Err(MediaJobError::Cancelled)
        })
        .unwrap();

    while !entered.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(2));
    }

    assert!(matches!(
        table.spawn("test-second", |_| Ok(2)),
        Err(MediaJobError::TooManyJobs { max: 1 })
    ));
    assert!(table.cancel(id));
    let snapshot = wait_until_finished(|| table.snapshot(id));
    assert_eq!(snapshot.state, JobState::Cancelled);
    assert!(!table.cancel(JobId(999)));
}

#[test]
fn frame_accurate_filtergraph_builds_expected_av_video_and_audio_graphs() {
    let spans = [
        TimeSpan {
            start_ms: 1_000,
            end_ms: 2_500,
        },
        TimeSpan {
            start_ms: 3_500,
            end_ms: 4_500,
        },
    ];
    let fades = AudioFadeSpec {
        fade_in_ms: 200,
        fade_out_ms: 300,
        splice_crossfade_ms: 20,
    };
    let graph = build_frame_accurate_filtergraph(
        &spans,
        true,
        true,
        false,
        Some((EncoderPreference::Software, "libopenh264")),
        fades,
        2_500,
    );
    assert!(graph.contains("[0:V:0]split=2[vs0][vs1]"));
    assert!(graph.contains("[v0][v1]concat=n=2:v=1:a=0,format=yuv420p[vout]"));
    assert!(graph.contains("[0:a:0]asplit=2[as0][as1]"));
    assert!(graph.contains("afade=t=out:st=1.490:d=0.010:curve=tri"));
    assert!(graph.contains("afade=t=in:st=0:d=0.010:curve=tri"));
    assert!(
        graph.contains(
            "concat=n=2:v=0:a=1,afade=t=in:st=0:d=0.200,afade=t=out:st=2.200:d=0.300[aout]"
        )
    );

    let audio_only = build_frame_accurate_filtergraph(
        &spans[..1],
        false,
        true,
        false,
        None,
        AudioFadeSpec {
            fade_in_ms: 100,
            fade_out_ms: 0,
            splice_crossfade_ms: 0,
        },
        1_500,
    );
    assert!(!audio_only.contains("[vout]"));
    assert_eq!(
        audio_only,
        "[0:a:0]atrim=start=1.000:end=2.500,asetpts=PTS-STARTPTS,afade=t=in:st=0:d=0.100[aout]"
    );
}

// ---------------------------------------------------------------------------
// Real FFmpeg end-to-end tests using LGPL synthetic fixtures
// ---------------------------------------------------------------------------

struct TrimFixtures {
    _dir: tempfile::TempDir,
    root: PathBuf,
    av: PathBuf,
    video_only: PathBuf,
    audio_only: PathBuf,
}

fn run_fixture_cmd(backend: &FfmpegCliBackend, args: &[&str], out: &Path, label: &str) {
    let mut cmd = backend.ffmpeg();
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error"])
        .args(args)
        .arg(out);
    assert!(
        crate::ffmpeg::capture(&mut cmd, Duration::from_secs(20), &AtomicBool::new(false))
            .is_some(),
        "failed to generate {label} fixture"
    );
}

#[test]
fn staging_rejects_replacement_directory_and_preserves_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.wav");
    fs::write(&source, b"source").unwrap();
    let source = fs::canonicalize(source).unwrap();
    let target =
        validate_destination(&source, &dir.path().join("out.wav"), Some(dir.path())).unwrap();
    let staging = ExportStaging::create(&target).unwrap();
    let stage_path = staging.dir().to_owned();
    let original = dir.path().join("original-stage");
    staging.verify_new_output(staging.path()).unwrap();
    fs::write(staging.path(), b"original output").unwrap();
    staging.reverify_dir().unwrap();

    fs::rename(&stage_path, &original).unwrap();
    fs::create_dir(&stage_path).unwrap();
    fs::set_permissions(&stage_path, fs::metadata(&original).unwrap().permissions()).unwrap();
    let unrelated = stage_path.join("keep.txt");
    fs::write(&unrelated, b"keep me").unwrap();
    let replacement_output = staging.path().to_owned();
    fs::write(&replacement_output, b"replacement output").unwrap();
    let sentinel_name = ".openmix-stage.lock";
    let replacement_sentinel = stage_path.join(sentinel_name);
    #[cfg(unix)]
    fs::copy(original.join(sentinel_name), &replacement_sentinel).unwrap();
    #[cfg(not(unix))]
    fs::write(&replacement_sentinel, [0_u8; 16]).unwrap();
    let sentinel_contents = fs::read(&replacement_sentinel).unwrap();

    assert!(matches!(
        staging.reverify_dir(),
        Err(MediaJobError::ForbiddenPath(_))
    ));
    drop(staging);

    assert!(stage_path.is_dir());
    assert_eq!(fs::read(&unrelated).unwrap(), b"keep me");
    assert_eq!(
        fs::read(&replacement_output).unwrap(),
        b"replacement output"
    );
    assert_eq!(fs::read(&replacement_sentinel).unwrap(), sentinel_contents);
}

#[test]
fn staging_cleanup_preserves_untracked_files() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.wav");
    fs::write(&source, b"source").unwrap();
    let source = fs::canonicalize(source).unwrap();
    let target =
        validate_destination(&source, &dir.path().join("out.wav"), Some(dir.path())).unwrap();
    let staging = ExportStaging::create(&target).unwrap();
    let stage_path = staging.dir().to_owned();
    let unrelated = stage_path.join("keep.txt");
    fs::write(&unrelated, b"keep me").unwrap();
    staging.verify_new_output(staging.path()).unwrap();
    fs::write(staging.path(), b"output").unwrap();
    staging
        .write_file(&stage_path.join("list.ffconcat"), "manifest")
        .unwrap();

    drop(staging);

    let remaining: Vec<_> = fs::read_dir(&stage_path)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(remaining, std::slice::from_ref(&unrelated));
    assert_eq!(fs::read(unrelated).unwrap(), b"keep me");
}

#[test]
fn stream_copy_refuses_substituted_staged_output_before_ffmpeg() {
    let Some(backend) = crate::tests::ffmpeg() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.wav");
    run_fixture_cmd(
        &backend,
        &["-f", "lavfi", "-i", "sine=duration=0.1"],
        &source,
        "short audio",
    );
    let source = fs::canonicalize(source).unwrap();
    let destination = dir.path().join("out.wav");
    let target = validate_destination(&source, &destination, Some(dir.path())).unwrap();
    let staging = ExportStaging::create(&target).unwrap();
    assert!(!staging.path().exists());
    let other_file = dir.path().join("keep.wav");
    fs::write(&other_file, b"keep me").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&other_file, staging.path()).unwrap();
    #[cfg(not(unix))]
    fs::hard_link(&other_file, staging.path()).unwrap();

    let signals = JobSignals::default();
    let meta = probe_local(&backend, &source, &signals).unwrap();
    let export = || {
        run_stream_copy(
            &backend,
            &source,
            &meta,
            &[TimeSpan {
                start_ms: 0,
                end_ms: meta.duration_ms,
            }],
            target.container,
            &staging,
            Instant::now() + Duration::from_secs(10),
            &signals,
        )
    };
    assert!(matches!(export(), Err(MediaJobError::ForbiddenPath(_))));
    assert_eq!(fs::read(&other_file).unwrap(), b"keep me");
    assert!(!destination.exists());

    fs::remove_file(staging.path()).unwrap();
    export().unwrap();
    staging.commit_no_overwrite().unwrap();
    drop(staging);
    assert!(destination.is_file());
    assert_no_temp_artifacts(dir.path());
}

/// Generates 5.5 s CFR 30 fps A/V, video-only and audio-only fixtures matching
/// `target/trim_fixture.py`:
/// - `0..1000 ms`: black + silence
/// - `1000..2500 ms`: red + 440 Hz tone
/// - `2500..3500 ms`: black + silence
/// - `3500..4500 ms`: blue + 880 Hz tone
/// - `4500..5500 ms`: black + silence
fn generate_trim_fixtures(backend: &FfmpegCliBackend) -> TrimFixtures {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let av = root.join("fixture_av.mp4");
    let video_only = root.join("fixture_video_only.mp4");
    let audio_only = root.join("fixture_audio_only.wav");

    let (v_graph, a_graph) = fixture_graphs();
    let combined_graph = format!("{v_graph};{a_graph}");

    run_fixture_cmd(
        backend,
        &[
            "-filter_complex",
            &combined_graph,
            "-map",
            "[vout]",
            "-map",
            "[aout]",
            "-r",
            "30",
            "-c:v",
            "mpeg4",
            "-q:v",
            "4",
            "-g",
            "15",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-b:a",
            "128k",
            "-movflags",
            "+faststart",
        ],
        &av,
        "A/V",
    );
    run_fixture_cmd(
        backend,
        &[
            "-filter_complex",
            v_graph,
            "-map",
            "[vout]",
            "-an",
            "-r",
            "30",
            "-c:v",
            "mpeg4",
            "-q:v",
            "4",
            "-g",
            "15",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
        ],
        &video_only,
        "video-only",
    );
    run_fixture_cmd(
        backend,
        &[
            "-filter_complex",
            a_graph,
            "-map",
            "[aout]",
            "-vn",
            "-c:a",
            "pcm_s16le",
            "-ar",
            "48000",
            "-ac",
            "2",
        ],
        &audio_only,
        "audio-only",
    );

    TrimFixtures {
        _dir: dir,
        root,
        av,
        video_only,
        audio_only,
    }
}

fn fixture_trim() -> TrimSpec {
    TrimSpec {
        mark_in_ms: Some(1_000),
        mark_out_ms: Some(4_500),
        skip_segments: vec![skip(2_500, 3_500)],
    }
}

fn export_request(
    source: &Path,
    destination: PathBuf,
    sandbox: &Path,
    mode: ExportMode,
    trim: TrimSpec,
    fades: AudioFadeSpec,
) -> MediaExportRequest {
    MediaExportRequest {
        source: source.to_path_buf(),
        destination,
        sandbox_dir: Some(sandbox.to_path_buf()),
        mode,
        trim,
        fades,
        encode: FrameAccurateOptions {
            encoder: EncoderPreference::AutoHw,
            video_codec: VideoCodec::H264,
            video_bitrate_kbps: 2_000,
            audio_bitrate_kbps: 128,
        },
        timeout: None,
    }
}

fn run_analysis_sync(analyzer: &MediaAnalyzer, path: &Path) -> MediaAnalysisResult {
    let id = analyzer
        .submit(MediaAnalysisRequest::new(path))
        .expect("analysis submit");
    let snap = wait_until_finished(|| analyzer.status(id));
    match snap.state {
        JobState::Succeeded { result } => result,
        other => panic!("expected analysis success, got {other:?}"),
    }
}

fn run_export_sync(exporter: &MediaExporter, request: MediaExportRequest) -> MediaExportResult {
    let id = exporter.submit(request).expect("export submit");
    let snap = wait_until_finished(|| exporter.status(id));
    match snap.state {
        JobState::Succeeded { result } => result,
        other => panic!("expected export success, got {other:?}"),
    }
}

fn decode_pcm_f32(backend: &FfmpegCliBackend, path: &Path) -> Vec<f32> {
    let mut cmd = backend.ffmpeg();
    cmd.args(["-hide_banner", "-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-vn", "-f", "f32le", "-ar", "48000", "-ac", "2", "pipe:1"]);
    let bytes = crate::ffmpeg::capture(&mut cmd, Duration::from_secs(15), &AtomicBool::new(false))
        .expect("pcm decode");
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(f32::from_le_bytes)
        .collect()
}

#[expect(
    clippy::cast_precision_loss,
    reason = "small PCM window length for RMS test check"
)]
fn window_rms(interleaved: &[f32], start_ms: usize, end_ms: usize) -> f64 {
    let start = start_ms * 48 * 2;
    let end = (end_ms * 48 * 2).min(interleaved.len());
    assert!(end > start, "empty PCM window {start_ms}..{end_ms}");
    let slice = &interleaved[start..end];
    let energy: f64 = slice.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (energy / slice.len() as f64).sqrt()
}

#[test]
fn e2e_analysis_detects_black_and_silence_across_av_video_and_audio_fixtures() {
    let Some(backend) = crate::tests::ffmpeg() else {
        return;
    };
    let fixtures = generate_trim_fixtures(&backend);
    let analyzer = MediaAnalyzer::new(backend);

    let av = run_analysis_sync(&analyzer, &fixtures.av);
    assert!(av.has_video && av.has_audio);
    assert!(av.duration_ms.abs_diff(5_500) <= 150, "{av:?}");
    assert_eq!(av.black_spans.len(), 3, "{av:?}");
    assert_eq!(av.silence_spans.len(), 3, "{av:?}");
    assert!(av.black_spans[0].end_ms.abs_diff(1_000) <= 100);
    assert!(av.black_spans[1].start_ms.abs_diff(2_500) <= 100);
    assert!(av.black_spans[1].end_ms.abs_diff(3_500) <= 100);
    assert!(av.black_spans[2].start_ms.abs_diff(4_500) <= 100);
    assert!(
        av.suggested_mark_in_ms
            .is_some_and(|v| v.abs_diff(1_000) <= 120),
        "{av:?}"
    );
    assert!(
        av.suggested_mark_out_ms
            .is_some_and(|v| v.abs_diff(4_500) <= 120),
        "{av:?}"
    );
    assert_eq!(av.suggested_skips.len(), 1, "{av:?}");
    assert!(av.suggested_skips[0].start_ms.abs_diff(2_500) <= 120);
    assert!(av.suggested_skips[0].end_ms.abs_diff(3_500) <= 120);
    assert!(
        av.proposals
            .iter()
            .all(|proposal| proposal.kind == DetectionKind::BlackAndSilence)
    );

    let vo = run_analysis_sync(&analyzer, &fixtures.video_only);
    assert!(vo.has_video && !vo.has_audio);
    assert_eq!(vo.black_spans.len(), 3, "{vo:?}");
    assert!(
        vo.silence_spans.is_empty(),
        "unexpected entries in {}",
        stringify!(vo.silence_spans)
    );
    assert_eq!(vo.proposals.len(), 3);
    assert!(vo.proposals.iter().all(|p| p.kind == DetectionKind::Black));

    let ao = run_analysis_sync(&analyzer, &fixtures.audio_only);
    assert!(!ao.has_video && ao.has_audio);
    assert!(
        ao.black_spans.is_empty(),
        "unexpected entries in {}",
        stringify!(ao.black_spans)
    );
    assert_eq!(ao.silence_spans.len(), 3, "{ao:?}");
    assert_eq!(ao.proposals.len(), 3);
    assert!(
        ao.proposals
            .iter()
            .all(|p| p.kind == DetectionKind::Silence)
    );
}

#[test]
fn e2e_stream_copy_av_single_and_multi_span_concat() {
    let Some(backend) = crate::tests::ffmpeg() else {
        return;
    };
    let fixtures = generate_trim_fixtures(&backend);
    let out_dir = tempfile::tempdir().unwrap();
    let exporter =
        MediaExporter::with_options(backend.clone(), FixedDisk::new(4 * 1024 * 1024 * 1024), 2);

    let single_path = out_dir.path().join("single_copy.mp4");
    let single = run_export_sync(
        &exporter,
        export_request(
            &fixtures.av,
            single_path.clone(),
            out_dir.path(),
            ExportMode::StreamCopy,
            TrimSpec {
                mark_in_ms: Some(1_000),
                mark_out_ms: Some(2_500),
                skip_segments: Vec::new(),
            },
            AudioFadeSpec::default(),
        ),
    );
    assert!(single.keyframe_aligned);
    assert_eq!(single.video_encoder.as_deref(), Some("copy"));
    assert_eq!(single.audio_encoder.as_deref(), Some("copy"));
    let probe = backend.probe_media(single_path.to_str().unwrap()).unwrap();
    assert_eq!(probe.codec_name.as_deref(), Some("mpeg4"));
    assert_eq!(probe.audio_codec_name.as_deref(), Some("aac"));
    assert!(probe.duration_ms.abs_diff(1_500) <= 350, "{probe:?}");

    let multi_path = out_dir.path().join("multi_copy.mp4");
    let multi = run_export_sync(
        &exporter,
        export_request(
            &fixtures.av,
            multi_path.clone(),
            out_dir.path(),
            ExportMode::StreamCopy,
            fixture_trim(),
            AudioFadeSpec::default(),
        ),
    );
    assert_eq!(multi.kept_spans.len(), 2);
    assert_eq!(multi.expected_duration_ms, 2_500);
    let probe = backend.probe_media(multi_path.to_str().unwrap()).unwrap();
    assert_eq!(probe.codec_name.as_deref(), Some("mpeg4"));
    assert_eq!(probe.audio_codec_name.as_deref(), Some("aac"));
    assert!(probe.duration_ms.abs_diff(2_500) <= 400, "{probe:?}");
    assert_no_temp_artifacts(out_dir.path());
}

#[test]
fn e2e_stream_copy_video_only_and_audio_only() {
    let Some(backend) = crate::tests::ffmpeg() else {
        return;
    };
    let fixtures = generate_trim_fixtures(&backend);
    let out_dir = tempfile::tempdir().unwrap();
    let exporter =
        MediaExporter::with_options(backend.clone(), FixedDisk::new(4 * 1024 * 1024 * 1024), 2);

    let vo_path = out_dir.path().join("video_only_copy.mp4");
    let vo = run_export_sync(
        &exporter,
        export_request(
            &fixtures.video_only,
            vo_path.clone(),
            out_dir.path(),
            ExportMode::StreamCopy,
            fixture_trim(),
            AudioFadeSpec::default(),
        ),
    );
    assert!(vo.has_video && !vo.has_audio);
    let probe = backend.probe_media(vo_path.to_str().unwrap()).unwrap();
    assert_eq!(probe.codec_name.as_deref(), Some("mpeg4"));
    assert_eq!(probe.audio_tracks, 0);
    assert!(probe.duration_ms.abs_diff(2_500) <= 400, "{probe:?}");

    let bad_ext_id = exporter
        .submit(export_request(
            &fixtures.video_only,
            out_dir.path().join("video_as_wav.wav"),
            out_dir.path(),
            ExportMode::StreamCopy,
            fixture_trim(),
            AudioFadeSpec::default(),
        ))
        .unwrap();
    let bad_ext = wait_until_finished(|| exporter.status(bad_ext_id));
    assert!(matches!(
        bad_ext.state,
        JobState::Failed {
            error: MediaJobError::InvalidParameter {
                field: "destination",
                ..
            }
        }
    ));
    assert!(!out_dir.path().join("video_as_wav.wav").exists());

    let ao_path = out_dir.path().join("audio_only_copy.wav");
    let ao = run_export_sync(
        &exporter,
        export_request(
            &fixtures.audio_only,
            ao_path.clone(),
            out_dir.path(),
            ExportMode::StreamCopy,
            fixture_trim(),
            AudioFadeSpec::default(),
        ),
    );
    assert!(!ao.has_video && ao.has_audio);
    let probe = backend.probe_media(ao_path.to_str().unwrap()).unwrap();
    assert_eq!(probe.width, 0);
    assert_eq!(probe.audio_tracks, 1);
    assert!(probe.duration_ms.abs_diff(2_500) <= 150, "{probe:?}");
    assert_no_temp_artifacts(out_dir.path());
}

#[test]
fn e2e_frame_accurate_av_and_video_only() {
    let Some(backend) = crate::tests::ffmpeg() else {
        return;
    };
    let fixtures = generate_trim_fixtures(&backend);
    let out_dir = tempfile::tempdir().unwrap();
    let warn_disk_bytes = 1_024 * 1024 * 1024;
    let exporter = MediaExporter::with_options(backend.clone(), FixedDisk::new(warn_disk_bytes), 2);
    let analyzer = MediaAnalyzer::new(backend.clone());
    let fades = AudioFadeSpec {
        fade_in_ms: 250,
        fade_out_ms: 250,
        splice_crossfade_ms: 20,
    };

    let av_out = out_dir.path().join("accurate_av.mp4");
    let av = run_export_sync(
        &exporter,
        export_request(
            &fixtures.av,
            av_out.clone(),
            out_dir.path(),
            ExportMode::FrameAccurate,
            fixture_trim(),
            fades,
        ),
    );
    assert!(!av.keyframe_aligned);
    assert_eq!(av.expected_duration_ms, 2_500);
    assert_eq!(av.low_disk_space_warning_bytes, Some(warn_disk_bytes));
    assert!(av.actual_duration_ms.abs_diff(2_500) <= 150, "{av:?}");
    let probe = backend.probe_media(av_out.to_str().unwrap()).unwrap();
    assert_eq!((probe.width, probe.height), (160, 120));
    assert_eq!(probe.codec_name.as_deref(), Some("h264"));
    assert_eq!(probe.audio_codec_name.as_deref(), Some("aac"));
    let recheck = run_analysis_sync(&analyzer, &av_out);
    assert!(
        recheck.black_spans.is_empty(),
        "frame-accurate export retained black frames: {recheck:?}"
    );

    let vo_out = out_dir.path().join("accurate_vo.mp4");
    let vo = run_export_sync(
        &exporter,
        export_request(
            &fixtures.video_only,
            vo_out.clone(),
            out_dir.path(),
            ExportMode::FrameAccurate,
            fixture_trim(),
            AudioFadeSpec::default(),
        ),
    );
    assert!(vo.has_video && !vo.has_audio);
    assert!(vo.actual_duration_ms.abs_diff(2_500) <= 150, "{vo:?}");
    assert!(
        run_analysis_sync(&analyzer, &vo_out).black_spans.is_empty(),
        "unexpected entries in {}",
        stringify!(run_analysis_sync(&analyzer, &vo_out).black_spans)
    );
    assert_no_temp_artifacts(out_dir.path());
}

#[test]
fn e2e_frame_accurate_audio_only_with_fades_and_splice_crossfade() {
    let Some(backend) = crate::tests::ffmpeg() else {
        return;
    };
    let fixtures = generate_trim_fixtures(&backend);
    let out_dir = tempfile::tempdir().unwrap();
    let exporter =
        MediaExporter::with_options(backend.clone(), FixedDisk::new(4 * 1024 * 1024 * 1024), 2);
    let fades = AudioFadeSpec {
        fade_in_ms: 250,
        fade_out_ms: 250,
        splice_crossfade_ms: 20,
    };

    let wav_out = out_dir.path().join("accurate_audio.wav");
    let wav = run_export_sync(
        &exporter,
        export_request(
            &fixtures.audio_only,
            wav_out.clone(),
            out_dir.path(),
            ExportMode::FrameAccurate,
            fixture_trim(),
            fades,
        ),
    );
    assert!(!wav.has_video && wav.has_audio);
    assert_eq!(wav.audio_encoder.as_deref(), Some("pcm_s16le"));
    assert!(wav.actual_duration_ms.abs_diff(2_500) <= 100, "{wav:?}");
    let pcm = decode_pcm_f32(&backend, &wav_out);
    assert!(window_rms(&pcm, 0, 20) < 0.02);
    assert!(window_rms(&pcm, 500, 1_000) > 0.10);
    assert!(window_rms(&pcm, 2_480, 2_500) < 0.02);

    let flac_out = out_dir.path().join("accurate_audio.flac");
    let flac = run_export_sync(
        &exporter,
        export_request(
            &fixtures.audio_only,
            flac_out,
            out_dir.path(),
            ExportMode::FrameAccurate,
            fixture_trim(),
            AudioFadeSpec {
                fade_in_ms: 200,
                fade_out_ms: 200,
                splice_crossfade_ms: 0,
            },
        ),
    );
    assert_eq!(flac.audio_encoder.as_deref(), Some("flac"));
    assert!(flac.actual_duration_ms.abs_diff(2_500) <= 100, "{flac:?}");

    let excess = exporter.submit(export_request(
        &fixtures.audio_only,
        out_dir.path().join("bad_fades.wav"),
        out_dir.path(),
        ExportMode::FrameAccurate,
        fixture_trim(),
        AudioFadeSpec {
            fade_in_ms: 1_500,
            fade_out_ms: 1_500,
            splice_crossfade_ms: 0,
        },
    ));
    assert!(matches!(
        excess,
        Err(MediaJobError::InvalidParameter { field: "fades", .. })
    ));
    assert!(!out_dir.path().join("bad_fades.wav").exists());
    assert_no_temp_artifacts(out_dir.path());
}

#[test]
fn e2e_timeout_cancellation_and_atomic_cleanup() {
    let Some(backend) = crate::tests::ffmpeg() else {
        return;
    };
    let fixtures = generate_trim_fixtures(&backend);
    let out_dir = tempfile::tempdir().unwrap();
    let service = MediaJobService::with_disk_space(backend, FixedDisk::new(4 * 1024 * 1024 * 1024));

    let mut short_analysis = MediaAnalysisRequest::new(&fixtures.av);
    short_analysis.timeout = Some(Duration::from_millis(1));
    let timeout_analysis_id = service.analysis.submit(short_analysis).unwrap();
    let timeout_analysis = wait_until_finished(|| service.analysis.status(timeout_analysis_id));
    assert_eq!(timeout_analysis.state, JobState::TimedOut);

    let timed_out_dest = out_dir.path().join("timed_out.mp4");
    let mut timeout_req = export_request(
        &fixtures.av,
        timed_out_dest.clone(),
        out_dir.path(),
        ExportMode::FrameAccurate,
        fixture_trim(),
        AudioFadeSpec::default(),
    );
    timeout_req.timeout = Some(Duration::from_millis(1));
    let timeout_export_id = service.export.submit(timeout_req).unwrap();
    let timeout_export = wait_until_finished(|| service.export.status(timeout_export_id));
    assert_eq!(timeout_export.state, JobState::TimedOut);
    assert!(!timed_out_dest.exists());
    assert_no_temp_artifacts(out_dir.path());

    let cancelled_dest = out_dir.path().join("cancelled.mp4");
    let cancel_req = export_request(
        &fixtures.av,
        cancelled_dest.clone(),
        out_dir.path(),
        ExportMode::FrameAccurate,
        fixture_trim(),
        AudioFadeSpec::default(),
    );
    let cancel_export_id = service.export.submit(cancel_req).unwrap();
    let _ = service.export.cancel(cancel_export_id);
    let cancel_export = wait_until_finished(|| service.export.status(cancel_export_id));
    assert_eq!(cancel_export.state, JobState::Cancelled);
    assert!(!cancelled_dest.exists());
    assert_no_temp_artifacts(out_dir.path());
    assert_no_temp_artifacts(&fixtures.root);
}

fn fixture_graphs() -> (&'static str, &'static str) {
    let v_graph = concat!(
        "color=c=black:s=160x120:r=30:d=1.000,setpts=PTS-STARTPTS[v0];",
        "color=c=red:s=160x120:r=30:d=1.500,setpts=PTS-STARTPTS[v1];",
        "color=c=black:s=160x120:r=30:d=1.000,setpts=PTS-STARTPTS[v2];",
        "color=c=blue:s=160x120:r=30:d=1.000,setpts=PTS-STARTPTS[v3];",
        "color=c=black:s=160x120:r=30:d=1.000,setpts=PTS-STARTPTS[v4];",
        "[v0][v1][v2][v3][v4]concat=n=5:v=1:a=0,format=yuv420p[vout]"
    );
    let a_graph = concat!(
        "anullsrc=r=48000:cl=stereo,atrim=duration=1.000,asetpts=PTS-STARTPTS[a0];",
        "sine=f=440:r=48000:d=1.500,aformat=channel_layouts=stereo,volume=2.5,asetpts=PTS-STARTPTS[a1];",
        "anullsrc=r=48000:cl=stereo,atrim=duration=1.000,asetpts=PTS-STARTPTS[a2];",
        "sine=f=880:r=48000:d=1.000,aformat=channel_layouts=stereo,volume=2.5,asetpts=PTS-STARTPTS[a3];",
        "anullsrc=r=48000:cl=stereo,atrim=duration=1.000,asetpts=PTS-STARTPTS[a4];",
        "[a0][a1][a2][a3][a4]concat=n=5:v=0:a=1[aout]"
    );
    (v_graph, a_graph)
}
