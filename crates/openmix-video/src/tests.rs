use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use openmix_core::{
    CoreCommand, FrameRate, InputDynamicFields, InputId, InputSourceConfig, InputState,
    PlaylistEntry, ProductionSettings, SourceHealth, StreamStatus, TestPatternKind,
};
use parking_lot::Mutex;

use crate::{frame_rates::*, *};

fn production(rate: FrameRate) -> ProductionSettings {
    ProductionSettings {
        width: 256,
        height: 64,
        frame_rate: rate,
        ..ProductionSettings::default()
    }
}

fn tick(index: u64, rate: FrameRate) -> ClockTick {
    let us = |n| {
        u64::try_from(u128::from(n) * 1_000_000 * u128::from(rate.den) / u128::from(rate.num))
            .unwrap()
    };
    ClockTick {
        tick_index: index,
        pts: RationalTimestamp {
            ticks: i64::try_from(index).unwrap(),
            timebase: Rational::frame_period(rate),
        },
        dt_us: us(index + 1) - us(index),
        missed_ticks: 0,
    }
}

fn rgb(frame: &VideoFrame, x: usize, y: usize) -> [u8; 4] {
    let plane = frame.cpu_planes().unwrap();
    let stride = plane.plane_layout(0).unwrap().stride_bytes;
    plane.plane_bytes(0).unwrap()[y * stride + x * 4..][..4]
        .try_into()
        .unwrap()
}

#[test]
fn vid_01_zero_drift_broadcast_clock() {
    for rate in ALL_BROADCAST {
        let mut clock = MasterClock::new(rate, ClockMode::ManualStep);
        let sum: u64 = (0..100_000).map(|_| clock.wait_next_tick().dt_us).sum();
        assert_eq!(
            sum,
            100_000 * 1_000_000 * u64::from(rate.den) / u64::from(rate.num)
        );
        for index in [100_000, u64::from(u32::MAX)] {
            let exact = index * 1_000_000_000 / u64::from(rate.num) * u64::from(rate.den);
            let rational =
                u128::from(index) * 1_000_000_000 * u128::from(rate.den) / u128::from(rate.num);
            assert!(
                u128::from(clock.tick_offset_ns(index)).abs_diff(rational) <= 1,
                "rate {rate:?}, floor {exact}"
            );
        }
    }
    let half = Rational::new(1, 2).unwrap();
    for (input, output) in [(1, 0), (3, 2), (-1, 0), (-3, -2), (5, 2)] {
        let time = RationalTimestamp {
            ticks: input,
            timebase: half,
        };
        assert_eq!(time.rescale(Rational::new(1, 1).unwrap()).ticks, output);
    }
}

#[test]
fn vid_02_aligned_pool_reuses_slabs_and_frame_headers() {
    let pool = FrameBufferPool::default();
    for format in [
        PixelFormat::Rgba8,
        PixelFormat::Bgra8,
        PixelFormat::Nv12,
        PixelFormat::Yuv420p,
        PixelFormat::Uyvy,
        PixelFormat::Yuy2,
        PixelFormat::P010Le,
    ] {
        for (w, h) in [(1920, 1080), (1280, 720), (642, 362), (641, 361)] {
            let planes = pool.acquire(w, h, format).unwrap();
            for p in 0..planes.plane_count() {
                assert_eq!(planes.plane_layout(p).unwrap().stride_bytes % 256, 0);
                assert_eq!(planes.plane_bytes(p).unwrap().as_ptr().align_offset(256), 0);
            }
        }
    }
    let info = FrameInfo {
        source_id: None,
        sequence: 0,
        pts: tick(0, FPS_60).pts,
        duration: Rational::frame_period(FPS_60),
        width: 31,
        height: 11,
        format: PixelFormat::Rgba8,
        colorimetry: Colorimetry::SRGB_FULL,
        alpha: AlphaMode::Opaque,
    };
    let pointer = Arc::as_ptr(&pool.render_frame(info, |_| Ok(())).unwrap());
    let bytes = pool.allocated_bytes();
    for _ in 0..10_000 {
        let frame = pool.render_frame(info, |_| Ok(())).unwrap();
        assert_eq!(Arc::as_ptr(&frame.clone()), pointer);
    }
    assert_eq!(pool.allocated_bytes(), bytes);
    assert_eq!(pool.in_use_buffers(), 0);
    assert!(matches!(
        FrameBufferPool::new(100).acquire(4, 4, PixelFormat::Rgba8),
        Err(VideoError::PoolExhausted { .. })
    ));
}

fn synthetic(pattern: TestPatternKind, animated: bool, rate: FrameRate) -> SyntheticSource {
    SyntheticSource::pattern(
        InputId::new(),
        production(rate),
        Arc::new(FrameBufferPool::default()),
        pattern,
        animated,
    )
}

#[test]
fn vid_03_synthetic_pixels_stamp_and_clapper() {
    let mut bars = synthetic(TestPatternKind::SmpteBars, false, FPS_60);
    let first = bars.poll_frame(tick(0, FPS_60)).unwrap();
    assert_eq!(rgb(&first, 0, 0), [191, 191, 191, 255]);
    assert_eq!(rgb(&first, 40, 0), [191, 191, 0, 255]);
    for pattern in [
        TestPatternKind::Checkerboard,
        TestPatternKind::Grid,
        TestPatternKind::ColorBars75,
    ] {
        assert!(
            synthetic(pattern, false, FPS_60)
                .poll_frame(tick(0, FPS_60))
                .is_some()
        );
    }
    let yuv = bars
        .with_format(PixelFormat::Nv12)
        .poll_frame(tick(0, FPS_60))
        .unwrap();
    assert_eq!(yuv.cpu_planes().unwrap().plane_bytes(0).unwrap()[0], 180);
    let pool = Arc::new(FrameBufferPool::default());
    let mut color = SyntheticSource::color(
        InputId::new(),
        production(FPS_60),
        pool.clone(),
        [200, 0, 0, 128],
    );
    assert_eq!(
        rgb(&color.poll_frame(tick(0, FPS_60)).unwrap(), 0, 0),
        [100, 0, 0, 128]
    );
    let mut fields = InputDynamicFields::default();
    fields.color.insert("color".into(), [12, 56, 78, 255]);
    color
        .control(SourceControl::UpdateDynamicFields(fields))
        .unwrap();
    assert_eq!(
        rgb(&color.poll_frame(tick(0, FPS_60)).unwrap(), 0, 0),
        [12, 56, 78, 255]
    );
    let blank = SyntheticSource::blank(InputId::new(), production(FPS_60), pool)
        .poll_frame(tick(0, FPS_60))
        .unwrap();
    assert_eq!(rgb(&blank, 0, 0), [0; 4]);
    let mut sweep =
        synthetic(TestPatternKind::MovingSweep, true, FPS_60).with_format(PixelFormat::Nv12);
    let mut pcm = Vec::new();
    for index in 0..300 {
        assert_eq!(
            frame_stamp(&sweep.poll_frame(tick(index, FPS_60)).unwrap()),
            Some(u32::try_from(index).unwrap())
        );
        synthetic_audio(TestPatternKind::MovingSweep, index, FPS_60, &mut pcm);
        assert_eq!(pcm.len(), 1600);
        let audible = pcm.iter().any(|&sample| sample.abs() > 0.001);
        assert_eq!(audible, index % 60 <= 1);
    }
}

#[test]
fn vid_04_cadence_and_starvation() {
    for (source, master, expected) in [
        (FPS_24, FPS_60, vec![0, 0, 0, 1, 1, 2, 2, 2, 3, 3]),
        (FPS_30, FPS_60, vec![0, 0, 1, 1, 2, 2, 3, 3, 4, 4]),
        (FPS_29_97, FPS_60, vec![0, 0, 0, 1, 1, 2, 2, 3, 3, 4]),
        (FPS_60, FPS_30, vec![0, 2, 4, 6, 8, 10, 12, 14, 16, 18]),
    ] {
        let mut generator = synthetic(TestPatternKind::MovingSweep, true, source);
        let queue = FrameQueue::new(20, QueuePolicy::FileBackpressure);
        for i in 0..20 {
            queue
                .try_push(generator.poll_frame(tick(i, source)).unwrap())
                .unwrap();
        }
        let mut pacer = FramePacer::default();
        let actual: Vec<_> = (0..10)
            .map(|i| {
                pacer
                    .select_frame(&queue, tick(i, master).pts, master)
                    .unwrap()
                    .sequence
            })
            .collect();
        assert_eq!(actual, expected);
        queue.clear();
        let last = pacer
            .select_frame(&queue, tick(100, master).pts, master)
            .unwrap();
        for i in 101..105 {
            assert!(Arc::ptr_eq(
                &last,
                &pacer
                    .select_frame(&queue, tick(i, master).pts, master)
                    .unwrap()
            ));
        }
        assert_eq!(pacer.stats.frames_starved, 5);
    }
}

#[test]
fn vid_05_av_sync_zones() {
    let mut sync = AvSyncController::default();
    for delta in [-8_000, 8_000] {
        assert_eq!(
            sync.compare(1_000_000 + delta, 1_000_000, 16_667),
            SyncAction::Present
        );
    }
    assert_eq!(sync.compare(1_060_000, 1_000_000, 16_667), SyncAction::Hold);
    assert_eq!(
        sync.compare(1_074_000, 1_014_000, 16_667),
        SyncAction::Present
    );
    assert_eq!(sync.compare(1_000_000, 1_060_000, 16_667), SyncAction::Drop);
    assert_eq!(
        sync.compare(2_400_000, 2_000_000, 16_667),
        SyncAction::Resync
    );
    assert_eq!(
        sync.compare(2_420_000, 2_020_000, 16_667),
        SyncAction::Present
    );
    assert_eq!(sync.resync_events, 1);
}

