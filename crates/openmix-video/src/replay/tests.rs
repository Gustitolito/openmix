use super::{
    ReplayCoordinator, ReplayHub, ReplaySource, Store,
    codec::{Format, ReplayFrameCodec},
    source::{Sampler, audio},
};
use crate::{
    ClockTick, FrameBufferPool, RationalTimestamp, VideoCommand, VideoEvent, VideoSource,
    iso_audio::{
        AudioTapConsumer::{Iso, Replay},
        InputAudioRelay,
    },
};
use openmix_core::{
    FrameRate, InputId, ProductionSettings, ReplayAudioMode, ReplayChannel, ReplayEvent,
    ReplayEventId, ReplayState, ReplayStorageMode,
};
use std::{fs, path::PathBuf, sync::Arc, time::Duration};

fn event(start: u64, end: u64) -> ReplayEvent {
    ReplayEvent {
        id: ReplayEventId::new(),
        name: "Goal".into(),
        bank: 0,
        mark_in_ms: start,
        mark_out_ms: end,
        default_camera: 0,
        enabled_cameras: [true; 4],
        speed: 0.5,
        favorite: false,
        created_ms: end,
    }
}
fn put(store: &mut Store, state: &ReplayState, cam: usize, ms: u64, value: u8) {
    store
        .insert(
            cam,
            ms,
            Format {
                width: 2,
                height: 2,
                codec: ReplayFrameCodec::RawRgba,
            },
            vec![value; 16],
            &[0., 1., 1., 0.],
            state,
        )
        .unwrap();
}
#[test]
fn dual_consumer_resampling_and_independent_capacity() {
    let relay = InputAudioRelay::default();
    let id = InputId::new();
    for consumer in [Iso, Replay] {
        relay.register_consumer(consumer, id);
    }
    relay.push(id, &[1., 2., 3.], 24000, 1);
    let mut a = [0.; 12];
    let mut b = [0.; 12];
    assert_eq!(relay.read_consumer(Replay, id, &mut a), 6);
    assert_eq!(relay.read_consumer(Iso, id, &mut b), 6);
    assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits));
    assert_eq!(a[4].to_bits(), 2f32.to_bits());
    relay.unregister_consumer(Iso, id);
    relay.push(id, &vec![0.5; 96002], 48000, 2);
    assert_eq!(relay.read_consumer(Iso, id, &mut a), 0);
    assert_eq!(relay.read_consumer(Replay, id, &mut vec![0.; 96002]), 48000);
}
#[test]
fn rolling_start_tracks_first_live_frame_across_lanes() {
    let mut store = Store::default();
    let mut state = ReplayState::default();
    state.events.push(event(0, 100));
    put(&mut store, &state, 0, 0, 1);
    put(&mut store, &state, 1, 304_999, 2);
    put(&mut store, &state, 1, 305_017, 3);
    put(&mut store, &state, 0, 365_000, 4);
    assert_eq!(store.status.buffer_start_ms, 0);
    assert_eq!(store.status.rolling_window_start_ms(), 305_017);
    assert_eq!(store.status.rolling_duration_ms(), 59_983);
    assert_eq!(store.lanes[0].around(0).unwrap().0.ms, 0);
}

#[test]
fn fast_downscale_preserves_strided_rgba_and_bgra_quadrants() {
    use crate::{AlphaMode, Colorimetry, FrameInfo, PixelFormat, Rational};
    use openmix_core::ReplayCaptureProfile;
    let pool = FrameBufferPool::default();
    let mut scratch = super::codec::EncodeScratch::default();
    let colors = [
        [211, 17, 93, 127],
        [19, 185, 37, 255],
        [41, 79, 223, 255],
        [127, 111, 55, 255],
    ];
    // 1920 is aligned already. The second 16:9 surface has 128 padding bytes per row.
    for (width, height) in [(1920, 1080), (1952, 1098)] {
        for format in [PixelFormat::Rgba8, PixelFormat::Bgra8] {
            let mut planes = pool.acquire(width, height, format).unwrap();
            let stride = planes.plane_layout(0).unwrap().stride_bytes;
            let bytes = planes.plane_bytes_mut(0).unwrap();
            bytes.fill(0xee);
            for (y, row) in bytes.chunks_exact_mut(stride).enumerate() {
                for (x, pixel) in row[..width as usize * 4]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .enumerate()
                {
                    *pixel = colors[2 * usize::from(y >= height as usize / 2)
                        + usize::from(x >= width as usize / 2)];
                    if format == PixelFormat::Bgra8 {
                        pixel.swap(0, 2);
                    }
                }
            }
            let frame = FrameInfo {
                source_id: None,
                sequence: 0,
                pts: tick().pts,
                duration: Rational::frame_period(FrameRate::new(30, 1)),
                width,
                height,
                format,
                colorimetry: Colorimetry::SRGB_FULL,
                alpha: AlphaMode::Opaque,
            }
            .with_planes(planes);
            let (out, data) = ReplayFrameCodec::RawRgba
                .encode(&frame, ReplayCaptureProfile::P720, &mut scratch)
                .unwrap();
            assert_eq!((out.width, out.height), (1280, 720));
            assert_eq!(data.len(), 1280 * 720 * 4);
            for (i, pixel) in data.as_chunks::<4>().0.iter().enumerate() {
                assert_eq!(
                    *pixel,
                    colors[2 * usize::from(i / 1280 >= 360) + usize::from(i % 1280 >= 640)]
                );
            }
        }
    }
}

