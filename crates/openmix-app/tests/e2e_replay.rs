use std::{net::SocketAddr, time::Duration};

use openmix_api::ApiConfig;
use openmix_app::{AppConfig, StudioRuntime};
use openmix_compositor::ReadbackFormat;
use openmix_core::{
    CoreCommand as C, FrameRate, InputCategory, InputId, InputSourceConfig, MixId,
    ProductionSettings, ReplayCaptureProfile, ReplayConfig, ReplayEvent, ReplayInputConfig,
    StingerConfig, StingerSlot, StudioEventKind, StudioSnapshot, TestPatternKind, TransitionKind,
};
use openmix_ui::{UiBackend, UiNotice};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{sleep, timeout},
};

const WAIT: Duration = Duration::from_secs(120);

async fn until(mut predicate: impl FnMut() -> bool) {
    timeout(WAIT, async {
        while !predicate() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("studio did not reach the expected Replay state");
}

async fn post(addr: SocketAddr, route: &str, value: Value, status: u16) -> Value {
    timeout(WAIT, async {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let body = value.to_string();
        stream.write_all(format!(
            "POST /api/v1/replay/{route} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()
        ).as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        assert_eq!(head.split_whitespace().nth(1), Some(status.to_string().as_str()), "{route}: {body}");
        serde_json::from_str(body).unwrap()
    }).await.unwrap()
}

async fn add_sources(studio: &StudioRuntime) -> ([InputId; 4], InputId) {
    let cameras = std::array::from_fn(|_| InputId::new());
    let replay = InputId::new();
    let stinger = InputId::new();
    let sources = cameras
        .into_iter()
        .zip([0, 255, 64, 128])
        .map(|(id, level)| {
            (
                id,
                InputSourceConfig::Color {
                    rgba: [level, level, level, 255],
                },
            )
        })
        .chain([
            (
                replay,
                InputSourceConfig::Replay(ReplayInputConfig::default()),
            ),
            (
                stinger,
                InputSourceConfig::TestPattern {
                    pattern: TestPatternKind::MovingSweep,
                    animated: true,
                },
            ),
        ]);
    let backend = studio.backend();
    for (i, (id, source)) in sources.enumerate() {
        backend
            .dispatch_core(C::AddInput {
                id: Some(id),
                title: format!("Replay fixture {}", i + 1),
                short_title: None,
                category: InputCategory::None,
                source,
                insert_at: None,
                auto_assign_bus: true,
            })
            .unwrap();
    }
    backend
        .dispatch_core(C::ConfigureStinger {
            config: StingerConfig {
                slot: StingerSlot::ALL[0],
                input_id: Some(stinger),
                duration_ms: 600,
                cut_point: 0.5,
            },
        })
        .unwrap();
    backend
        .dispatch_core(C::CutDirect {
            mix: MixId::Main,
            input: cameras[0],
        })
        .unwrap();
    until(|| {
        let snapshot = studio.store().load_snapshot();
        snapshot.transitions.stingers[0].input_id == Some(stinger)
            && snapshot.mix(MixId::Main).program == Some(cameras[0])
    })
    .await;
    (cameras, replay)
}

fn program_frame_is(studio: &StudioRuntime, test: impl Fn(u8) -> bool) -> bool {
    studio
        .latest_readback()
        .is_some_and(|frame| match frame.format {
            ReadbackFormat::Nv12 => frame.data[..(frame.width * frame.height) as usize]
                .iter()
                .copied()
                .all(test),
            ReadbackFormat::Rgba8 => frame
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| test(pixel[0])),
        })
}

async fn check_export_failure(
    studio: &StudioRuntime,
    export_file: &std::path::Path,
    event_id: openmix_core::ReplayEventId,
) {
    std::fs::write(export_file, b"existing clip").unwrap();
    let expected = std::fs::File::create_new(export_file)
        .unwrap_err()
        .to_string();
    let addr = studio.http_addr().unwrap();
    post(
        addr,
        &format!("events/{event_id}/export"),
        json!({"output_path":"existing.mp4"}),
        202,
    )
    .await;
    until(|| studio.backend().poll_notices().into_iter().any(|notice| matches!(
        notice, UiNotice::ReplayExportFailed { event_id: id, reason } if id == event_id && reason == expected
    ))).await;
    assert_eq!(std::fs::read(export_file).unwrap(), b"existing clip");
}

fn reached_program(snapshot: &StudioSnapshot, id: InputId) -> bool {
    let main = snapshot.mix(MixId::Main);
    main.program == Some(id) && main.active_transition.is_none()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replay_captures_four_angles_plays_at_half_speed_and_returns_to_live() {
    let loopback = "127.0.0.1:0".parse().unwrap();
    let studio = StudioRuntime::headless(AppConfig {
        api: ApiConfig {
            http_bind: loopback,
            tcp_bind: loopback,
            ..ApiConfig::default()
        },
        production: ProductionSettings {
            width: 160,
            height: 90,
            frame_rate: FrameRate::new(24, 1),
            ..ProductionSettings::default()
        },
        no_default_inputs: true,
        audio_null: true,
        ..AppConfig::default()
    })
    .await
    .unwrap();
    let addr = studio.http_addr().unwrap();
    let export_dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let (cameras, replay) = add_sources(&studio).await;
    let config = ReplayConfig {
        camera_inputs: cameras.map(Some),
        storage_directory: export_dir.path().to_str().unwrap().to_owned(),
        capture_profile: ReplayCaptureProfile::Native,
        transition_in: TransitionKind::Stinger1,
        transition_in_ms: 0,
        transition_out: TransitionKind::Cut,
        ..ReplayConfig::default()
    };
    post(addr, "config", json!(config), 200).await;
    post(addr, "recording", json!({"active":true}), 200).await;
    until(|| {
        let snapshot = studio.store().load_snapshot();
        let status = &snapshot.replay.runtime;
        status.captured_frames.iter().all(|&count| count >= 20)
            && status.buffer_end_ms - status.buffer_start_ms >= 5_000
            && program_frame_is(&studio, |level| level < 40)
    })
    .await;
    post(
        addr,
        "mark",
        json!({"action":"last_seconds","seconds":5,"name":"Highlight"}),
        200,
    )
    .await;
    let event = studio.store().load_snapshot().replay.events[0].clone();
    assert_eq!(event.enabled_cameras, [true; 4]);
    assert_eq!(event.mark_out_ms - event.mark_in_ms, 5_000);
    check_export_failure(&studio, &export_dir.path().join("existing.mp4"), event.id).await;

    play_to_air(&studio, &event, replay).await;
    until(|| {
        let snapshot = studio.store().load_snapshot();
        let channel = &snapshot.replay.channels[0];
        reached_program(&snapshot, cameras[0])
            && !channel.playing
            && !channel.auto_return_armed
            && channel.position_ms >= event.mark_out_ms
            && program_frame_is(&studio, |level| level < 40)
    })
    .await;
    post(addr, "recording", json!({"active":false}), 200).await;
    timeout(WAIT, studio.shutdown()).await.unwrap().unwrap();
}

async fn play_to_air(studio: &StudioRuntime, event: &ReplayEvent, replay: InputId) {
    let addr = studio.http_addr().unwrap();
    let transport = "channel/A/transport";
    post(
        addr,
        transport,
        json!({"action":"play_event", "event_id":event.id, "camera":1, "speed":0.5}),
        200,
    )
    .await;
    until(|| {
        let snapshot = studio.store().load_snapshot();
        let channel = &snapshot.replay.channels[0];
        channel.playing
            && channel.active_camera == 0
            && channel.position_ms > event.mark_in_ms
            && (channel.speed - 0.5).abs() < f32::EPSILON
    })
    .await;
    let before = studio.store().load_snapshot().replay.channels[0].clone();
    post(addr, transport, json!({"action":"camera", "camera":2}), 200).await;
    let after = studio.store().load_snapshot().replay.channels[0].clone();
    assert_eq!(after.active_camera, 1);
    assert_eq!(after.transport_seq, before.transport_seq);
    assert!(after.position_ms >= before.position_ms);

    let transition = post(addr, transport, json!({"action":"to_air"}), 200).await;
    let events: Vec<openmix_core::StudioEvent> =
        serde_json::from_value(transition["events"].clone()).unwrap();
    assert!(events.iter().any(|event| matches!(event.kind,
        StudioEventKind::TransitionStarted { kind: TransitionKind::Stinger1, to: Some(id), duration_ms: 600, .. } if id == replay
    )));
    until(|| {
        reached_program(&studio.store().load_snapshot(), replay)
            && program_frame_is(studio, |level| level > 200)
    })
    .await;
}
