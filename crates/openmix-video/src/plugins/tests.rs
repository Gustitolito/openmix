use super::*;
use crate::{ClockMode, MasterClock, OutputSinkConfig, VideoCommand, VideoEngine};
use openmix_core::{
    CoreCommand, FrameRate, InputCategory, InputSourceConfig, MixId, ProductionSettings,
    StudioEngine,
};
use std::{
    mem::offset_of,
    path::Path,
    time::{Duration, Instant},
};

#[test]
fn v1_layout_and_mandatory_prefix() {
    use abi::{
        OpenMixAudioFrameC, OpenMixPluginInfo, OpenMixPluginVTable as Table, OpenMixVideoFrameC,
    };
    let word = size_of::<usize>();
    assert_eq!(offset_of!(Table, abi_version), 0);
    assert_eq!(offset_of!(Table, struct_size), 4);
    assert_eq!(offset_of!(Table, get_info), 8);
    assert_eq!(offset_of!(Table, close_sink), 8 + 12 * word);
    assert_eq!(size_of::<Table>(), 8 + 13 * word);
    assert_eq!(offset_of!(OpenMixPluginInfo, capabilities), 5 * word);
    assert_eq!(offset_of!(OpenMixVideoFrameC, width), 2 * word);
    assert_eq!(offset_of!(OpenMixAudioFrameC, sample_rate), 2 * word);
    let size = u32::try_from(size_of::<Table>()).unwrap();
    loader::validate_header(1, size).unwrap();
    loader::validate_header(1, size + 8).unwrap();
    assert!(
        loader::validate_header(2, size)
            .unwrap_err()
            .contains("version")
    );
    assert!(
        loader::validate_header(1, size - 1)
            .unwrap_err()
            .contains("truncated")
    );
}
#[test]
fn only_platform_plugin_names_are_candidates() {
    for name in [
        "plugin.dll",
        "openmix_plugin_.dll",
        "other.so",
        "libopenmix_plugin_.so",
        "libopenmix_plugin_.dylib",
        "openmix_plugin_x.dll.tmp",
        "libopenmix_plugin_a.so.1",
    ] {
        assert!(!loader::matches_name(Path::new(name)));
    }
    assert_eq!(
        loader::matches_name(Path::new("openmix_plugin_x.dll")),
        cfg!(windows)
    );
    assert_eq!(
        loader::matches_name(Path::new("libopenmix_plugin_x.so")),
        !cfg!(any(windows, target_os = "macos"))
    );
    assert_eq!(
        loader::matches_name(Path::new("libopenmix_plugin_x.dylib")),
        cfg!(target_os = "macos")
    );
}
#[cfg(unix)]
#[test]
fn escaped_symlink_is_rejected_before_loading() {
    let base =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("test-{}", uuid::Uuid::new_v4()));
    let root = base.join("plugins");
    std::fs::create_dir_all(&root).unwrap();
    let extension = if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    let target = base.join(format!("libopenmix_plugin_bad.{extension}"));
    std::fs::write(&target, b"").unwrap();
    let link = root.join(format!("libopenmix_plugin_link.{extension}"));
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(loader::checked_path(&root, &link).is_err());
    std::fs::remove_file(link).unwrap();
    std::fs::remove_file(target).unwrap();
    std::fs::remove_dir(root).unwrap();
    std::fs::remove_dir(base).unwrap();
}
#[derive(Debug)]
struct Ingest(InputId, Arc<Mutex<Vec<f32>>>);
impl AudioIngestStream for Ingest {
    fn input_id(&self) -> InputId {
        self.0
    }
    fn push_interleaved(&mut self, s: &[f32]) -> usize {
        self.1.lock().extend_from_slice(s);
        s.len() / 2
    }
    fn capacity_frames(&self) -> usize {
        100
    }
    fn available_frames(&self) -> usize {
        100
    }
    fn sample_rate(&self) -> u32 {
        48_000
    }
    fn channels(&self) -> u8 {
        2
    }
}
#[test]
fn registry_loopback_transfers_pixels_audio_and_tally() {
    let plugin = Arc::new(LoopbackMediaPlugin::default());
    let mut registry = PluginRegistry::new(vec![], vec![plugin.clone()]);
    assert_eq!(registry.status().loaded[0].id, "openmix.loopback");
    let id = InputId::new();
    let samples = Arc::new(Mutex::new(vec![]));
    let mut source = registry.plugins()[0]
        .open_source(
            id,
            &registry.status().sources[0].url,
            0,
            Arc::default(),
            Some(Box::new(Ingest(id, samples.clone()))),
        )
        .unwrap();
    let mut sink = plugin.open_sink(&ExternalOutputConfig::default()).unwrap();
    let pixels = vec![17; 16];
    sink.push_video_frame(CompositorOutputFrame::TightReadback {
        tick_id: 0,
        pts_ns: 0,
        frame_rate: FrameRate::default(),
        width: 2,
        height: 2,
        format: PixelFormat::Rgba8,
        colorimetry: Colorimetry::SRGB_FULL,
        data: pixels.clone().into(),
    })
    .unwrap();
    sink.push_audio_interleaved(&[0.5, -0.5], 48_000, 0)
        .unwrap();
    let mut clock = MasterClock::new(FrameRate::default(), ClockMode::ManualStep);
    let frame = source.poll_frame(clock.advance_tick()).unwrap();
    let mut bytes = vec![];
    frame.cpu_planes().unwrap().write_tight(&mut bytes).unwrap();
    assert_eq!(bytes, pixels);
    assert_eq!(samples.lock().as_slice(), &[0.5, -0.5]);
    assert!(source.poll_frame(clock.advance_tick()).is_none());
    source.set_tally(true, true);
    assert_eq!(plugin.tally(id), Some((true, true)));
    registry.rescan();
    assert_eq!(registry.status().sources.len(), 1);
    source.shutdown();
    assert_eq!(plugin.tally(id), Some((false, false)));
    sink.finalize_and_stop().unwrap();
}
fn wait_until(mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < end, "timed out waiting for video worker");
        std::thread::sleep(Duration::from_millis(10));
    }
}
#[test]
fn engine_forwards_both_tally_flags_and_rescans() {
    let plugin = Arc::new(LoopbackMediaPlugin::default());
    let mut core = StudioEngine::new(ProductionSettings::default());
    let id = InputId::new();
    for (input, source) in [
        (InputId::new(), InputSourceConfig::Blank),
        (
            id,
            InputSourceConfig::NetworkStream {
                protocol: plugin.protocol(),
                url: plugin.discover_sources()[0].url.clone(),
                latency_ms: 0,
            },
        ),
    ] {
        core.apply(CoreCommand::AddInput {
            id: Some(input),
            title: "source".into(),
            short_title: None,
            category: InputCategory::None,
            source,
            insert_at: None,
            auto_assign_bus: true,
        })
        .unwrap();
    }
    core.apply(CoreCommand::SetPreview {
        mix: MixId::Main,
        input: id,
    })
    .unwrap();
    let mut video = VideoEngine::builder()
        .with_plugin_dirs(vec![])
        .with_plugin(plugin.clone())
        .with_clock_mode(ClockMode::ManualStep)
        .build(Arc::new(core.snapshot()), OutputSinkConfig::default())
        .unwrap();
    wait_until(|| plugin.tally(id) == Some((false, true)));
    let before = video.plugin_status();
    assert_eq!(before.sources.len(), 1);
    video.dispatch(VideoCommand::RescanPlugins).unwrap();
    wait_until(|| !Arc::ptr_eq(&before, &video.plugin_status()));
    core.apply(CoreCommand::Cut { mix: MixId::Main }).unwrap();
    video.notify_snapshot(Arc::new(core.snapshot())).unwrap();
    wait_until(|| plugin.tally(id) == Some((true, false)));
    core.apply(CoreCommand::RemoveInput { id }).unwrap();
    video.notify_snapshot(Arc::new(core.snapshot())).unwrap();
    wait_until(|| plugin.tally(id) == Some((false, false)));
    video.shutdown();
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn native_sdk_example_and_incompatible_binary() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let example = manifest.join("../../docs/plugin-sdk/example.c");
    let dir = manifest.join(format!("test-plugins-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let target = format!(
        "{}-{}",
        std::env::consts::ARCH,
        if cfg!(target_env = "msvc") {
            "pc-windows-msvc"
        } else if cfg!(windows) {
            "pc-windows-gnu"
        } else {
            "unknown-linux-gnu"
        }
    );
    let compiler = cc::Build::new()
        .host(&target)
        .target(&target)
        .out_dir(&dir)
        .opt_level(0)
        .cargo_metadata(false)
        .get_compiler();
    for version in [1, 2] {
        let mut cmd = compiler.to_command();
        cmd.current_dir(&dir);
        if compiler.is_like_msvc() {
            cmd.args(["/LD", "/nologo"])
                .arg(format!("/DEXAMPLE_ABI={version}"))
                .arg(format!("/Fe:openmix_plugin_demo{version}.dll"));
        } else {
            cmd.args(["-std=c99", "-shared", "-fPIC"])
                .arg(format!("-DEXAMPLE_ABI={version}"))
                .arg("-o")
                .arg(if cfg!(windows) {
                    format!("openmix_plugin_demo{version}.dll")
                } else {
                    format!("libopenmix_plugin_demo{version}.so")
                });
        }
        let result = cmd.arg(&example).output().unwrap();
        assert!(
            result.status.success(),
            "{} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let registry = PluginRegistry::new(vec![dir.clone()], vec![]);
    assert_eq!(registry.status().loaded.len(), 1, "{:?}", registry.status());
    assert_eq!(registry.status().diagnostics.len(), 1);
    assert!(
        registry.status().diagnostics[0]
            .reason
            .contains("version 2")
    );
    let url = &registry.status().sources[0].url;
    let id = InputId::new();
    let samples = Arc::new(Mutex::new(vec![]));
    let mut source = registry.plugins()[0]
        .open_source(
            id,
            url,
            0,
            Arc::default(),
            Some(Box::new(Ingest(id, samples.clone()))),
        )
        .unwrap();
    drop(registry);
    source.set_tally(true, false);
    let frame = source
        .poll_frame(MasterClock::new(FrameRate::default(), ClockMode::ManualStep).advance_tick())
        .unwrap();
    let mut pixels = vec![];
    frame
        .cpu_planes()
        .unwrap()
        .write_tight(&mut pixels)
        .unwrap();
    assert_eq!(pixels, [255, 0, 0, 255].repeat(4));
    assert_eq!(samples.lock().len(), 2);
    source.shutdown();
    for file in dir.read_dir().unwrap() {
        std::fs::remove_file(file.unwrap().path()).unwrap();
    }
    std::fs::remove_dir(dir).unwrap();
}