#[test]
fn vid_06_bounded_queue_policies() {
    let live = MediaQueue::new(3, QueuePolicy::LiveDropOldest);
    for n in 0..50 {
        live.try_push(n).unwrap();
    }
    assert_eq!(live.dropped(), 47);
    assert_eq!(
        (0..3).map(|_| live.pop().unwrap()).collect::<Vec<_>>(),
        [47, 48, 49]
    );
    let file = MediaQueue::new(12, QueuePolicy::FileBackpressure);
    thread::scope(|scope| {
        scope.spawn(|| {
            for n in 0..50 {
                file.push_interruptible(n, || false).unwrap();
            }
        });
        wait_for(|| file.len() == 12);
        for n in 0..50 {
            let mut item = None;
            wait_for(|| {
                item = file.pop();
                item.is_some()
            });
            assert_eq!(item, Some(n));
        }
    });
    assert_eq!(file.dropped(), 0);
}

fn wait_for(mut predicate: impl FnMut() -> bool) {
    let start = Instant::now();
    while !predicate() {
        assert!(
            start.elapsed() < Duration::from_secs(7),
            "condition timed out"
        );
        thread::sleep(Duration::from_millis(4));
    }
}

pub(crate) struct Fixture(PathBuf);

impl Fixture {
    pub(crate) fn new() -> Self {
        let path = std::env::temp_dir().join(format!("openmix-video-test-{}", InputId::new()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn fixture_uses_temp_dir_and_cleans_nested_files() {
    let path = {
        let fixture = Fixture::new();
        let path = fixture.path().to_owned();
        assert_eq!(path.parent(), Some(std::env::temp_dir().as_path()));
        std::fs::create_dir(path.join("nested")).unwrap();
        std::fs::write(path.join("nested").join("asset"), b"test").unwrap();
        path
    };
    assert!(!path.exists());
}

fn png(value: u8) -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(64, 64, image::Rgba([value, 20, 30, 75]));
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

#[test]
fn vid_07_still_and_sequence() {
    let dir = Fixture::new();
    let id = InputId::new();
    let pool = Arc::new(FrameBufferPool::default());
    let mut still = StillImageSource::from_bytes(id, &png(50), &pool).unwrap();
    assert_eq!(
        rgb(&still.poll_frame(tick(0, FPS_30)).unwrap(), 0, 0),
        [50, 20, 30, 75]
    );
    let jpeg = image::RgbImage::from_pixel(64, 64, image::Rgb([43, 43, 43]));
    let mut data = Cursor::new(Vec::new());
    jpeg.write_to(&mut data, image::ImageFormat::Jpeg).unwrap();
    let mut still = StillImageSource::from_bytes(id, data.get_ref(), &pool).unwrap();
    assert_eq!(
        rgb(&still.poll_frame(tick(0, FPS_30)).unwrap(), 0, 0),
        [43, 43, 43, 255]
    );
    for i in 0..10 {
        std::fs::write(dir.path().join(format!("{i:02}.png")), png(i)).unwrap();
    }
    let mut seq = ImageSequenceSource::open(id, dir.path(), FPS_25, pool).unwrap();
    seq.control(SourceControl::SetMarkPoints {
        mark_in_ms: Some(40),
        mark_out_ms: Some(120),
    })
    .unwrap();
    seq.control(SourceControl::SetLoop(true)).unwrap();
    seq.control(SourceControl::Play).unwrap();
    for (index, color) in [1, 2, 1].into_iter().enumerate() {
        assert_eq!(
            rgb(&seq.poll_frame(tick(index as u64, FPS_25)).unwrap(), 0, 0)[0],
            color
        );
    }
    seq.control(SourceControl::SetLoop(false)).unwrap();
    seq.poll_frame(tick(4, FPS_25));
    assert_eq!(seq.telemetry().state, InputState::Completed);
}

#[test]
fn vid_08_title_dynamic_fields_invalidate_cache() {
    let mut title = TitleSource::open(
        InputId::new(),
        "builtin://lower-third-clean",
        production(FPS_30),
        Arc::new(FrameBufferPool::default()),
        InputDynamicFields::default(),
    )
    .unwrap();
    let first = title.poll_frame(tick(0, FPS_30)).unwrap();
    for index in 1..100 {
        assert!(Arc::ptr_eq(
            &first,
            &title.poll_frame(tick(index, FPS_30)).unwrap()
        ));
    }
    assert_eq!(first.alpha, AlphaMode::Premultiplied);
    let mut fields = InputDynamicFields::default();
    fields
        .text
        .insert("headline".into(), "BREAKING <LIVE>".into());
    fields.color.insert("accent".into(), [255, 0, 0, 255]);
    title
        .control(SourceControl::UpdateDynamicFields(fields.clone()))
        .unwrap();
    let second = title.poll_frame(tick(100, FPS_30)).unwrap();
    title
        .control(SourceControl::UpdateDynamicFields(fields))
        .unwrap();
    assert_eq!(title.rasterizations(), 2);
    assert_ne!(rgb(&first, 10, 50), rgb(&second, 10, 50));
}

#[derive(Debug, Default)]
struct Feedback(Mutex<Vec<CoreCommand>>);

impl CoreCommandSender for Feedback {
    fn try_send_core(&self, cmd: CoreCommand) -> Result<(), VideoError> {
        self.0.lock().push(cmd);
        Ok(())
    }
}

fn add_source(engine: &mut openmix_core::StudioEngine, id: InputId, source: InputSourceConfig) {
    engine
        .apply(CoreCommand::AddInput {
            id: Some(id),
            title: "Source".into(),
            short_title: None,
            category: openmix_core::InputCategory::default(),
            source,
            insert_at: None,
            auto_assign_bus: true,
        })
        .unwrap();
}

#[derive(Debug)]
struct MockCapture {
    connected: Arc<AtomicBool>,
}

impl CaptureDeviceBackend for MockCapture {
    fn enumerate_devices(&self) -> Result<Vec<CaptureDeviceDescriptor>, VideoError> {
        Ok(vec![CaptureDeviceDescriptor {
            device_id: "mock://cam0".into(),
            display_name: "Test Camera".into(),
            backend: "mock",
            formats: Vec::new(),
        }])
    }

    fn open_device(
        &self,
        id: InputId,
        _: &InputSourceConfig,
        pool: Arc<FrameBufferPool>,
        _: Option<Box<dyn AudioIngestStream>>,
    ) -> Result<Box<dyn VideoSource>, VideoError> {
        if !self.connected.load(Ordering::Relaxed) {
            return Err(VideoError::DeviceOpenFailed {
                device_id: "mock://cam0".into(),
                detail: "unplugged".into(),
            });
        }
        Ok(Box::new(MockCamera {
            connected: self.connected.clone(),
            source: SyntheticSource::pattern(
                id,
                production(FPS_30),
                pool,
                TestPatternKind::MovingSweep,
                true,
            ),
        }))
    }
}

#[derive(Debug)]
struct MockCamera {
    connected: Arc<AtomicBool>,
    source: SyntheticSource,
}

impl VideoSource for MockCamera {
    fn id(&self) -> InputId {
        self.source.id()
    }
    fn capabilities(&self) -> SourceCapabilities {
        self.source.capabilities()
    }
    fn control(&mut self, control: SourceControl) -> Result<(), VideoError> {
        self.source.control(control)
    }
    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
        self.connected
            .load(Ordering::Relaxed)
            .then(|| self.source.poll_frame(tick))
            .flatten()
    }
    fn telemetry(&self) -> SourceTelemetry {
        SourceTelemetry {
            health: if self.connected.load(Ordering::Relaxed) {
                SourceHealth::Ready
            } else {
                SourceHealth::Disconnected
            },
            ..self.source.telemetry()
        }
    }
    fn shutdown(&mut self) {
        self.source.shutdown();
    }
}

#[derive(Debug, Default)]
struct LastFrame(ArcSwapTest);

type ArcSwapTest = Mutex<Option<Arc<VideoFrame>>>;

impl CompositorFrameSink for LastFrame {
    fn submit_input_frame(&self, _: InputId, frame: Arc<VideoFrame>) {
        *self.0.lock() = Some(frame);
    }
    fn clear_input(&self, _: InputId) {
        *self.0.lock() = None;
    }
}

#[test]
fn vid_09_capture_unplug_holds_and_reconnects() {
    let connected = Arc::new(AtomicBool::new(true));
    let backend = Arc::new(MockCapture {
        connected: connected.clone(),
    });
    let feedback = Arc::new(Feedback::default());
    let compositor = Arc::new(LastFrame::default());
    let id = InputId::new();
    let mut core = openmix_core::StudioEngine::new(production(FPS_30));
    add_source(
        &mut core,
        id,
        InputSourceConfig::CaptureDevice {
            device_id: "mock://cam0".into(),
            width: None,
            height: None,
            fps: None,
            pixel_format: None,
        },
    );
    let mut engine = VideoEngine::builder()
        .with_capture_backend(backend)
        .with_core_sender(feedback.clone())
        .with_compositor_sink(compositor.clone())
        .with_clock_mode(ClockMode::ManualStep)
        .build(Arc::new(core.snapshot()), OutputSinkConfig::default())
        .unwrap();
    engine.dispatch(VideoCommand::RefreshDevices).unwrap();
    wait_for(|| {
        engine.poll_events().into_iter().any(|event| matches!(event,
        VideoEvent::DevicesEnumerated { capture_devices, .. } if capture_devices[0].device_id == "mock://cam0"))
    });
    wait_for(|| {
        engine.step().unwrap();
        engine
            .telemetry()
            .sources
            .get(&id)
            .is_some_and(|source| source.frames_decoded >= 30)
    });
    connected.store(false, Ordering::Relaxed);
    let health = |expected| {
        feedback.0.lock().iter().any(|cmd| matches!(cmd,
        CoreCommand::ReportSourceHealth { id: observed, health } if *observed == id && *health == expected))
    };
    wait_for(|| {
        engine.step().unwrap();
        health(SourceHealth::Disconnected)
    });
    let held = compositor.0.lock().clone().unwrap();
    for _ in 0..5 {
        engine.step().unwrap();
        assert!(Arc::ptr_eq(&held, compositor.0.lock().as_ref().unwrap()));
    }
    connected.store(true, Ordering::Relaxed);
    wait_for(|| {
        engine.step().unwrap();
        compositor
            .0
            .lock()
            .as_ref()
            .is_some_and(|frame| !Arc::ptr_eq(&held, frame))
    });
    assert!(health(SourceHealth::Ready));
    engine.shutdown();
}

#[test]
fn vid_10_hardware_fallback_cascade() {
    let mut events = Vec::new();
    let failed = || {
        Err(VideoError::EncoderInitFailed {
            reason: "no hardware".into(),
        })
    };
    let (encoder, ()) = HwAccelProbe::open_encoder(
        EncoderPreference::Nvenc,
        VideoCodec::H264,
        "test",
        |choice| {
            if choice == EncoderPreference::Software {
                Ok(())
            } else {
                failed()
            }
        },
        |event| events.push(event),
    )
    .unwrap();
    let (decoder, ()) = HwAccelProbe::open_decoder(
        HwDecoderKind::D3d11va,
        "test",
        |choice| {
            if choice == HwDecoderKind::Software {
                Ok(())
            } else {
                failed()
            }
        },
        |event| events.push(event),
    )
    .unwrap();
    assert_eq!(encoder, EncoderPreference::Software);
    assert_eq!(decoder, HwDecoderKind::Software);
    assert!(events.iter().any(|event| matches!(event, VideoEvent::HwAccelFallback { selected, .. } if selected == "Software")));
}

#[test]
fn vid_11_shared_encoder_and_isolated_sinks() {
    let stream = EncoderGroupKey::from(&StreamOutputProfile::default());
    let mut record = stream.clone();
    record.video.bitrate_kbps = 25_000;
    let stalled = Arc::new(PacketQueue::new(5, true));
    let live = Arc::new(PacketQueue::new(5, true));
    let local = Arc::new(PacketQueue::new(300, false));
    let mut router = OutputRouter::default();
    router.attach(stream.clone(), 1, stalled.clone());
    router.attach(stream.clone(), 2, live.clone());
    router.attach(record.clone(), 3, local.clone());
    assert_eq!(router.group_count(), 2);
    let mut source = synthetic(TestPatternKind::SmpteBars, false, FPS_60);
    let image = CompositorOutputFrame::Pooled(source.poll_frame(tick(0, FPS_60)).unwrap());
    let mut encoded = 0;
    for index in 0..50 {
        let pts = tick(index, FPS_60).pts;
        let packet = Arc::new(EncodedPacket {
            is_video: true,
            is_keyframe: index % 4 == 0,
            pts,
            dts: pts,
            data: Arc::from([1, 2, 3]),
        });
        router
            .encode_and_route(&stream, image.clone(), |_| {
                encoded += 1;
                Ok(vec![packet.clone()])
            })
            .unwrap();
        router.fan_out(&record, &packet);
        assert!(Arc::ptr_eq(&live.pop().unwrap(), &packet));
        assert!(Arc::ptr_eq(&local.pop().unwrap(), &packet));
    }
    assert_eq!(encoded, 50);
    assert!(stalled.dropped_video() > 0);
    assert_eq!(live.dropped_video() + local.dropped_video(), 0);
}

#[test]
fn vid_12_reconnect_backoff_and_secret_redaction() {
    let profile = StreamOutputProfile {
        channel: 2,
        protocol: StreamEgressProtocol::SrtCaller,
        url: "srt://127.0.0.1:9999?PassPhrase=TopSecretKey123&token=SecretToken".into(),
        stream_key: "live_secret_xyz".into(),
        srt_passphrase: Some("TopSecretKey123".into()),
        ..StreamOutputProfile::default()
    };
    let debug = format!("{profile:?}");
    let url =
        redact_media_url("rtmps://user:badpassword@host/live/live_secret_xyz?%74oken=SecretToken");
    for output in [&debug, &url] {
        for secret in [
            "TopSecretKey123",
            "live_secret_xyz",
            "SecretToken",
            "badpassword",
        ] {
            assert!(!output.contains(secret));
        }
        assert!(output.contains("<REDACTED>"));
    }
    for (attempt, base) in [
        (1, 1_000),
        (2, 2_000),
        (3, 4_000),
        (6, 30_000),
        (100, 30_000),
    ] {
        let delay = reconnect_delay(attempt, 42).as_millis();
        assert!((base..=base + 250).contains(&delay));
    }
    let feedback = Arc::new(Feedback::default());
    crate::streaming::simulate_reconnect(profile, feedback.clone());
    let feedback = feedback.0.lock();
    let statuses: Vec<_> = feedback
        .iter()
        .filter_map(|cmd| match cmd {
            CoreCommand::ReportStreamStatus { channel: 2, status } => Some(status.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        statuses,
        [
            StreamStatus::Connecting,
            StreamStatus::Live,
            StreamStatus::Reconnecting { attempt: 1 },
            StreamStatus::Connecting,
            StreamStatus::Live,
            StreamStatus::Stopped
        ]
    );
}

#[derive(Debug)]
struct MockDisk(AtomicU64);

impl DiskSpace for MockDisk {
    fn available_bytes(&self, _: &Path) -> std::io::Result<u64> {
        Ok(self.0.load(Ordering::Relaxed))
    }
}

fn reserve_recording_pair(template: String) -> (String, String) {
    let dir = Fixture::new();
    let config = RecordingConfig {
        directory: dir.path().into(),
        filename_template: template,
        container: RecordingContainer::Mkv,
        ..RecordingConfig::default()
    };
    let open = || {
        RecordingSink::open(
            config.clone(),
            &production(FPS_30),
            FfmpegCliBackend::new(FfmpegPaths::default()),
            Arc::new(MockDisk(AtomicU64::new(3 * 1024 * 1024 * 1024))),
        )
        .unwrap()
    };
    let first = open();
    std::fs::write(first.path(), b"original recording").unwrap();
    let second = open();
    assert_eq!(std::fs::read(first.path()).unwrap(), b"original recording");

    let stem = |sink: &RecordingSink| {
        sink.path()
            .file_stem()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()
    };
    (stem(&first), stem(&second))
}

#[test]
fn long_recording_template_keeps_explicit_sequence() {
    let (first, second) = reserve_recording_pair(format!("{}{{seq}}", "a".repeat(118)));
    assert_eq!(first, format!("{}0001", "a".repeat(116)));
    assert_eq!(second, format!("{}0002", "a".repeat(116)));
}

#[test]
fn long_recording_template_keeps_automatic_collision_suffix() {
    let (first, second) = reserve_recording_pair("a".repeat(120));
    assert_eq!(first, "a".repeat(120));
    assert_eq!(second, format!("{}_2", "a".repeat(118)));
}

#[test]
fn vid_13_disk_preflight_and_finalize() {
    let dir = Fixture::new();
    let disk = Arc::new(MockDisk(AtomicU64::new(200 * 1024 * 1024)));
    let config = RecordingConfig {
        directory: dir.path().into(),
        ..RecordingConfig::default()
    };
    let backend = FfmpegCliBackend::new(FfmpegPaths::default());
    assert!(matches!(
        RecordingSink::open(
            config.clone(),
            &production(FPS_30),
            backend.clone(),
            disk.clone()
        ),
        Err(VideoError::InsufficientDiskSpace { .. })
    ));
    disk.0.store(3 * 1024 * 1024 * 1024, Ordering::Relaxed);
    let (events, received) = crossbeam_channel::bounded(8);
    let mut sink = RecordingSink::open_with(
        config,
        &production(FPS_30),
        backend,
        disk.clone(),
        Some(events),
        false,
        Some(Vec::new()),
    )
    .unwrap();
    assert_eq!(sink.check_disk().unwrap(), DiskAction::Continue);
    disk.0.store(1_500 * 1024 * 1024, Ordering::Relaxed);
    assert!(matches!(sink.check_disk().unwrap(), DiskAction::Warn(_)));
    disk.0.store(200 * 1024 * 1024, Ordering::Relaxed);
    assert!(matches!(sink.check_disk().unwrap(), DiskAction::Stop(_)));
    let received = received.try_iter().collect::<Vec<_>>();
    assert!(
        received
            .iter()
            .any(|event| matches!(event, VideoEvent::LowDiskSpaceWarning { .. }))
    );
    assert!(
        received
            .iter()
            .any(|event| matches!(event, VideoEvent::RecordingStoppedDiskFull { .. }))
    );
}

pub(crate) fn ffmpeg() -> Option<FfmpegCliBackend> {
    match FfmpegCliBackend::probe() {
        Ok(backend) => Some(backend),
        Err(VideoError::BackendUnavailable {
            backend: "ffmpeg-cli",
            ..
        }) => {
            let (mut parser, packets) = mock_transport();
            let packet = parser.push(&packets[0]);
            assert!(packet.is_none());
            let packet = parser.push(&packets[1]).unwrap();
            assert_eq!(packet.data.len(), 188);
            assert!(packet.is_keyframe);
            None
        }
        Err(error) => panic!("unexpected FFmpeg probe error {error:?}"),
    }
}

fn mock_transport() -> (crate::streaming::TsFramer, [[u8; 188]; 2]) {
    let mut packet = [0u8; 188];
    packet[..12].copy_from_slice(&[0x47, 0x41, 0, 0x30, 1, 0x40, 0, 0, 1, 0xe0, 0, 0]);
    (crate::streaming::TsFramer::default(), [packet; 2])
}

fn software_video() -> VideoEncodeSettings {
    VideoEncodeSettings {
        encoder: EncoderPreference::Software,
        keyframe_interval_secs: 1,
        bitrate_kbps: 2_000,
        rate_control: RateControlMode::Crf { crf: 16 },
        ..VideoEncodeSettings::default()
    }
}

pub(crate) fn record_config(dir: &Fixture, container: RecordingContainer) -> RecordingConfig {
    RecordingConfig {
        directory: dir.path().into(),
        container,
        video: software_video(),
        ..RecordingConfig::default()
    }
}

pub(crate) fn mock_disk() -> Arc<dyn DiskSpace> {
    Arc::new(MockDisk(AtomicU64::new(3 * 1024 * 1024 * 1024)))
}

fn stamps(backend: &FfmpegCliBackend, path: &Path) -> Vec<u32> {
    let mut cmd = backend.ffmpeg();
    let raw = crate::ffmpeg::capture(
        cmd.args(["-v", "error", "-i"]).arg(path).args([
            "-map",
            "0:v:0",
            "-an",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "rgba",
            "-threads",
            "1",
            "-f",
            "rawvideo",
            "pipe:1",
        ]),
        Duration::from_secs(5),
        &AtomicBool::new(false),
    )
    .unwrap();
    raw.as_chunks::<{ 256 * 64 * 4 }>()
        .0
        .iter()
        .map(|frame| {
            (0..32).fold(0, |value, bit| {
                (value << 1) | u32::from(frame[(4 * 256 + bit * 8 + 4) * 4] > 128)
            })
        })
        .collect()
}

fn fixture_clip(backend: &FfmpegCliBackend, dir: &Fixture, name: &str) -> PathBuf {
    let out = dir.path().join(name);
    let mut cmd = backend.ffmpeg();
    let result = crate::ffmpeg::capture(
        cmd.args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=256x64:r=30",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "1",
            "-c:v",
            "mpeg4",
            "-threads:v",
            "1",
            "-c:a",
            "aac",
        ])
        .arg(&out),
        Duration::from_secs(4),
        &AtomicBool::new(false),
    );
    assert!(result.is_some(), "fixture encode failed");
    out
}

#[test]
fn vid_14_mkv_and_fragmented_mp4_roundtrip() {
    let Some(backend) = ffmpeg() else {
        return;
    };
    let dir = Fixture::new();
    for container in [RecordingContainer::Mkv, RecordingContainer::FragmentedMp4] {
        let mut config = record_config(&dir, container);
        config.additional_audio_buses = vec![openmix_core::AudioBusId::BusA];
        let mut recorder =
            RecordingSink::open(config, &production(FPS_60), backend.clone(), mock_disk()).unwrap();
        let path = recorder.path().to_owned();
        let mut source = synthetic(TestPatternKind::MovingSweep, true, FPS_60);
        let mut master = Vec::new();
        let aux: Vec<_> = (0..800u16)
            .flat_map(|index| {
                let sample =
                    (f32::from(index) * std::f32::consts::TAU * 440.0 / 48_000.0).sin() / 10.0;
                [sample, sample]
            })
            .collect();
        for index in 0..60 {
            synthetic_audio(TestPatternKind::SmpteBars, index, FPS_60, &mut master);
            recorder
                .push_track(0, &master, 48_000, index * 800)
                .unwrap();
            recorder.push_track(1, &aux, 48_000, index * 800).unwrap();
            recorder
                .push_video_frame(CompositorOutputFrame::Pooled(
                    source.poll_frame(tick(index, FPS_60)).unwrap(),
                ))
                .unwrap();
        }
        recorder.finalize_and_stop().unwrap();
        let meta = backend.probe_media(path.to_str().unwrap()).unwrap();
        assert_eq!((meta.width, meta.height, meta.audio_tracks), (256, 64, 2));
        if container == RecordingContainer::Mkv {
            assert!(meta.duration_ms.abs_diff(1_000) <= 30);
        }
        assert!(!meta.deinterlace);
        assert_eq!(stamps(&backend, &path), (0..60).collect::<Vec<_>>());
        let mut source = MediaFileSource::open(
            InputId::new(),
            path.to_str().unwrap(),
            backend.clone(),
            Arc::new(FrameBufferPool::default()),
        )
        .unwrap();
        wait_for(|| source.poll_frame(tick(0, FPS_60)).is_some());
        assert_eq!(source.telemetry().state, InputState::Paused);
        assert!(source.capabilities().has_audio);
        assert_eq!(
            frame_stamp(&source.poll_frame(tick(0, FPS_60)).unwrap()),
            Some(0)
        );
    }
}

#[test]
fn vid_15_mkv_and_fragmented_mp4_survive_ungraceful_exit() {
    let Some(backend) = ffmpeg() else {
        return;
    };
    let dir = Fixture::new();
    for container in [RecordingContainer::Mkv, RecordingContainer::FragmentedMp4] {
        let mut recorder = RecordingSink::open_with(
            record_config(&dir, container),
            &production(FPS_30),
            backend.clone(),
            mock_disk(),
            None,
            false,
            Some(Vec::new()),
        )
        .unwrap();
        let path = recorder.path().to_owned();
        let mut source = synthetic(TestPatternKind::MovingSweep, true, FPS_30);
        for index in 0..90 {
            recorder
                .push_video_frame(CompositorOutputFrame::Pooled(
                    source.poll_frame(tick(index, FPS_30)).unwrap(),
                ))
                .unwrap();
        }
        wait_for(|| {
            recorder.bytes_written() > 8_000 && {
                let count = crate::ffmpeg::capture(
                    backend
                        .ffmpeg()
                        .args(["-v", "error", "-i"])
                        .arg(&path)
                        .args(["-map", "0:v:0", "-c", "copy", "-f", "framecrc", "pipe:1"]),
                    Duration::from_secs(1),
                    &AtomicBool::new(false),
                );
                count.is_some_and(|bytes| {
                    String::from_utf8_lossy(&bytes)
                        .lines()
                        .filter(|line| !line.starts_with('#'))
                        .count()
                        >= 60
                })
            }
        });
        recorder.abort();
        let decoded = stamps(&backend, &path);
        assert!(decoded.len() >= 60);
        assert_eq!(decoded[..60], (0..60).collect::<Vec<_>>());
    }
}

#[test]
fn vid_16_iso_records_three_independent_inputs() {
    let Some(backend) = ffmpeg() else {
        return;
    };
    let dir = Fixture::new();
    let config = IsoRecorderConfig {
        directory: dir.path().into(),
        video: software_video(),
        ..IsoRecorderConfig::default()
    };
    let prod = production(FPS_30);
    let mut manager = IsoRecorderManager::default();
    let mut sources = [
        synthetic(TestPatternKind::SmpteBars, false, FPS_30),
        synthetic(TestPatternKind::MovingSweep, true, FPS_30),
        SyntheticSource::color(
            InputId::new(),
            prod.clone(),
            Arc::new(FrameBufferPool::default()),
            [35, 98, 160, 255],
        ),
    ];
    let mut paths = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        manager
            .add_with(
                source.id(),
                u32::try_from(index + 1).unwrap(),
                "ISO",
                &config,
                &prod,
                backend.clone(),
                mock_disk(),
                None,
            )
            .unwrap();
        paths.push(manager.path(source.id()).unwrap().to_owned());
    }
    for index in 0..45 {
        for source in &mut sources {
            let frame = source.poll_frame(tick(index, FPS_30)).unwrap();
            manager.push_frame(source.id(), frame).unwrap();
        }
    }
    assert_eq!(manager.stop(), 3);
    let feeds = paths
        .iter()
        .map(|p| stamps(&backend, p))
        .collect::<Vec<_>>();
    for feed in &feeds {
        assert_eq!(feed.len(), 45);
    }
    assert_eq!(feeds[1], (0..45).collect::<Vec<_>>());
    assert_ne!(feeds[0], feeds[2]);
}

#[test]
fn vid_17_srt_loopback_or_transport_fallback() {
    let Some(backend) = ffmpeg() else {
        return;
    };
    if !backend.supports_protocol("srt") {
        let (mut parser, packets) = mock_transport();
        parser.push(&packets[0]);
        assert!(parser.push(&packets[1]).unwrap().is_keyframe);
        let srt = crate::streaming::srt_url(
            "srt://localhost:9000?passphrase=SecretPassphrase",
            None,
            None,
            None,
            120,
        )
        .unwrap();
        assert!(srt.contains("latency=120000"));
        assert!(!redact_media_url(&srt).contains("SecretPassphrase"));
        return;
    }
    let reservation = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);
    let endpoint = format!("srt://127.0.0.1:{port}");
    let profile = StreamOutputProfile {
        enabled: true,
        protocol: StreamEgressProtocol::SrtListener,
        url: endpoint.clone(),
        video: software_video(),
        ..StreamOutputProfile::default()
    };
    let key = EncoderGroupKey::from(&profile);
    let prod = production(FPS_30);
    let mut manager = StreamSinkManager::new(backend.clone(), prod.clone(), None, None);
    manager.start(profile).unwrap();
    let relay = Arc::new(crate::iso_audio::InputAudioRelay::default());
    let bridge = crate::iso_audio::IsoAudioBridge {
        upstream: None,
        relay: relay.clone(),
    };
    let id = InputId::new();
    let mut network = MediaFileSource::network(
        id,
        openmix_core::StreamProtocol::Srt,
        &endpoint,
        120,
        backend,
        &prod,
        Arc::new(FrameBufferPool::default()),
    )
    .unwrap()
    .with_audio_bridge(Some(Arc::new(bridge)));
    let mut generator = synthetic(TestPatternKind::MovingSweep, true, FPS_30);
    let mut samples = Vec::new();
    let mut i = 0_u64;
    let start = Instant::now();
    let mut heard_audio = false;
    loop {
        let elapsed = start.elapsed();
        // Queue a 41-frame startup burst before pacing the remaining frames.
        let deadline = Duration::from_nanos(i.saturating_sub(40) * 1_000_000_000 / 30);
        if elapsed < deadline {
            thread::sleep(deadline.saturating_sub(elapsed));
        }
        let time = tick(i, FPS_30);
        let frame = generator.poll_frame(time).unwrap();
        synthetic_audio(TestPatternKind::SmpteBars, i, FPS_30, &mut samples);
        let _ = manager.push(&key, CompositorOutputFrame::Pooled(frame), &samples);
        i += 1;
        let video_ready = network
            .poll_frame(time)
            .and_then(|frame| frame_stamp(&frame))
            .is_some_and(|stamp| stamp > 0);
        let mut received = [0.0f32; 3_200];
        relay.read(id, &mut received);
        heard_audio |= received.iter().any(|sample| sample.abs() > 0.01);
        if video_ready && heard_audio && manager.stats()[0].status == StreamStatus::Live {
            break;
        }
        assert!(
            elapsed < Duration::from_secs(12),
            "SRT loopback timed out: {:?} / {:?}",
            network.telemetry(),
            manager.stats()[0]
        );
    }
    assert_eq!(manager.stats()[0].frames_dropped_encode, 0);
    network.shutdown();
}

/// Encodes a 1080p60 transport stream shaped like the stream encoder output.
/// `audio_offset` delays the first AAC packet behind the opening keyframe.
fn egress_transport(
    backend: &FfmpegCliBackend,
    dir: &Fixture,
    audio_offset: Option<&str>,
) -> Vec<u8> {
    let path = dir
        .path()
        .join(format!("encoder-{}.ts", audio_offset.unwrap_or("none")));
    let mut cmd = backend.ffmpeg();
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=60"]);
    if let Some(offset) = audio_offset {
        cmd.args(["-itsoffset", offset])
            .args(["-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=48000"])
            .args([
                "-map", "0:v", "-map", "1:a", "-c:a", "aac", "-b:a", "160k", "-ac", "2",
            ]);
    }
    let probe = HwAccelProbe::new(backend.clone());
    let codec = VideoCodec::H264;
    let encoder = HwAccelProbe::encoder_candidates(EncoderPreference::AutoHw, codec)
        .into_iter()
        .find_map(|kind| probe.verify_encoder(kind, codec, &AtomicBool::new(false)))
        .expect("the SRT fixture requires a working H.264 encoder");
    cmd.args(["-t", "3", "-c:v", encoder]);
    if encoder == "libx264" {
        cmd.args(["-preset", "veryfast"]);
    }
    let status = cmd
        .args(["-g", "120", "-bf", "0"])
        .args(["-b:v", "6000k", "-maxrate", "6000k", "-bufsize", "12000k"])
        .args(["-f", "mpegts", "-mpegts_flags", "+resend_headers"])
        .args(["-pcr_period", "20", "-muxdelay", "0"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::read(path).unwrap()
}

/// Feeds the stream as the live packet queue does (from the first keyframe)
/// through the production egress mux and returns the probed output streams.
fn remux_through_egress(
    backend: &FfmpegCliBackend,
    dir: &Fixture,
    name: &str,
    transport: &[u8],
) -> String {
    use std::io::Write as _;
    let output = dir.path().join(name);
    assert!(!output.exists());
    let mut mux = ChildGuard(
        crate::streaming::egress_command(
            backend,
            StreamEgressProtocol::SrtCaller,
            output.to_str().unwrap(),
        )
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap(),
    );
    let mut stdin = mux.0.stdin.take().unwrap();
    let mut framer = crate::streaming::TsFramer::default();
    let mut started = false;
    for packet in transport.as_chunks::<188>().0 {
        if let Some(chunk) = framer.push(packet) {
            started |= chunk.is_keyframe;
            if started && stdin.write_all(&chunk.data).is_err() {
                break;
            }
        }
    }
    drop(stdin);
    let status = mux.0.wait().unwrap();
    assert!(
        status.success(),
        "egress mux rejected the stream: {status:?}"
    );
    let probe = crate::ffmpeg::command(&backend.ffprobe)
        .args(["-v", "error", "-show_entries"])
        .args([
            "stream=codec_type,codec_name,sample_rate,channels",
            "-of",
            "csv=p=0",
        ])
        .arg(&output)
        .stdout(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert!(probe.status.success());
    String::from_utf8(probe.stdout).unwrap()
}

#[test]
fn vid_19_egress_mux_finds_late_aac_and_accepts_video_only_streams() {
    let Some(backend) = ffmpeg() else {
        return;
    };
    let dir = Fixture::new();
    // The first AAC packet trails a 1080p keyframe, beyond a 32 KiB / 100 ms probe.
    let late_audio = egress_transport(&backend, &dir, Some("0.4"));
    let streams = remux_through_egress(&backend, &dir, "late-audio.ts", &late_audio);
    assert!(
        streams.lines().any(|line| line.starts_with("h264,video")),
        "{streams}"
    );
    assert!(
        streams.lines().any(|line| line == "aac,audio,48000,2"),
        "{streams}"
    );
    let video_only = egress_transport(&backend, &dir, None);
    let streams = remux_through_egress(&backend, &dir, "video-only.ts", &video_only);
    assert!(
        streams.lines().any(|line| line.starts_with("h264,video")),
        "{streams}"
    );
    assert!(!streams.contains("audio"), "{streams}");
}

/// Kills the helper process on every exit path, including a failed assertion.
struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn assert_receiving(listener: &mut ChildGuard, received: u64, stats: &StreamStats) {
    let exit = listener.0.try_wait().unwrap();
    assert!(
        exit.is_none(),
        "receiver lost its session: {exit:?}, {stats:?}"
    );
    assert!(received > 0, "receiver decoded no media: {stats:?}");
    assert_eq!(stats.status, StreamStatus::Live);
}

#[test]
fn vid_17b_srt_session_survives_media_arriving_after_the_inactivity_window() {
    let Some(backend) = ffmpeg() else {
        return;
    };
    if !backend.supports_protocol("srt") {
        return;
    }
    let reservation = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);
    let dir = Fixture::new();
    // A single-session receiver, as used by the soak harness: it exits as soon
    // as its first SRT session breaks, so no later attempt can reach it.
    let spawn_listener = |progress: &Path| {
        ChildGuard(
            backend
                .ffmpeg()
                .args(["-hide_banner", "-nostdin", "-progress"])
                .arg(progress)
                .arg("-i")
                .arg(format!(
                    "srt://127.0.0.1:{port}?mode=listener&latency=200000&listen_timeout=30000000"
                ))
                .args(["-f", "null", "-"])
                .spawn()
                .unwrap(),
        )
    };
    let progress = dir.path().join("listener.progress");
    let mut listener = spawn_listener(&progress);
    thread::sleep(Duration::from_millis(400));
    let profile = StreamOutputProfile {
        enabled: true,
        protocol: StreamEgressProtocol::SrtCaller,
        url: format!("srt://127.0.0.1:{port}?mode=caller&pkt_size=1316&latency=200000"),
        video: software_video(),
        ..StreamOutputProfile::default()
    };
    let key = EncoderGroupKey::from(&profile);
    let mut manager = StreamSinkManager::new(backend.clone(), production(FPS_60), None, None);
    manager.start(profile).unwrap();
    // Encoder warm-up longer than the transport inactivity window.
    thread::sleep(Duration::from_secs(6));
    let mut generator = synthetic(TestPatternKind::MovingSweep, true, FPS_60);
    let mut samples = Vec::new();
    let mut i = 0_u64;
    // Paces frames in real time until the receiver decodes media and the
    // channel reports Live, or 15 s pass.
    let mut pump = |manager: &mut StreamSinkManager, progress: &Path| {
        let start = Instant::now();
        let first = i;
        loop {
            let deadline = Duration::from_nanos((i - first) * 1_000_000_000 / 60);
            let elapsed = start.elapsed();
            thread::sleep(deadline.saturating_sub(elapsed));
            let frame = generator.poll_frame(tick(i, FPS_60)).unwrap();
            synthetic_audio(TestPatternKind::SmpteBars, i, FPS_60, &mut samples);
            let _ = manager.push(&key, CompositorOutputFrame::Pooled(frame), &samples);
            i += 1;
            let frames = std::fs::read_to_string(progress)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| line.strip_prefix("frame="))
                .filter_map(|value| value.trim().parse::<u64>().ok())
                .max()
                .unwrap_or(0);
            if (frames > 0 && manager.stats()[0].status == StreamStatus::Live)
                || elapsed > Duration::from_secs(15)
            {
                break frames;
            }
        }
    };
    let received = pump(&mut manager, &progress);
    let stats = manager.stats()[0].clone();
    assert_receiving(&mut listener, received, &stats);
    assert_eq!(
        stats.reconnect_count, 0,
        "warm-up was billed to the transport"
    );

    // Replace the receiver: the channel must reconnect on its own and deliver media again.
    drop(listener);
    let progress = dir.path().join("replacement.progress");
    let mut listener = spawn_listener(&progress);
    let received = pump(&mut manager, &progress);
    let stats = manager.stats()[0].clone();
    assert_receiving(&mut listener, received, &stats);
    assert!(stats.reconnect_count >= 1, "{stats:?}");

    let stopping = Instant::now();
    manager.stop(1).unwrap();
    assert!(!manager.is_active(1));
    assert!(
        stopping.elapsed() < Duration::from_secs(5),
        "teardown took {:?}",
        stopping.elapsed()
    );
}

#[test]
fn vid_18_playlist_selection_and_engine_shutdown() {
    let Some(backend) = ffmpeg() else {
        return;
    };
    let dir = Fixture::new();
    let blue = fixture_clip(&backend, &dir, "blue.mp4");
    let other = fixture_clip(&backend, &dir, "other.mp4");
    let slide = dir.path().join("slide.png");
    std::fs::write(&slide, png(45)).unwrap();
    let items = [blue, slide, other]
        .into_iter()
        .map(|path| PlaylistEntry::new(path.to_string_lossy().into_owned(), "Item", 500))
        .collect();
    let id = InputId::new();
    let mut core = openmix_core::StudioEngine::new(production(FPS_30));
    add_source(
        &mut core,
        id,
        InputSourceConfig::Playlist {
            items,
            shuffle: false,
        },
    );
    core.apply(CoreCommand::SetRecording { active: true })
        .unwrap();
    core.apply(CoreCommand::SetStreaming {
        channel: Some(1),
        active: true,
    })
    .unwrap();
    let compositor = Arc::new(LastFrame::default());
    let feedback = Arc::new(Feedback::default());
    let mut config = OutputSinkConfig {
        recording: RecordingConfig {
            video_source: openmix_core::OutputRoutingSource::Input(id),
            ..record_config(&dir, RecordingContainer::Mkv)
        },
        ..OutputSinkConfig::default()
    };
    config.streams[0] = StreamOutputProfile {
        enabled: true,
        url: "rtmp://127.0.0.1:1/live".into(),
        video_source: openmix_core::OutputRoutingSource::Input(id),
        video: software_video(),
        ..StreamOutputProfile::default()
    };
    let mut engine = VideoEngine::builder()
        .with_clock_mode(ClockMode::ManualStep)
        .with_disk_space(mock_disk())
        .with_compositor_sink(compositor.clone())
        .with_core_sender(feedback.clone())
        .build(Arc::new(core.snapshot()), config)
        .unwrap();
    wait_for(|| {
        engine.step().unwrap();
        compositor.0.lock().is_some()
    });
    core.apply(CoreCommand::SelectPlaylistItem { id, index: 1 })
        .unwrap();
    engine.notify_snapshot(Arc::new(core.snapshot())).unwrap();
    wait_for(|| {
        engine.step().unwrap();
        compositor
            .0
            .lock()
            .as_ref()
            .is_some_and(|frame| frame.alpha == AlphaMode::Straight)
    });
    assert!(feedback.0.lock().iter().any(|cmd| matches!(
        cmd,
        CoreCommand::ReportPlaylistPlayback { id: got, index: 1, .. } if *got == id
    )));
    let start = Instant::now();
    engine.shutdown();
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "shutdown took {:?}",
        start.elapsed()
    );
}

#[derive(Debug, Default)]
struct RecordingAudioState {
    samples: Vec<f32>,
    channels: u8,
    flushes: u64,
}

#[derive(Debug, Default)]
struct RecordingAudioBridge(Arc<Mutex<RecordingAudioState>>);

#[derive(Debug)]
struct RecordingAudioIngest {
    id: InputId,
    rate: u32,
    channels: u8,
    state: Arc<Mutex<RecordingAudioState>>,
}

impl AudioBridgeFactory for RecordingAudioBridge {
    fn attach_input_ingest(
        &self,
        input_id: InputId,
        source_sample_rate: u32,
        channels: u8,
    ) -> Option<Box<dyn AudioIngestStream>> {
        self.0.lock().channels = channels;
        Some(Box::new(RecordingAudioIngest {
            id: input_id,
            rate: source_sample_rate,
            channels,
            state: self.0.clone(),
        }))
    }