#[test]
fn yuv_sampling_respects_chroma_stride_and_odd_row_widths() {
    use crate::{AlphaMode, Colorimetry, FrameInfo, PixelFormat, Rational};
    use openmix_core::ReplayCaptureProfile;
    let pool = FrameBufferPool::default();
    let mut scratch = super::codec::EncodeScratch::default();
    for format in [
        PixelFormat::Nv12,
        PixelFormat::P010Le,
        PixelFormat::Yuv420p,
        PixelFormat::Uyvy,
        PixelFormat::Yuy2,
    ] {
        let mut planes = pool.acquire(3, 3, format).unwrap();
        // Neutral black on the first two rows, then saturated red on the last.
        let tight = match format {
            PixelFormat::Nv12 => vec![
                16, 16, 16, 16, 16, 16, 63, 63, 63, 128, 128, 128, 128, 102, 240, 102, 240,
            ],
            PixelFormat::Yuv420p => vec![
                16, 16, 16, 16, 16, 16, 63, 63, 63, 128, 128, 102, 102, 128, 128, 240, 240,
            ],
            PixelFormat::P010Le => [
                16, 16, 16, 16, 16, 16, 63, 63, 63, 128, 128, 128, 128, 102, 240, 102, 240,
            ]
            .into_iter()
            .flat_map(|v| [0, v])
            .collect(),
            PixelFormat::Uyvy => {
                [[128, 16, 128, 16].repeat(4), [102, 63, 240, 63].repeat(2)].concat()
            }
            PixelFormat::Yuy2 => {
                [[16, 128, 16, 128].repeat(4), [63, 102, 63, 240].repeat(2)].concat()
            }
            _ => unreachable!(),
        };
        planes.read_tight(tight.as_slice()).unwrap();
        let frame = FrameInfo {
            source_id: None,
            sequence: 0,
            pts: tick().pts,
            duration: Rational::frame_period(FrameRate::new(30, 1)),
            width: 3,
            height: 3,
            format,
            colorimetry: Colorimetry::HD_BT709_LIMITED,
            alpha: AlphaMode::Opaque,
        }
        .with_planes(planes);
        let (_, data) = ReplayFrameCodec::RawRgba
            .encode(&frame, ReplayCaptureProfile::Native, &mut scratch)
            .unwrap();
        assert_eq!(&data[..24], [0, 0, 0, 255].repeat(6), "{format:?}");
        assert_eq!(&data[24..], [255, 1, 0, 255].repeat(3), "{format:?}");
    }
}

