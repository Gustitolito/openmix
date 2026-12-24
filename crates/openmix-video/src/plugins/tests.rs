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
    let custom = |s: &PluginStatus| {
        s.sources
            .iter()
            .filter(|s| s.protocol == StreamProtocol::Custom)
            .count()
    };
    assert_eq!(custom(&before), 1);
    assert!(
        before
            .loaded
            .iter()
            .any(|p| p.id == crate::omt::PLUGIN_ID && p.builtin)
    );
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

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn host_triple() -> String {
    format!(
        "{}-{}",
        std::env::consts::ARCH,
        if cfg!(target_env = "msvc") {
            "pc-windows-msvc"
        } else if cfg!(windows) {
            "pc-windows-gnu"
        } else if cfg!(target_os = "macos") {
            "apple-darwin"
        } else {
            "unknown-linux-gnu"
        }
    )
}

/// File name a platform loader accepts for the plugin `name`.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn library_file(name: &str) -> String {
    if cfg!(windows) {
        format!("openmix_plugin_{name}.dll")
    } else if cfg!(target_os = "macos") {
        format!("libopenmix_plugin_{name}.dylib")
    } else {
        format!("libopenmix_plugin_{name}.so")
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn native_sdk_example_and_incompatible_binary() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let example = manifest.join("../../docs/plugin-sdk/example.c");
    let dir = manifest.join(format!("test-plugins-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let target = host_triple();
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
            cmd.args([
                "-std=c99",
                if cfg!(target_os = "macos") {
                    "-dynamiclib"
                } else {
                    "-shared"
                },
                "-fPIC",
            ])
            .arg(format!("-DEXAMPLE_ABI={version}"))
            .arg("-o")
            .arg(library_file(&format!("demo{version}")));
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

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn host_compiler(dir: &Path) -> cc::Tool {
    let target = host_triple();
    cc::Build::new()
        .host(&target)
        .target(&target)
        .out_dir(dir)
        .opt_level(0)
        .cargo_metadata(false)
        .get_compiler()
}

/// Compiles a reference plugin from `plugins/` with warnings as errors.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn build_reference(compiler: &cc::Tool, dir: &Path, source: &str, name: &str, defines: &[&str]) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let (sdk, common) = (root.join("docs/plugin-sdk"), root.join("plugins/common"));
    let source = root.join("plugins").join(source);
    let mut cmd = compiler.to_command();
    cmd.current_dir(dir);
    if compiler.is_like_msvc() {
        cmd.args(["/LD", "/nologo", "/W4", "/WX"])
            .arg(format!("/I{}", sdk.display()))
            .arg(format!("/I{}", common.display()));
        for define in defines {
            cmd.arg(format!("/D{define}"));
        }
        cmd.arg(format!("/Fe:openmix_plugin_{name}.dll"))
            .arg(&source);
    } else {
        // macOS: cc -std=c99 -Wall -Wextra -fPIC -dynamiclib.
        cmd.args([
            "-std=c99",
            if cfg!(target_os = "macos") {
                "-dynamiclib"
            } else {
                "-shared"
            },
            "-fPIC",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-pthread",
        ])
        .arg("-I")
        .arg(&sdk)
        .arg("-I")
        .arg(&common);
        for define in defines {
            cmd.arg(format!("-D{define}"));
        }
        cmd.arg("-o")
            .arg(library_file(name))
            .arg(&source)
            .arg("-ldl");
    }
    let result = cmd.output().unwrap();
    assert!(
        result.status.success(),
        "{}: {} {}",
        source.display(),
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn remove_dir(dir: &Path) {
    for file in dir.read_dir().unwrap() {
        let _ = std::fs::remove_file(file.unwrap().path());
    }
    let _ = std::fs::remove_dir(dir);
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn reference_plugins_conform_to_abi_v1_and_degrade_without_runtimes() {
    use crate::{
        ExternalOutputBackendKind,
        omt::{Discovery, OmtMediaPlugin, OmtSender, OmtSenderConfig, PLUGIN_ID},
    };
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = manifest.join(format!("test-reference-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let compiler = host_compiler(&dir);
    let missing = ["OPENMIX_FORCE_MISSING_RUNTIME"];
    for (source, name) in [
        ("omt-libomt/openmix_plugin_omt.c", "omt"),
        ("ndi-bridge/openmix_plugin_ndi.c", "ndi"),
        ("sdi-decklink/openmix_plugin_decklink.c", "decklink"),
    ] {
        build_reference(&compiler, &dir, source, name, &missing);
    }
    let builtin = OmtMediaPlugin::with_discovery(Discovery::with_multicast(false));
    let registry =
        PluginRegistry::with_defaults(vec![dir.clone()], vec![], vec![Arc::new(builtin)]);
    let status = registry.status();
    assert!(status.diagnostics.is_empty(), "{:?}", status.diagnostics);
    let network = abi::CAP_NETWORK_SOURCE | abi::CAP_NETWORK_SINK | abi::CAP_TALLY;
    let sdi = abi::CAP_HARDWARE_SDI_SOURCE | abi::CAP_HARDWARE_SDI_SINK | abi::CAP_TALLY;
    for (id, protocol, capabilities) in [
        ("openmix.omt.libomt", StreamProtocol::Omt, network),
        ("openmix.ndi.bridge", StreamProtocol::Ndi, network),
        ("openmix.sdi.decklink", StreamProtocol::Sdi, sdi),
    ] {
        let meta = status.loaded.iter().find(|m| m.id == id).unwrap();
        assert_eq!(meta.license, "Apache-2.0");
        assert_eq!(meta.protocol, protocol);
        assert_eq!(meta.capabilities, capabilities);
        assert!(!meta.builtin);
        assert!(meta.display_name.contains("not installed"), "{meta:?}");
    }
    // Native plugins precede the built-in OMT transport, which stays listed.
    let plugins = registry.plugins();
    assert_eq!(plugins.len(), 4);
    assert_eq!(plugins[3].metadata().unwrap().id, PLUGIN_ID);
    for plugin in &plugins[..3] {
        assert_eq!(plugin.discover_sources(), []);
        for url in [
            "libomt:Camera",
            "omt://127.0.0.1:6400/Cam",
            "ndi://Cam",
            "sdi://0",
        ] {
            assert!(
                plugin
                    .open_source(InputId::new(), url, 0, Arc::default(), None)
                    .is_err()
            );
        }
        let sink = ExternalOutputConfig {
            backend: if plugin.protocol() == StreamProtocol::Sdi {
                ExternalOutputBackendKind::HardwareSdiPlugin
            } else {
                ExternalOutputBackendKind::NetworkPlugin(plugin.protocol())
            },
            device_or_target_name: "OpenMix Program".into(),
            ..ExternalOutputConfig::default()
        };
        assert!(plugin.open_sink(&sink).is_err());
    }
    // Without libomt, OMT inputs fall through to the built-in transport.
    let sender = OmtSender::bind(
        &OmtSenderConfig {
            bind: std::net::Ipv4Addr::LOCALHOST.into(),
            port: Some(0),
            ..OmtSenderConfig::new("Fallback")
        },
        None,
    )
    .unwrap();
    let url = format!("omt://127.0.0.1:{}/Fallback", sender.local_addr().port());
    let opened = plugins
        .iter()
        .filter(|p| p.protocol() == StreamProtocol::Omt)
        .find_map(|p| {
            p.open_source(InputId::new(), &url, 0, Arc::default(), None)
                .ok()
        });
    opened.unwrap().shutdown();
    drop(registry);
    remove_dir(&dir);
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
#[allow(clippy::too_many_lines)]
fn reference_plugin_stubs_map_alpha_audio_tally_and_playout() {
    use crate::ExternalOutputBackendKind;
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = manifest.join(format!("test-reference-stub-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let compiler = host_compiler(&dir);
    build_reference(
        &compiler,
        &dir,
        "omt-libomt/openmix_plugin_omt.c",
        "omtstub",
        &["OPENMIX_OMT_TEST_STUB=1"],
    );
    build_reference(
        &compiler,
        &dir,
        "sdi-decklink/openmix_plugin_decklink.c",
        "decklinknull",
        &[
            "OPENMIX_DECKLINK_NULL_DEVICE=1",
            "OPENMIX_FORCE_MISSING_RUNTIME",
        ],
    );
    let registry = PluginRegistry::new(vec![dir.clone()], vec![]);
    assert_eq!(registry.status().loaded.len(), 2, "{:?}", registry.status());
    let find = |id: &str| {
        registry
            .plugins()
            .iter()
            .find(|p| p.metadata().is_some_and(|m| m.id == id))
            .unwrap()
            .clone()
    };
    let omt = find("openmix.omt.libomt");
    let sources = omt.discover_sources();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].name, "OPENMIX-STUB (Test Pattern)");
    assert_eq!(sources[0].url, "libomt:OPENMIX-STUB%20%28Test%20Pattern%29");
    let id = InputId::new();
    let samples = Arc::new(Mutex::new(vec![]));
    let mut source = omt
        .open_source(
            id,
            &sources[0].url,
            0,
            Arc::default(),
            Some(Box::new(Ingest(id, samples.clone()))),
        )
        .unwrap();
    source.set_tally(true, false);
    let mut clock = MasterClock::new(FrameRate::default(), ClockMode::ManualStep);
    let frame = source.poll_frame(clock.advance_tick()).unwrap();
    assert_eq!(frame.format, PixelFormat::Bgra8);
    assert_eq!(frame.alpha, AlphaMode::Straight);
    let mut pixels = vec![];
    frame
        .cpu_planes()
        .unwrap()
        .write_tight(&mut pixels)
        .unwrap();
    // Padded rows are repacked and straight alpha survives untouched.
    assert_eq!(
        pixels,
        [
            255, 0, 32, 0, 255, 0, 32, 128, 255, 0, 32, 255, 255, 0, 32, 64
        ]
    );
    source.poll_frame(clock.advance_tick());
    assert_eq!(
        samples.lock()[..8],
        [0.5, -0.5, 0.25, -0.25, 0.0, -0.0, -0.25, 0.25]
    );
    source.shutdown();
    let frame = |format, width, height, len| CompositorOutputFrame::TightReadback {
        tick_id: 0,
        pts_ns: 0,
        frame_rate: FrameRate::default(),
        width,
        height,
        format,
        colorimetry: Colorimetry::SRGB_FULL,
        data: vec![128; len].into(),
    };
    let mut sink = omt
        .open_sink(&ExternalOutputConfig {
            backend: ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Omt),
            device_or_target_name: "OpenMix Program".into(),
            pixel_format: PixelFormat::Bgra8,
            ..ExternalOutputConfig::default()
        })
        .unwrap();
    // libomt cannot bind an explicit address, so bind URLs are left to the built-in transport.
    for target in [
        "omt://127.0.0.1:0/Test",
        "  OMT://127.0.0.1:6400/Test",
        "\tomt://0.0.0.0:6400/Test",
    ] {
        assert!(
            omt.open_sink(&ExternalOutputConfig {
                backend: ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Omt),
                device_or_target_name: target.into(),
                pixel_format: PixelFormat::Bgra8,
                ..ExternalOutputConfig::default()
            })
            .is_err(),
            "{target:?}"
        );
    }
    sink.push_video_frame(frame(PixelFormat::Bgra8, 2, 2, 16))
        .unwrap();
    sink.push_video_frame(frame(PixelFormat::Rgba8, 2, 2, 16))
        .unwrap();
    assert!(
        sink.push_video_frame(frame(PixelFormat::Yuy2, 2, 2, 8))
            .is_err()
    );
    sink.push_audio_interleaved(&[0.1, -0.1, 0.2, -0.2], 48_000, 0)
        .unwrap();
    sink.finalize_and_stop().unwrap();
    let decklink = find("openmix.sdi.decklink");
    assert_eq!(decklink.discover_sources(), []);
    let mut playout = decklink
        .open_sink(&ExternalOutputConfig {
            backend: ExternalOutputBackendKind::HardwareSdiPlugin,
            device_or_target_name: "DeckLink 1".into(),
            pixel_format: PixelFormat::Uyvy,
            ..ExternalOutputConfig::default()
        })
        .unwrap();
    playout
        .push_video_frame(frame(PixelFormat::Uyvy, 6, 2, 24))
        .unwrap();
    playout
        .push_video_frame(frame(PixelFormat::P010Le, 4, 2, 24))
        .unwrap();
    assert!(
        playout
            .push_video_frame(frame(PixelFormat::Bgra8, 2, 2, 16))
            .is_err()
    );
    playout.finalize_and_stop().unwrap();
    drop(registry);
    remove_dir(&dir);
}

/// One stub runtime and the source names that replay its pattern with a hostile field.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
struct HostileCase<'a> {
    plugin: &'a dyn ExternalMediaPlugin,
    prefix: &'a str,
    control: &'a str,
    bad_video: &'a [&'a str],
    bad_audio: &'a [&'a str],
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
#[allow(clippy::too_many_lines)]
fn reference_plugins_reject_malformed_runtime_descriptors() {
    const TONE: [f32; 8] = [0.5, -0.5, 0.25, -0.25, 0.0, -0.0, -0.25, 0.25];
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = manifest.join(format!("test-reference-hostile-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let compiler = host_compiler(&dir);
    build_reference(
        &compiler,
        &dir,
        "omt-libomt/openmix_plugin_omt.c",
        "omtstub",
        &["OPENMIX_OMT_TEST_STUB=1"],
    );
    build_reference(
        &compiler,
        &dir,
        "ndi-bridge/openmix_plugin_ndi.c",
        "ndistub",
        &["OPENMIX_NDI_TEST_STUB=1"],
    );
    let registry = PluginRegistry::new(vec![dir.clone()], vec![]);
    assert_eq!(registry.status().loaded.len(), 2, "{:?}", registry.status());
    let find = |id: &str| {
        registry
            .plugins()
            .iter()
            .find(|p| p.metadata().is_some_and(|m| m.id == id))
            .unwrap()
            .clone()
    };
    // Returns the decoded frame count and the audio delivered over a few polls.
    let run = |plugin: &dyn ExternalMediaPlugin, url: &str| {
        let id = InputId::new();
        let samples = Arc::new(Mutex::new(vec![]));
        let mut source = plugin
            .open_source(
                id,
                url,
                0,
                Arc::default(),
                Some(Box::new(Ingest(id, samples.clone()))),
            )
            .unwrap();
        let mut clock = MasterClock::new(FrameRate::default(), ClockMode::ManualStep);
        let frames = (0..6)
            .filter(|_| source.poll_frame(clock.advance_tick()).is_some())
            .count();
        source.shutdown();
        let samples = samples.lock().clone();
        (frames, samples)
    };
    let omt = find("openmix.omt.libomt");
    let ndi = find("openmix.ndi.bridge");
    let cases = [
        HostileCase {
            plugin: omt.as_ref(),
            prefix: "libomt:OPENMIX-STUB",
            control: "libomt:OPENMIX-STUB%20%28Test%20Pattern%29",
            bad_video: &[
                "-NEG-STRIDE",
                "-NEG-LENGTH",
                "-HUGE-SIZE",
                "-SHORT-LENGTH",
                "-BIG-STRIDE",
            ],
            bad_audio: &["-NEG-AUDIO-STRIDE", "-HUGE-AUDIO", "-ODD-AUDIO-STRIDE"],
        },
        HostileCase {
            plugin: ndi.as_ref(),
            prefix: "ndi://OPENMIX-NDI-STUB",
            control: "ndi://OPENMIX-NDI-STUB",
            bad_video: &["-NEG-STRIDE", "-HUGE-SIZE", "-BIG-STRIDE"],
            bad_audio: &["-NEG-AUDIO-STRIDE", "-HUGE-AUDIO", "-ODD-AUDIO-STRIDE"],
        },
    ];
    for case in cases {
        let prefix = case.prefix;
        // Control: the well-formed pattern produces both video and audio.
        let (frames, samples) = run(case.plugin, case.control);
        assert!(
            frames > 0 && samples.len() >= 8,
            "{prefix}: {frames} {samples:?}"
        );
        assert_eq!(samples[..8], TONE, "{prefix}");
        // Hostile video descriptors yield no frame and no crash.
        for suffix in case.bad_video {
            let (frames, _) = run(case.plugin, &format!("{prefix}{suffix}"));
            assert_eq!(frames, 0, "{prefix}{suffix}");
        }
        // Hostile audio descriptors are dropped while the video keeps flowing.
        for suffix in case.bad_audio {
            let (frames, samples) = run(case.plugin, &format!("{prefix}{suffix}"));
            assert!(frames > 0, "{prefix}{suffix}");
            assert!(samples.is_empty(), "{prefix}{suffix}: {samples:?}");
        }
        // Unaligned sample buffers are read through memcpy, not a float pointer cast.
        let (_, samples) = run(case.plugin, &format!("{prefix}-UNALIGNED-AUDIO"));
        assert_eq!(samples[..8], TONE, "{prefix}-UNALIGNED-AUDIO");
    }
    drop((omt, ndi));
    drop(registry);
    remove_dir(&dir);
}