    fn attach_bus_tap(&self, _: openmix_core::AudioBusId) -> Option<Box<dyn AudioBusTap>> {
        None
    }
}

impl AudioIngestStream for RecordingAudioIngest {
    fn push_interleaved(&mut self, samples: &[f32]) -> usize {
        let ch = usize::from(self.channels.max(1));
        let frames = samples.len() / ch;
        self.state
            .lock()
            .samples
            .extend_from_slice(&samples[..frames * ch]);
        frames
    }
    fn available_frames(&self) -> usize {
        48_000
    }
    fn capacity_frames(&self) -> usize {
        48_000
    }
    fn sample_rate(&self) -> u32 {
        self.rate
    }
    fn channels(&self) -> u8 {
        self.channels
    }
    fn input_id(&self) -> InputId {
        self.id
    }
    fn flush(&mut self) {
        self.state.lock().flushes += 1;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BandColor {
    Red,
    Green,
    Black,
    Blue,
    White,
    Other,
}

fn classify_band_color(frame: &VideoFrame) -> BandColor {
    let [r, g, b, _] = rgb(frame, 32, 32);
    if r > 170 && g < 70 && b < 70 {
        BandColor::Red
    } else if g > 170 && r < 70 && b < 70 {
        BandColor::Green
    } else if b > 170 && r < 70 && g < 70 {
        BandColor::Blue
    } else if r < 40 && g < 40 && b < 40 {
        BandColor::Black
    } else if r > 200 && g > 200 && b > 200 {
        BandColor::White
    } else {
        BandColor::Other
    }
}

fn tone_amplitude_hz(samples: &[f32], channels: usize, freq_hz: f64) -> f64 {
    let frames = samples.len() / channels;
    if frames == 0 {
        return 0.0;
    }
    let mut re = 0.0_f64;
    let mut im = 0.0_f64;
    let step = std::f64::consts::TAU * freq_hz / 48_000.0;
    for (i, frame) in samples.chunks_exact(channels).enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let phase = step * i as f64;
        let sample = f64::from(frame[0]);
        re += sample * phase.cos();
        im += sample * phase.sin();
    }
    #[allow(clippy::cast_precision_loss)]
    {
        2.0 * (re * re + im * im).sqrt() / frames as f64
    }
}

fn max_window_tone_hz(samples: &[f32], channels: usize, window_frames: usize, freq_hz: f64) -> f64 {
    let stride = window_frames * channels;
    if samples.len() < stride {
        return tone_amplitude_hz(samples, channels, freq_hz);
    }
    samples
        .chunks_exact(stride)
        .map(|chunk| tone_amplitude_hz(chunk, channels, freq_hz))
        .fold(0.0_f64, f64::max)
}

fn max_sample_step(samples: &[f32], channels: usize) -> f32 {
    let mut max_delta = 0.0_f32;
    let mut prev: Option<&[f32]> = None;
    for frame in samples.chunks_exact(channels) {
        if let Some(last) = prev {
            for (&a, &b) in last.iter().zip(frame) {
                max_delta = max_delta.max((b - a).abs());
            }
        }
        prev = Some(frame);
    }
    max_delta
}

/// Generates a 2.0 s, 25 fps, 64x64 MKV (mpeg4 + 48 kHz stereo `pcm_s16le`):
/// - `[0, 400)` ms: Red + 4000 Hz
/// - `[400, 800)` ms: Green + 440 Hz
/// - `[800, 1200)` ms: Black + 4000 Hz
/// - `[1200, 1600)` ms: Blue + 440 Hz
/// - `[1600, 2000)` ms: White + 4000 Hz
fn banded_av_fixture(backend: &FfmpegCliBackend, dir: &Fixture, name: &str) -> PathBuf {
    let out = dir.path().join(name);
    let mut cmd = backend.ffmpeg();
    let result = crate::ffmpeg::capture(
        cmd.args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=0xff0000:s=64x64:r=25:d=0.4",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x00ff00:s=64x64:r=25:d=0.4",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x000000:s=64x64:r=25:d=0.4",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x0000ff:s=64x64:r=25:d=0.4",
            "-f",
            "lavfi",
            "-i",
            "color=c=0xffffff:s=64x64:r=25:d=0.4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=4000:sample_rate=48000:duration=0.4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=0.4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=4000:sample_rate=48000:duration=0.4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=0.4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=4000:sample_rate=48000:duration=0.4",
            "-filter_complex",
            "[0:v][1:v][2:v][3:v][4:v]concat=n=5:v=1:a=0[v];[5:a][6:a][7:a][8:a][9:a]concat=n=5:v=0:a=1,volume=5,aformat=channel_layouts=stereo[a]",
            "-map",
            "[v]",
            "-map",
            "[a]",
            "-c:v",
            "mpeg4",
            "-q:v",
            "2",
            "-g",
            "5",
            "-bf",
            "0",
            "-threads:v",
            "1",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(&out),
        Duration::from_secs(10),
        &AtomicBool::new(false),
    );
    assert!(result.is_some(), "banded AV fixture encode failed");
    out
}

/// Generates a 1.6 s, 48 kHz stereo PCM WAV:
/// - `[0, 400)` ms: 440 Hz
/// - `[400, 800)` ms: 4000 Hz
/// - `[800, 1200)` ms: 440 Hz
/// - `[1200, 1600)` ms: 4000 Hz
fn banded_audio_fixture(backend: &FfmpegCliBackend, dir: &Fixture, name: &str) -> PathBuf {
    let out = dir.path().join(name);
    let mut cmd = backend.ffmpeg();
    let result = crate::ffmpeg::capture(
        cmd.args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=0.4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=4000:sample_rate=48000:duration=0.4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=0.4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=4000:sample_rate=48000:duration=0.4",
            "-filter_complex",
            "[0:a][1:a][2:a][3:a]concat=n=4:v=0:a=1,volume=5,aformat=channel_layouts=stereo[a]",
            "-map",
            "[a]",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(&out),
        Duration::from_secs(10),
        &AtomicBool::new(false),
    );
    assert!(result.is_some(), "banded audio fixture encode failed");
    out
}

fn poll_dt(source: &mut dyn VideoSource, dt_us: u64) -> Option<Arc<VideoFrame>> {
    source.poll_frame(ClockTick {
        tick_index: 0,
        pts: crate::synthetic::ZERO_PTS,
        dt_us,
        missed_ticks: 0,
    })
}

#[test]
#[allow(clippy::too_many_lines)]
fn vid_20_media_trim_skip_seek_and_loop_eliminate_bleed_with_audio_ramps() {
    let Some(backend) = ffmpeg() else {
        return;
    };
    let dir = Fixture::new();
    let path = banded_av_fixture(&backend, &dir, "banded.mkv");
    let audio = Arc::new(RecordingAudioBridge::default());
    let mut source = MediaFileSource::open(
        InputId::new(),
        path.to_str().unwrap(),
        backend,
        Arc::new(FrameBufferPool::default()),
    )
    .unwrap()
    .with_audio_bridge(Some(audio.clone()));

    let skip = openmix_core::SkipSegment {
        start_ms: 800,
        end_ms: 1_200,
        label: Some("black".into()),
    };
    source
        .control(SourceControl::SetTrim {
            mark_in_ms: Some(400),
            mark_out_ms: Some(1_600),
            skip_segments: vec![skip],
        })
        .unwrap();
    assert_eq!(source.telemetry().position_ms, 400);
    source.control(SourceControl::Play).unwrap();

    let mut colors = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(15);
    while source.telemetry().state != InputState::Completed {
        assert!(Instant::now() < deadline, "trimmed playback stalled");
        if source.telemetry().health != SourceHealth::Ready {
            if let Some(frame) = poll_dt(&mut source, 0) {
                colors.push(classify_band_color(&frame));
            }
            thread::sleep(Duration::from_millis(4));
            continue;
        }
        if let Some(frame) = poll_dt(&mut source, 40_000) {
            colors.push(classify_band_color(&frame));
        }
        thread::sleep(Duration::from_millis(6));
    }
    assert_eq!(source.telemetry().state, InputState::Completed);
    assert_eq!(source.telemetry().position_ms, 1_600);
    assert!(
        colors.contains(&BandColor::Green),
        "expected green band: {colors:?}"
    );
    assert!(
        colors.contains(&BandColor::Blue),
        "expected blue band: {colors:?}"
    );
    assert!(
        !colors
            .iter()
            .any(|c| matches!(c, BandColor::Red | BandColor::Black | BandColor::White)),
        "skipped or trimmed frame leaked: {colors:?}"
    );
    let final_frame = poll_dt(&mut source, 40_000).expect("completed holds final valid frame");
    assert_eq!(classify_band_color(&final_frame), BandColor::Blue);

    let pcm = audio.0.lock().samples.clone();
    assert!(
        pcm.len() >= 20_000 * 2 && pcm.len() <= 44_000 * 2,
        "unexpected PCM frame count: {}",
        pcm.len() / 2
    );
    assert!(
        pcm[0].abs() <= 1e-4,
        "fade-in must start near zero: {}",
        pcm[0]
    );
    assert!(
        pcm[pcm.len() - 2].abs() <= 1e-4,
        "fade-out must end near zero: {}",
        pcm[pcm.len() - 2]
    );
    assert!(
        max_window_tone_hz(&pcm, 2, 960, 440.0) > 0.25,
        "expected playable 440 Hz tone"
    );
    assert!(
        max_window_tone_hz(&pcm, 2, 960, 4_000.0) < 0.08,
        "skipped/trimmed 4000 Hz tone leaked into PCM"
    );
    assert!(
        max_sample_step(&pcm, 2) < 0.08,
        "audible click discontinuity detected: {}",
        max_sample_step(&pcm, 2)
    );

    // Seeking inside the skipped span snaps forward to skip.end_ms (1200 ms, Blue).
    source
        .control(SourceControl::Seek {
            position_ms: 950,
            mode: SeekMode::Exact,
        })
        .unwrap();
    assert_eq!(source.telemetry().position_ms, 1_200);
    wait_for(|| {
        let frame = poll_dt(&mut source, 0);
        source.telemetry().health == SourceHealth::Ready
            && frame.is_some_and(|frame| classify_band_color(&frame) == BandColor::Blue)
    });
    assert!(audio.0.lock().flushes >= 1);

    // Looping wraps cleanly back to 400 ms (Green) without skipped frames or audio clicks.
    audio.0.lock().samples.clear();
    source.control(SourceControl::SetLoop(true)).unwrap();
    source.control(SourceControl::Restart).unwrap();
    let mut saw_green_first = false;
    let mut saw_blue = false;
    let mut saw_green_after_wrap = false;
    let deadline = Instant::now() + Duration::from_secs(15);
    while !saw_green_after_wrap {
        assert!(Instant::now() < deadline, "loop wrap test stalled");
        let dt = if source.telemetry().health == SourceHealth::Ready {
            40_000
        } else {
            0
        };
        if let Some(frame) = poll_dt(&mut source, dt) {
            let color = classify_band_color(&frame);
            assert!(
                !matches!(color, BandColor::Red | BandColor::Black | BandColor::White),
                "leaked forbidden band during loop: {color:?}"
            );
            if color == BandColor::Green && !saw_blue {
                saw_green_first = true;
            } else if color == BandColor::Blue && saw_green_first {
                saw_blue = true;
            } else if color == BandColor::Green && saw_blue {
                saw_green_after_wrap = true;
            }
        }
        thread::sleep(Duration::from_millis(6));
    }
    let loop_pcm = audio.0.lock().samples.clone();
    assert!(max_window_tone_hz(&loop_pcm, 2, 960, 4_000.0) < 0.08);
    assert!(max_sample_step(&loop_pcm, 2) < 0.08);
    source.shutdown();
}

#[test]
fn vid_21_audio_only_trim_skip_loop_and_click_free_ramps() {
    let Some(backend) = ffmpeg() else {
        return;
    };
    let dir = Fixture::new();
    let wav = banded_audio_fixture(&backend, &dir, "banded.wav");
    let audio = Arc::new(RecordingAudioBridge::default());
    let mut source = MediaFileSource::open(
        InputId::new(),
        wav.to_str().unwrap(),
        backend,
        Arc::new(FrameBufferPool::default()),
    )
    .unwrap()
    .with_audio_bridge(Some(audio.clone()));
    assert!(!source.capabilities().has_video);
    assert!(source.capabilities().has_audio);

    source
        .control(SourceControl::SetTrim {
            mark_in_ms: None,
            mark_out_ms: Some(1_200),
            skip_segments: vec![openmix_core::SkipSegment {
                start_ms: 400,
                end_ms: 800,
                label: Some("tone".into()),
            }],
        })
        .unwrap();
    source.control(SourceControl::Play).unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while source.telemetry().state != InputState::Completed {
        assert!(Instant::now() < deadline, "audio-only playback stalled");
        assert!(poll_dt(&mut source, 20_000).is_none());
        thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(source.telemetry().position_ms, 1_200);
    let pcm = audio.0.lock().samples.clone();
    assert!(
        pcm.len() >= 30_000 * 2 && pcm.len() <= 42_000 * 2,
        "unexpected audio-only PCM frame count: {}",
        pcm.len() / 2
    );
    assert!(pcm[pcm.len() - 2].abs() <= 1e-4);
    assert!(max_window_tone_hz(&pcm, 2, 960, 440.0) > 0.25);
    assert!(max_window_tone_hz(&pcm, 2, 960, 4_000.0) < 0.08);
    assert!(max_sample_step(&pcm, 2) < 0.08);

    // Loop mode wraps back to 0 ms without audio bleed or clicks.
    audio.0.lock().samples.clear();
    source.control(SourceControl::SetLoop(true)).unwrap();
    source.control(SourceControl::Restart).unwrap();
    let mut wrapped = false;
    let mut max_pos = 0;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !wrapped {
        assert!(Instant::now() < deadline, "audio-only loop stalled");
        let _ = poll_dt(&mut source, 20_000);
        let pos = source.telemetry().position_ms;
        if pos >= 800 {
            max_pos = max_pos.max(pos);
        } else if max_pos >= 800 && pos < 400 {
            wrapped = true;
        }
        thread::sleep(Duration::from_millis(4));
    }
    let loop_pcm = audio.0.lock().samples.clone();
    assert!(max_window_tone_hz(&loop_pcm, 2, 960, 4_000.0) < 0.08);
    assert!(max_sample_step(&loop_pcm, 2) < 0.08);
    source.shutdown();
}

#[test]
#[allow(clippy::too_many_lines)]
fn vid_22_playlist_per_entry_trim_audio_only_and_still_reconfig() {
    let Some(backend) = ffmpeg() else {
        return;
    };
    let dir = Fixture::new();
    let av = banded_av_fixture(&backend, &dir, "av.mkv");
    let wav = banded_audio_fixture(&backend, &dir, "audio.wav");
    let slide = dir.path().join("slide.png");
    std::fs::write(&slide, png(123)).unwrap();

    let mut entry0 = PlaylistEntry::new(av.to_string_lossy().into_owned(), "Clip 1", 2_000);
    entry0.mark_in_ms = Some(400);
    entry0.mark_out_ms = Some(1_600);
    entry0.skip_segments = vec![openmix_core::SkipSegment {
        start_ms: 800,
        end_ms: 1_200,
        label: Some("black".into()),
    }];

    let mut entry1 = PlaylistEntry::new(wav.to_string_lossy().into_owned(), "Audio", 1_600);
    entry1.mark_in_ms = Some(0);
    entry1.mark_out_ms = Some(1_200);
    entry1.skip_segments = vec![openmix_core::SkipSegment {
        start_ms: 400,
        end_ms: 800,
        label: Some("tone".into()),
    }];

    let mut entry2 = PlaylistEntry::new(slide.to_string_lossy().into_owned(), "Slide", 200);
    entry2.skip_segments = vec![openmix_core::SkipSegment {
        start_ms: 40,
        end_ms: 120,
        label: Some("ignored".into()),
    }];

    // Entry 3 leaves per-entry marks unset so input-level fallback marks govern it exclusively.
    let entry3 = PlaylistEntry::new(av.to_string_lossy().into_owned(), "Clip 2", 2_000);

    let audio = Arc::new(RecordingAudioBridge::default());
    let mut playlist = PlaylistSource::open_with(crate::ffmpeg::PlaylistOpen {
        id: InputId::new(),
        items: vec![entry0, entry1, entry2, entry3],
        shuffle: false,
        backend,
        pool: Arc::new(FrameBufferPool::default()),
        audio: Some(audio.clone()),
        reference: None,
        cancel: Arc::new(AtomicBool::new(false)),
        decoder: HwDecoderKind::Software,
        events: None,
    })
    .unwrap();

    // Input-level fallback marks (Blue band only: [1200, 1600)) must NOT override entry 0 or 1.
    playlist
        .control(SourceControl::SetMarkPoints {
            mark_in_ms: Some(1_200),
            mark_out_ms: Some(1_600),
        })
        .unwrap();
    assert_eq!(playlist.telemetry().position_ms, 400);
    playlist.control(SourceControl::Play).unwrap();

    let mut entry0_colors = Vec::new();
    let mut entry3_colors = Vec::new();
    let mut saw_audio_only = false;
    let mut saw_still = false;
    let deadline = Instant::now() + Duration::from_secs(20);
    while playlist.telemetry().state != InputState::Completed {
        assert!(
            Instant::now() < deadline,
            "playlist stalled at index {}: {:?}",
            playlist.selected_index(),
            playlist.telemetry()
        );
        let index = playlist.selected_index();
        let caps = playlist.capabilities();
        let dt = if index == 1 {
            saw_audio_only |= !caps.has_video && caps.has_audio;
            20_000
        } else if index == 2 {
            saw_still = true;
            40_000
        } else if playlist.telemetry().health == SourceHealth::Ready {
            40_000
        } else {
            0
        };
        if let Some(frame) = poll_dt(&mut playlist, dt) {
            if index == 0 {
                entry0_colors.push(classify_band_color(&frame));
            } else if index == 3 {
                entry3_colors.push(classify_band_color(&frame));
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(playlist.selected_index(), 3);
    assert!(
        saw_audio_only,
        "expected audio-only reconfiguration on entry 1"
    );
    assert!(saw_still, "expected still-image entry 2");
    assert!(entry0_colors.contains(&BandColor::Green));
    assert!(entry0_colors.contains(&BandColor::Blue));
    assert!(
        !entry0_colors
            .iter()
            .any(|c| matches!(c, BandColor::Red | BandColor::Black | BandColor::White)),
        "entry 0 leaked skipped/trimmed frame: {entry0_colors:?}"
    );
    assert!(entry3_colors.contains(&BandColor::Blue));
    assert!(
        entry3_colors.iter().all(|c| *c == BandColor::Blue),
        "entry 3 should inherit fallback marks [1200, 1600) only: {entry3_colors:?}"
    );
    let pcm = audio.0.lock().samples.clone();
    assert!(max_window_tone_hz(&pcm, 2, 960, 440.0) > 0.25);
    assert!(
        max_window_tone_hz(&pcm, 2, 960, 4_000.0) < 0.08,
        "playlist leaked skipped/trimmed audio"
    );
    assert!(max_sample_step(&pcm, 2) < 0.08);
    playlist.shutdown();
}

#[test]
fn iso_muxes_ordered_stereo_bus_tracks_with_titles() {
    use openmix_core::AudioBusId as Bus;

    let Some(backend) = ffmpeg() else {
        return;
    };
    let dir = Fixture::new();
    let prod = production(FPS_30);
    for container in [
        RecordingContainer::Mkv,
        RecordingContainer::Mov,
        RecordingContainer::FragmentedMp4,
    ] {
        let mut manager = IsoRecorderManager::default();
        let mut source = synthetic(TestPatternKind::MovingSweep, true, FPS_30);
        let id = source.id();
        let config = IsoRecorderConfig {
            directory: dir.path().into(),
            container,
            video: software_video(),
            include_input_audio: true,
            include_master_audio_track: true,
            audio_buses: vec![Bus::BusA],
            per_input_audio_buses: [(id.to_string(), vec![Bus::BusG, Bus::Master, Bus::BusB])]
                .into(),
            ..IsoRecorderConfig::default()
        };
        manager
            .add_with(
                id,
                1,
                "Buses",
                &config,
                &prod,
                backend.clone(),
                mock_disk(),
                None,
            )
            .unwrap();
        let path = manager.path(id).unwrap().to_owned();
        for index in 0..30 {
            let frame = source.poll_frame(tick(index, FPS_30)).unwrap();
            manager.push_frame(id, frame).unwrap();
            for track in 0..4 {
                manager
                    .push_audio(id, track, &[0.0; 3200], index * 1600)
                    .unwrap();
            }
        }
        assert_eq!(manager.stop(), 1, "{container:?}");
        let mut probe = std::process::Command::new(&backend.ffprobe);
        let json = crate::ffmpeg::capture(
            probe
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "a",
                    "-show_streams",
                    "-of",
                    "json",
                ])
                .arg(&path),
            Duration::from_secs(5),
            &AtomicBool::new(false),
        )
        .unwrap();
        let probe: serde_json::Value = serde_json::from_slice(&json).unwrap();
        let tracks = probe["streams"].as_array().unwrap();
        assert_eq!(tracks.len(), 4);
        let metadata = if container == RecordingContainer::Mkv {
            "title"
        } else {
            "handler_name"
        };
        for (track, title) in tracks
            .iter()
            .zip(["Input Audio", "Bus G", "Master", "Bus B"])
        {
            assert_eq!(track["channels"], 2);
            assert_eq!(track["tags"][metadata], title, "{container:?}");
        }
    }
}

#[test]
#[allow(clippy::too_many_lines)] // One real recording exercises all probes and sidecars.
fn captions_recording_remux_extracts_real_subcc_and_preserves_pcm() {
    use crate::captions::{
        cea::{Cea608Channel, Cea608Mode},
        sidecar::{SidecarFormat, SidecarWriter},
        ts_inject::TsCaptionInjectorState,
    };
    use std::process::Stdio;
    let Some(backend) = ffmpeg() else {
        return;
    };
    let dir = Fixture::new();
    let mut config = record_config(&dir, RecordingContainer::Mkv);
    config.audio_codec = AudioEncoderCodec::PcmS24Le;
    let mut feed = TsCaptionInjectorState::new(Cea608Channel::Cc1, Cea608Mode::PopOn, false);
    feed.push_cue("OPENMIX LIVE");
    feed.push_cue("NEXT CAPTION");
    let mut recorder = RecordingSink::open_with_captions(
        config,
        &production(FPS_30),
        backend.clone(),
        mock_disk(),
        None,
        false,
        Some(vec!["Master", "Bus A"]),
        Some(Arc::new(Mutex::new(feed))),
    )
    .unwrap();
    let path = recorder.path().to_owned();
    let mut source = synthetic(TestPatternKind::MovingSweep, true, FPS_30);
    for index in 0..90 {
        for track in 0..2 {
            recorder
                .push_track(track, &[0.; 3200], 48000, index * 1600)
                .unwrap();
        }
        recorder
            .push_video_frame(CompositorOutputFrame::Pooled(
                source.poll_frame(tick(index, FPS_30)).unwrap(),
            ))
            .unwrap();
    }
    recorder.finalize_and_stop().unwrap();
    for (format, expected) in [
        (
            SidecarFormat::WebVtt,
            "WEBVTT\n\n00:00:00.125 --> 00:00:02.000",
        ),
        (SidecarFormat::SubRip, "1\n00:00:00,125 --> 00:00:02,000"),
    ] {
        let (mut writer, sibling) = SidecarWriter::create(&path, format).unwrap();
        writer.write_cue(125, 2000, "OPENMIX LIVE").unwrap();
        assert_eq!(
            std::fs::read_to_string(sibling).unwrap(),
            format!("{expected}\nOPENMIX LIVE\n\n")
        );
    }
    let mut probe_cmd = crate::ffmpeg::command(&backend.ffprobe);
    let help = crate::ffmpeg::command(&backend.ffprobe)
        .args(["-h", "full"])
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    if String::from_utf8_lossy(&help.stdout).contains("-analyze_frames") {
        probe_cmd.arg("-analyze_frames");
    }
    let probe = probe_cmd
        .args([
            "-v",
            "error",
            "-show_streams",
            "-show_frames",
            "-of",
            "json",
        ])
        .arg(&path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        probe.status.success() && probe.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let data: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(data["streams"][0]["closed_captions"], 1);
    assert!(data["frames"].as_array().unwrap().iter().any(|frame| {
        frame["side_data_list"]
            .to_string()
            .contains("Closed Captions")
    }));
    for (index, name) in [(1, "Master"), (2, "Bus A")] {
        assert_eq!(data["streams"][index]["codec_name"], "pcm_s24le");
        assert_eq!(data["streams"][index]["tags"]["title"], name);
    }
    assert_eq!(stamps(&backend, &path), (0..90).collect::<Vec<_>>());
    // A relative filename avoids drive-letter escaping in lavfi.
    let out = backend
        .ffmpeg()
        .current_dir(dir.path())
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!(
                "movie={}[out0+subcc]",
                path.file_name().unwrap().to_str().unwrap()
            ),
            "-map",
            "0:s:0",
            "-f",
            "srt",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let has_line = |expected: &str| {
        text.lines().any(|l| {
            l.trim()
                .trim_end_matches("</font>")
                .rsplit(['>', '}'])
                .next()
                == Some(expected)
        })
    };
    assert!(
        out.status.success() && has_line("OPENMIX LIVE") && has_line("NEXT CAPTION"),
        "{text} {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