#[test]
fn ram_age_pressure_and_pins_across_lanes() {
    let mut store = Store::default();
    let mut state = ReplayState::default();
    state.config.buffer_seconds = 5;
    state.events.push(event(0, 10));
    for cam in 0..4 {
        put(&mut store, &state, cam, 0, 1);
        put(&mut store, &state, cam, 1000, 2);
    }
    put(&mut store, &state, 0, 7000, 3);
    assert_eq!(store.status.storage_used_bytes, 5 * 32);
    store.prune(&state.events, 5000, 128);
    assert_eq!(store.status.storage_used_bytes, 128);
    for lane in &store.lanes {
        assert_eq!(lane.around(7000).unwrap().0.ms, 0);
    }
    store.prune(&[], 5000, 128);
    assert_eq!(store.status.storage_used_bytes, 0);
}
fn directory() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .join(format!("replay-{}", InputId::new()));
    fs::create_dir_all(&path).unwrap();
    path
}
#[test]
fn disk_rotation_binary_seek_pruning_and_cleanup() {
    let dir = directory();
    let mut state = ReplayState::default();
    state.config.storage_mode = ReplayStorageMode::Disk;
    state.config.storage_directory = dir.display().to_string();
    state.config.buffer_seconds = 5;
    state.config.min_free_disk_mb = 256;
    state.events.push(event(0, 100));
    let mut store = Store::default();
    for (t, v) in [
        (0, 1),
        (4500, 2),
        (5000, 3),
        (9000, 4),
        (10000, 5),
        (15000, 6),
    ] {
        put(&mut store, &state, 0, t, v);
    }
    let path = dir.join("replay_cam0_seg_000000.omxr");
    assert_eq!(&fs::read(&path).unwrap()[..8], b"OMXR0001");
    assert!(!dir.join("replay_cam0_seg_000001.omxr").exists());
    let (a, b) = store.lanes[0].around(4600).unwrap();
    assert_eq!(a.decode().unwrap(), vec![2; 16]);
    assert_eq!(b.unwrap().ms, 10000);
    assert_eq!(a.pcm().unwrap().len(), 4);
    drop(a);
    drop(store);
    assert_eq!(dir.read_dir().unwrap().count(), 0);
    fs::remove_dir(dir).unwrap();
}
fn tick() -> ClockTick {
    ClockTick {
        tick_index: 1,
        pts: RationalTimestamp::from_micros(40000),
        dt_us: 40000,
        missed_ticks: 0,
    }
}
fn pixel(source: &mut ReplaySource) -> u8 {
    source
        .poll_frame(tick())
        .unwrap()
        .cpu_planes()
        .unwrap()
        .slab_bytes()[0]
}
#[test]
fn fractional_motion_cache_switch_step_and_completion() {
    let hub = Arc::new(ReplayHub::default());
    let mut state = ReplayState::default();
    let mut source = ReplaySource::new(
        InputId::new(),
        ReplayChannel::A,
        hub.clone(),
        Arc::new(FrameBufferPool::default()),
        ProductionSettings {
            width: 64,
            height: 64,
            ..ProductionSettings::default()
        },
        None,
    );
    assert_eq!(pixel(&mut source), 16);
    for cam in 0..2 {
        for (ms, value) in [(0, 0), (40, 40), (90, 90)] {
            put(
                &mut hub.store.lock(),
                &state,
                cam,
                ms,
                value + u8::try_from(cam).unwrap() * 100,
            );
        }
    }
    let c = &mut state.channels[0];
    c.playing = true;
    c.live_follow = false;
    c.speed = 0.25;
    c.transport_seq = 1;
    hub.state.store(Arc::new(state.clone()));
    assert_eq!(pixel(&mut source), 0);
    assert_eq!(pixel(&mut source), 10);
    assert_eq!(pixel(&mut source), 20);
    assert_eq!(source.telemetry().frames_decoded, 2);
    state.channels[0].active_camera = 1;
    state.channels[0].speed = 0.5;
    hub.state.store(Arc::new(state.clone()));
    assert_eq!(pixel(&mut source), 140);
    for (step, expected) in [(1, 190), (-1, 140)] {
        let c = &mut state.channels[0];
        c.playing = false;
        c.pending_step_frames = step;
        c.transport_seq += 1;
        hub.state.store(Arc::new(state.clone()));
        assert_eq!(pixel(&mut source), expected);
        assert_eq!(pixel(&mut source), expected);
    }
    state.events.push(event(0, 40));
    let c = &mut state.channels[0];
    c.transport_seq += 1;
    c.active_event_id = Some(state.events[0].id);
    c.playing = true;
    c.pending_step_frames = 0;
    c.looping = true;
    hub.state.store(Arc::new(state.clone()));
    assert_eq!(pixel(&mut source), 100);
    assert_eq!(pixel(&mut source), 120);
    assert_eq!(pixel(&mut source), 100);
    state.channels[0].looping = false;
    hub.state.store(Arc::new(state));
    pixel(&mut source);
    pixel(&mut source);
    assert!(hub.feedback[0].lock().complete);
}
#[test]
fn audio_modes_and_nearest() {
    let hub = ReplayHub::default();
    let state = ReplayState::default();
    put(&mut hub.store.lock(), &state, 0, 0, 0);
    put(&mut hub.store.lock(), &state, 0, 40, 80);
    assert_eq!(
        Sampler::default().sample(&hub, 0, 30., false).unwrap().1[0],
        80
    );
    for (mode, speed, expected) in [
        (ReplayAudioMode::MuteInSlowMo, 0.5, 0.),
        (ReplayAudioMode::Muted, 1., 0.),
        (ReplayAudioMode::TimeScaled, 0.5, 0.5),
        (ReplayAudioMode::MuteInSlowMo, 1., 1.),
    ] {
        let pcm = audio(&hub, 0, 0., speed, mode, 2).unwrap();
        assert!((pcm[2] - expected).abs() < 1e-5);
    }
}
#[test]
fn export_mp4_and_probe() {
    let Some(backend) = crate::tests::ffmpeg() else {
        return;
    };
    let dir = directory();
    let path = dir.join("highlight.mp4");
    let mut coordinator = ReplayCoordinator::new();
    let mut state = ReplayState::default();
    state.events.push(event(0, 500));
    let event_id = state.events[0].id;
    for ms in (0..=500).step_by(20) {
        coordinator
            .hub
            .store
            .lock()
            .insert(
                0,
                ms,
                Format {
                    width: 64,
                    height: 64,
                    codec: ReplayFrameCodec::RawRgba,
                },
                vec![127; 64 * 64 * 4],
                &[0.1; 1920],
                &state,
            )
            .unwrap();
    }
    put(&mut coordinator.hub.store.lock(), &state, 1, 365_000, 1);
    assert_eq!(coordinator.hub.store.lock().status.rolling_duration_ms(), 0);
    let (tx, rx) = crossbeam_channel::bounded(2);
    coordinator.export_clip(
        VideoCommand::ExportReplayClip {
            event_id,
            camera: 0,
            speed: 0.5,
            output_path: path.clone(),
        },
        &state,
        backend.clone(),
        FrameRate::new(30, 1),
        tx,
    );
    let result = rx.recv_timeout(Duration::from_secs(45)).unwrap();
    assert_eq!(
        result,
        VideoEvent::ReplayExportFinished {
            event_id,
            path: path.clone()
        }
    );
    let metadata = backend.probe_media(path.to_str().unwrap()).unwrap();
    assert_eq!(metadata.audio_tracks, 1);
    assert_eq!(metadata.width, 64);
    assert!(metadata.duration_ms >= 900);
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn jpeg_workers_drop_when_backlogged_and_release_pool_slabs() {
    let pool = Arc::new(FrameBufferPool::default());
    let mut coordinator = ReplayCoordinator::new();
    let hub = coordinator.hub.clone();
    let relay = InputAudioRelay::default();
    let mut state = ReplayState::default();
    state.config.camera_inputs = std::array::from_fn(|_| Some(InputId::new()));
    state.recording = true;
    let mut source = crate::SyntheticSource::color(
        InputId::new(),
        ProductionSettings {
            width: 64,
            height: 64,
            ..ProductionSettings::default()
        },
        pool.clone(),
        [200, 40, 60, 255],
    );
    let frame = source.poll_frame(tick()).unwrap();
    drop(source);
    let guard = hub.store.lock();
    for i in 1..=8 {
        let mut clock = tick();
        clock.pts = RationalTimestamp::from_micros(i * 40000);
        coordinator.tick(clock, &state, &relay, None, |_| Some(frame.clone()));
    }
    assert!(coordinator.dropped.iter().all(|&n| n >= 5));
    state.recording = false;
    coordinator.sync_state(&state, &relay);
    assert_eq!(
        coordinator.capture_synced(),
        None,
        "store writes still held"
    );
    drop(guard);
    drop(frame);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while coordinator.capture_synced().is_none() {
        assert!(std::time::Instant::now() < deadline, "replay did not drain");
        std::thread::sleep(Duration::from_millis(1));
    }
    coordinator.new_session();
    assert!(!Arc::ptr_eq(&hub, &coordinator.hub));
    assert_eq!(coordinator.hub.store.lock().status.captured_frames, [0; 4]);
    drop(coordinator);
    assert_eq!(pool.in_use_buffers(), 0);
    let store = hub.store.lock();
    for lane in &store.lanes {
        let entry = lane.around(40).unwrap().0;
        assert_eq!(entry.ms, 40);
        let pixels = entry.decode().unwrap();
        assert!(pixels[0].abs_diff(200) < 5);
    }
}

#[test]
fn quad_samples_each_lane_at_the_same_playhead_and_marks_the_selected_camera() {
    let hub = Arc::new(ReplayHub::default());
    let mut state = ReplayState::default();
    state.config.camera_inputs = [
        Some(InputId::new()),
        Some(InputId::new()),
        None,
        Some(InputId::new()),
    ];
    state.channels[1].quad_view = true;
    state.channels[1].live_follow = false;
    state.channels[1].active_camera = 1;
    state.channels[1].position_ms = 100;
    {
        let mut store = hub.store.lock();
        for (camera, value) in [(0, 25), (1, 50), (2, 75)] {
            put(&mut store, &state, camera, 0, value);
            put(&mut store, &state, camera, 100, value + 10);
            put(&mut store, &state, camera, 200, value + 20);
        }
    }
    hub.state.store(Arc::new(state));
    let mut source = ReplaySource::new(
        InputId::new(),
        ReplayChannel::B,
        hub,
        Arc::new(FrameBufferPool::default()),
        ProductionSettings {
            width: 8,
            height: 8,
            ..ProductionSettings::default()
        },
        None,
    );
    let frame = source.poll_frame(tick()).unwrap();
    assert_eq!((frame.width, frame.height), (8, 8));
    let mut pixels = Vec::new();
    frame
        .cpu_planes()
        .unwrap()
        .write_tight(&mut pixels)
        .unwrap();
    let pixel = |x: usize, y: usize| &pixels[(y * 8 + x) * 4..][..4];
    assert_eq!(pixel(2, 2), [35, 35, 35, 255]);
    assert_eq!(pixel(6, 2), [60, 60, 60, 255]);
    assert_eq!(pixel(4, 0), [100, 166, 184, 255]);
    assert_eq!(pixel(0, 0), [35, 35, 35, 255]);
    assert_eq!(pixel(2, 6), [16, 19, 24, 255]);
    assert_eq!(pixel(6, 6), [16, 19, 24, 255]);
}

#[test]
fn disk_lanes_use_camera_directories_and_rotate_independently() {
    let root = tempfile::tempdir().unwrap();
    let dirs = ["default", "second", "third"].map(|name| root.path().join(name));
    for dir in &dirs {
        fs::create_dir(dir).unwrap();
    }
    let mut state = ReplayState::default();
    state.config.storage_mode = ReplayStorageMode::Disk;
    state.config.storage_directory = dirs[0].to_string_lossy().into_owned();
    state
        .config
        .camera_storage_directories
        .insert("2".into(), dirs[1].to_string_lossy().into_owned());
    state
        .config
        .camera_storage_directories
        .insert("4".into(), dirs[2].to_string_lossy().into_owned());
    state.config.min_free_disk_mb = 256;
    state.config.buffer_seconds = 5;
    let mut store = Store::default();
    for (camera, value) in (0..4).zip(10_u8..14) {
        put(&mut store, &state, camera, 0, value);
        put(&mut store, &state, camera, 5_000, value);
    }
    let target = |camera| &dirs[[0, 1, 0, 2][camera]];
    for camera in 0..4 {
        assert!(
            target(camera)
                .join(format!("replay_cam{camera}_seg_000000.omxr"))
                .exists()
        );
        assert!(
            target(camera)
                .join(format!("replay_cam{camera}_seg_000001.omxr"))
                .exists()
        );
    }
    for camera in 0..4 {
        put(&mut store, &state, camera, 11_000, 30);
    }
    for camera in 0..4 {
        assert!(
            !target(camera)
                .join(format!("replay_cam{camera}_seg_000000.omxr"))
                .exists()
        );
        assert!(
            !target(camera)
                .join(format!("replay_cam{camera}_seg_000001.omxr"))
                .exists()
        );
        assert!(
            target(camera)
                .join(format!("replay_cam{camera}_seg_000002.omxr"))
                .exists()
        );
    }
    drop(store);
    assert!(
        dirs.iter()
            .all(|dir| fs::read_dir(dir).unwrap().next().is_none())
    );
}
