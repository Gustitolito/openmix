#[allow(dead_code)]
#[path = "support/http.rs"]
mod http_support;

use std::{fs, path::PathBuf, sync::Arc, time::Duration};

use http_support::{Http, http};
use openmix_api::{
    ApiAuthConfig, ApiConfig, ApiServer, ApiServerHandle, AuthMode, TestEngineActor,
};
use openmix_core::{
    CoreCommand, CueId, CuePoint, InputCategory, InputId, InputSourceConfig, InputState,
    PlaylistEntry, ProductionSettings, RundownCue, RundownCueAction, SkipSegment, StudioEngine,
};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    task::JoinHandle,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const DEADLINE: Duration = Duration::from_secs(3);
const TOKEN: &str = "operator-test-token";
const AUTH: &str = "Authorization: Bearer operator-test-token\r\n";
const JSON_AUTH: &str =
    "Authorization: Bearer operator-test-token\r\nContent-Type: application/json\r\n";
const PREFIX: &str = "/api/v1";
const VERSION_HEADER: &str = "x-openmix-api-version";

struct Fixture {
    server: ApiServerHandle,
    shutdown: CancellationToken,
    actor: JoinHandle<()>,
    program: InputId,
}

impl Fixture {
    async fn start(cadence: Duration, sandbox: Option<PathBuf>) -> Self {
        let config = ApiConfig {
            http_bind: "127.0.0.1:0".parse().unwrap(),
            tcp_bind: "127.0.0.1:0".parse().unwrap(),
            auth: ApiAuthConfig {
                mode: AuthMode::BearerToken {
                    token: TOKEN.to_owned(),
                },
                allow_unauthenticated_health: true,
            },
            preset_sandbox_dir: sandbox,
            ..ApiConfig::default()
        };
        let mut engine = StudioEngine::new(ProductionSettings::default());
        let program = InputId::new();
        engine
            .apply(CoreCommand::AddInput {
                id: Some(program),
                title: "Program".into(),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::Blank,
                insert_at: None,
                auto_assign_bus: true,
            })
            .unwrap();
        let shutdown = CancellationToken::new();
        let (sink, actor) =
            TestEngineActor::spawn_with_cadence(engine, shutdown.clone(), cadence, 256);
        let server = ApiServer::serve(config, Arc::new(sink), None, shutdown.child_token())
            .await
            .unwrap();
        Self {
            server,
            shutdown,
            actor,
            program,
        }
    }

    async fn get(&self, resource: &str) -> Http {
        http(
            self.server.http_addr,
            "GET",
            &format!("{PREFIX}/{resource}"),
            AUTH,
            "",
        )
        .await
    }

    async fn post(&self, resource: &str, body: &Value) -> Http {
        http(
            self.server.http_addr,
            "POST",
            &format!("{PREFIX}/{resource}"),
            JSON_AUTH,
            &body.to_string(),
        )
        .await
    }

    async fn delete(&self, resource: &str) -> Http {
        http(
            self.server.http_addr,
            "DELETE",
            &format!("{PREFIX}/{resource}"),
            AUTH,
            "",
        )
        .await
    }

    async fn post_ok(&self, resource: &str, body: &Value) -> Value {
        let response = self.post(resource, body).await;
        assert_eq!(response.status(), 200, "{resource}: {}", response.body);
        assert_eq!(response.header(VERSION_HEADER), Some("1"));
        response.json()
    }

    async fn add_input(&self, title: &str, source: InputSourceConfig) -> InputId {
        let id = InputId::new();
        let command = CoreCommand::AddInput {
            id: Some(id),
            title: title.into(),
            short_title: None,
            category: InputCategory::None,
            source,
            insert_at: None,
            auto_assign_bus: false,
        };
        self.post_ok("command", &json!({"kind": "core", "command": command}))
            .await;
        id
    }

    async fn add_video(&self, title: &str, path: impl Into<String>) -> InputId {
        self.add_input(title, InputSourceConfig::VideoFile { path: path.into() })
            .await
    }

    async fn input_json(&self, id: InputId) -> Value {
        let state = self.get("state").await.json();
        let target = json!(id);
        state["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|input| input["id"] == target)
            .cloned()
            .unwrap()
    }

    async fn stop(self) {
        self.shutdown.cancel();
        timeout(DEADLINE, self.server.wait())
            .await
            .unwrap()
            .unwrap();
        timeout(DEADLINE, self.actor).await.unwrap().unwrap();
    }
}

async fn read_line(tcp: &mut BufReader<TcpStream>) -> String {
    let mut line = String::new();
    assert_ne!(
        timeout(DEADLINE, tcp.read_line(&mut line))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    line
}

async fn exchange(tcp: &mut BufReader<TcpStream>, command: &str) -> String {
    tcp.get_mut()
        .write_all(format!("{command}\r\n").as_bytes())
        .await
        .unwrap();
    read_line(tcp).await
}

fn assert_hides_paths(body: &str, secrets: &[&str]) {
    let lower = body.to_ascii_lowercase();
    for secret in secrets {
        assert_ne!(*secret, "");
        assert!(
            !lower.contains(&secret.to_ascii_lowercase()),
            "response leaked path fragment {secret:?}: {body}"
        );
    }
}

fn timed_cue(title: &str, duration_ms: u64, action: RundownCueAction) -> RundownCue {
    let mut cue = RundownCue::new(CueId::new(), title, action);
    cue.planned_duration_ms = duration_ms;
    cue
}

#[tokio::test]
async fn trim_and_cue_jump_routes_update_single_file_and_playlist_state() {
    let f = Fixture::start(Duration::from_secs(60), None).await;
    let clip = f.add_video("Clip", "clip.mp4").await;
    let report = CoreCommand::ReportInputPlayback {
        id: clip,
        state: InputState::Paused,
        position_ms: 0,
        duration_ms: 10_000,
    };
    f.post_ok("command", &json!({"kind": "core", "command": report}))
        .await;

    let (cue_a, cue_b) = (CueId::new(), CueId::new());
    let trim = json!({
        "mark_in_ms": 200,
        "mark_out_ms": 8000,
        "skip_segments": [SkipSegment {
            start_ms: 500,
            end_ms: 1200,
            label: Some("Dead air".into()),
        }],
        "cues": [
            CuePoint { id: cue_a, label: "Inside skip".into(), position_ms: 600 },
            CuePoint { id: cue_b, label: "Chapter 2".into(), position_ms: 3500 },
        ],
    });
    assert_eq!(
        f.post_ok(&format!("inputs/{clip}/trim"), &trim).await["ok"],
        true
    );

    let playback = &f.input_json(clip).await["playback"];
    assert_eq!(playback["mark_in_ms"], 200);
    assert_eq!(playback["mark_out_ms"], 8000);
    assert_eq!(playback["position_ms"], 200);
    assert_eq!(playback["skip_segments"][0]["end_ms"], 1200);
    assert_eq!(playback["cues"][1]["id"], json!(cue_b));

    f.post_ok(&format!("inputs/{clip}/cue"), &json!({"cue": cue_a}))
        .await;
    assert_eq!(f.input_json(clip).await["playback"]["position_ms"], 1200);
    f.post_ok(&format!("inputs/{clip}/cue"), &json!({"cue": cue_b}))
        .await;
    assert_eq!(f.input_json(clip).await["playback"]["position_ms"], 3500);
    f.post_ok(
        "command",
        &json!({"kind": "function", "Function": "PreviousCue", "Input": clip}),
    )
    .await;
    assert_eq!(f.input_json(clip).await["playback"]["position_ms"], 1200);

    let playlist = f
        .add_input(
            "List",
            InputSourceConfig::Playlist {
                items: vec![
                    PlaylistEntry::new("part1.mp4", "Part 1", 5_000),
                    PlaylistEntry::new("part2.mp4", "Part 2", 6_000),
                ],
                shuffle: false,
            },
        )
        .await;
    let entry_cue = CueId::new();
    let entry_trim = json!({
        "entry": 0,
        "mark_in_ms": 300,
        "mark_out_ms": 4000,
        "cues": [CuePoint { id: entry_cue, label: "Entry cue".into(), position_ms: 1500 }],
    });
    f.post_ok(&format!("inputs/{playlist}/trim"), &entry_trim)
        .await;
    f.post_ok(
        &format!("inputs/{playlist}/cue"),
        &json!({"cue": entry_cue}),
    )
    .await;
    let list_state = f.input_json(playlist).await;
    assert_eq!(list_state["source"]["items"][0]["mark_in_ms"], 300);
    assert_eq!(list_state["source"]["items"][0]["mark_out_ms"], 4000);
    assert_eq!(list_state["playback"]["position_ms"], 1500);

    assert_trim_route_rejections(&f, clip).await;
    f.stop().await;
}

async fn assert_trim_route_rejections(f: &Fixture, clip: InputId) {
    assert_eq!(
        f.post(&format!("inputs/{clip}/cue"), &json!({"cue": CueId::new()}))
            .await
            .status(),
        422
    );
    assert_eq!(
        f.post(&format!("inputs/{clip}/trim"), &json!({"unknown": 1}))
            .await
            .status(),
        400
    );
    assert_eq!(
        f.post(
            &format!("inputs/{}/trim", f.program),
            &json!({"mark_in_ms": 100})
        )
        .await
        .status(),
        422
    );
    let unauth = http(
        f.server.http_addr,
        "POST",
        &format!("{PREFIX}/inputs/{clip}/trim"),
        "Content-Type: application/json\r\n",
        "{}",
    )
    .await;
    assert_eq!(unauth.status(), 401);
}

#[tokio::test]
async fn rundown_routes_cover_crud_and_operator_actions() {
    let f = Fixture::start(Duration::from_secs(60), None).await;
    let cam = f.add_input("Camera 2", InputSourceConfig::Blank).await;

    let initial = f.get("rundown").await;
    assert_eq!(initial.status(), 200);
    assert_eq!(initial.header(VERSION_HEADER), Some("1"));
    assert_eq!(initial.header("cache-control"), Some("no-store"));
    assert_eq!(initial.json()["status"], "idle");

    let cue1 = timed_cue(
        "Open Cam 2",
        5_000,
        RundownCueAction::SwitchProgram {
            input_id: cam,
            playlist_index: None,
            cue_point_id: None,
            overlay_action: None,
        },
    );
    let cue2 = timed_cue("Host Talk", 3_000, RundownCueAction::SegmentMarker);
    let cue3 = timed_cue("Wrap", 2_000, RundownCueAction::SegmentMarker);

    f.post_ok("rundown/cues", &json!({"cue": cue1})).await;
    f.post_ok("rundown/cues", &json!({"cue": cue2})).await;
    f.post_ok("rundown/cues", &json!({"cue": cue3, "insert_at": 1}))
        .await;
    f.post_ok(
        "rundown/reorder",
        &json!({"cue_id": cue3.id, "new_index": 2}),
    )
    .await;

    let mut updated_cue2 = cue2.clone();
    updated_cue2.title = "Host Q&A".into();
    updated_cue2.planned_duration_ms = 4_000;
    f.post_ok(&format!("rundown/cues/{}", cue2.id), &json!(updated_cue2))
        .await;
    let mismatch = f
        .post(&format!("rundown/cues/{}", cue1.id), &json!(updated_cue2))
        .await;
    assert_eq!(mismatch.status(), 400);
    assert_eq!(mismatch.json()["error"]["field"], "id");

    let snap = f.get("rundown").await.json();
    assert_eq!(snap["show_planned_total_ms"], 11_000);
    assert_eq!(snap["definition"]["cues"][0]["id"], json!(cue1.id));
    assert_eq!(snap["definition"]["cues"][1]["title"], "Host Q&A");
    assert_eq!(snap["definition"]["cues"][2]["id"], json!(cue3.id));

    f.post_ok("rundown/go", &json!({})).await;
    let state = f.get("state").await.json();
    assert_eq!(state["mixes"][0]["program"], json!(cam));
    assert_eq!(state["rundown"]["status"], "running");
    assert_eq!(state["rundown"]["active_cue_id"], json!(cue1.id));
    assert_eq!(state["rundown"]["next_cue_id"], json!(cue2.id));

    f.post_ok("rundown/hold", &json!({})).await;
    assert_eq!(f.get("rundown").await.json()["status"], "held");
    f.post_ok("rundown/hold", &json!({"enabled": false})).await;
    assert_eq!(f.get("rundown").await.json()["status"], "running");

    f.post_ok("rundown/auto-advance", &json!({"enabled": true}))
        .await;
    assert_eq!(
        f.get("rundown").await.json()["definition"]["auto_advance_enabled"],
        true
    );
    f.post_ok("rundown/auto-advance", &json!({})).await;
    assert_eq!(
        f.get("rundown").await.json()["definition"]["auto_advance_enabled"],
        false
    );

    f.post_ok("rundown/skip", &json!({})).await;
    let after_skip = f.get("rundown").await.json();
    assert_eq!(after_skip["definition"]["cues"][1]["skipped"], true);
    assert_eq!(after_skip["next_cue_id"], json!(cue3.id));
    f.post_ok("rundown/unskip", &json!({"cue_id": cue2.id}))
        .await;
    assert_eq!(f.get("rundown").await.json()["next_cue_id"], json!(cue2.id));

    f.post_ok("rundown/select-next", &json!({"cue_id": cue3.id}))
        .await;
    assert_eq!(f.get("rundown").await.json()["next_cue_id"], json!(cue3.id));
    f.post_ok("rundown/jump-and-go", &json!({"cue_id": cue2.id}))
        .await;
    let jumped = f.get("rundown").await.json();
    assert_eq!(jumped["active_cue_id"], json!(cue2.id));
    assert_eq!(jumped["next_cue_id"], json!(cue3.id));

    assert_eq!(
        f.delete(&format!("rundown/cues/{}", cue3.id))
            .await
            .status(),
        200
    );
    assert!(f.get("rundown").await.json()["next_cue_id"].is_null());

    f.post_ok("rundown/stop", &json!({})).await;
    let stopped = f.get("rundown").await.json();
    assert_eq!(stopped["status"], "idle");
    assert!(stopped["active_cue_id"].is_null());

    assert_eq!(f.post("rundown/unknown", &json!({})).await.status(), 400);
    assert_eq!(f.post("rundown/unskip", &json!({})).await.status(), 400);
    assert_eq!(
        f.post("rundown/reorder", &json!({"cue_id": cue1.id}))
            .await
            .status(),
        400
    );
    f.stop().await;
}

#[tokio::test]
async fn tcp_subscribe_acts_receives_rundown_overtime_on_timer_alone() {
    let f = Fixture::start(Duration::from_millis(10), None).await;
    let cue = timed_cue("Timed", 60, RundownCueAction::SegmentMarker);
    f.post_ok("rundown/cues", &json!({"cue": cue})).await;

    let mut tcp = BufReader::new(TcpStream::connect(f.server.tcp_addr).await.unwrap());
    assert_eq!(read_line(&mut tcp).await, "VERSION OK OpenMix 0.1.0\r\n");
    assert_eq!(
        exchange(&mut tcp, &format!("AUTH {TOKEN}")).await,
        "AUTH OK\r\n"
    );
    assert_eq!(
        exchange(&mut tcp, "ACTS RundownOvertime").await,
        "ACTS OK RundownOvertime 0\r\n"
    );
    assert_eq!(
        exchange(&mut tcp, "SUBSCRIBE ACTS").await,
        "SUBSCRIBE OK ACTS\r\n"
    );

    f.post_ok("rundown/go", &json!({})).await;
    assert_eq!(read_line(&mut tcp).await, "ACTS OK RundownActive 1\r\n");
    // No further commands are sent; the engine timer alone must deliver overtime.
    assert_eq!(read_line(&mut tcp).await, "ACTS OK RundownOvertime 1\r\n");

    let rundown = f.get("rundown").await.json();
    assert!(rundown["cue_remaining_ms"].as_i64().unwrap() < 0);
    assert!(rundown["show_variance_ms"].as_i64().unwrap() > 0);

    f.post_ok("rundown/stop", &json!({})).await;
    assert_eq!(read_line(&mut tcp).await, "ACTS OK RundownActive 0\r\n");
    assert_eq!(read_line(&mut tcp).await, "ACTS OK RundownOvertime 0\r\n");

    drop(tcp);
    f.stop().await;
}

#[tokio::test]
async fn export_without_sandbox_returns_403_even_with_replay_storage() {
    let root = tempdir().unwrap();
    let media_dir = root.path().join("media-secret-dir");
    let replay_dir = root.path().join("replay-secret-dir");
    fs::create_dir_all(&media_dir).unwrap();
    fs::create_dir_all(&replay_dir).unwrap();
    let source = media_dir.join("secret-clip-sentinel.mp4");
    fs::write(&source, b"dummy").unwrap();

    let f = Fixture::start(Duration::from_secs(60), None).await;
    let clip = f.add_video("Clip", source.to_string_lossy()).await;
    let replay_str = replay_dir.to_string_lossy().into_owned();
    f.post_ok("replay/config", &json!({"storage_directory": replay_str}))
        .await;
    assert_eq!(
        f.get("replay").await.json()["config"]["storage_directory"],
        replay_str
    );

    let media_str = media_dir.to_string_lossy().into_owned();
    for destination in [
        json!("relative-export-sentinel.mp4"),
        json!(replay_dir.join("replay-export-sentinel.mp4")),
    ] {
        let reply = f
            .post(
                &format!("inputs/{clip}/export"),
                &json!({"destination": destination, "mode": "stream_copy"}),
            )
            .await;
        assert_eq!(reply.status(), 403, "{}", reply.body);
        assert_eq!(reply.header(VERSION_HEADER), Some("1"));
        assert_eq!(reply.json()["code"], "ForbiddenPath");
        assert_hides_paths(
            &reply.body,
            &[
                &replay_str,
                &media_str,
                "replay-secret-dir",
                "media-secret-dir",
                "secret-clip-sentinel.mp4",
                "relative-export-sentinel.mp4",
                "replay-export-sentinel.mp4",
            ],
        );
    }
    f.stop().await;
}

#[tokio::test]
async fn export_rejects_sandbox_escape_and_copy_fades_and_hides_paths() {
    let root = tempdir().unwrap();
    let media_dir = root.path().join("media-secret-dir");
    let sandbox_dir = root.path().join("sandbox-secret-dir");
    let outside_dir = root.path().join("outside-secret-dir");
    for dir in [&media_dir, &sandbox_dir, &outside_dir] {
        fs::create_dir_all(dir).unwrap();
    }
    let source = media_dir.join("secret-source-sentinel.mp4");
    let in_sandbox_source = sandbox_dir.join("in-sandbox-source-sentinel.mp4");
    fs::write(&source, b"dummy").unwrap();
    fs::write(&in_sandbox_source, b"dummy").unwrap();

    let f = Fixture::start(Duration::from_secs(60), Some(sandbox_dir.clone())).await;
    let clip = f.add_video("Clip", source.to_string_lossy()).await;
    let in_sandbox_clip = f
        .add_video("Sandboxed", in_sandbox_source.to_string_lossy())
        .await;

    let sandbox_str = sandbox_dir.to_string_lossy().into_owned();
    let outside_str = outside_dir.to_string_lossy().into_owned();
    let media_str = media_dir.to_string_lossy().into_owned();
    let secrets = [
        sandbox_str.as_str(),
        outside_str.as_str(),
        media_str.as_str(),
        "sandbox-secret-dir",
        "outside-secret-dir",
        "media-secret-dir",
        "secret-source-sentinel.mp4",
        "in-sandbox-source-sentinel.mp4",
        "escape-sentinel.mp4",
        "outside-sentinel.mp4",
        "recovery-sentinel.mp4",
    ];

    for (target, dest) in [
        (clip, json!("../escape-sentinel.mp4")),
        (clip, json!(outside_dir.join("outside-sentinel.mp4"))),
        (clip, json!(".openmix-recovery-v1/recovery-sentinel.mp4")),
        (in_sandbox_clip, json!("in-sandbox-source-sentinel.mp4")),
    ] {
        let reply = f
            .post(
                &format!("inputs/{target}/export"),
                &json!({"destination": dest, "mode": "stream_copy"}),
            )
            .await;
        assert_eq!(reply.status(), 403, "{dest}: {}", reply.body);
        assert_eq!(reply.json()["code"], "ForbiddenPath");
        assert_hides_paths(&reply.body, &secrets);
    }

    for (name, fades) in [
        ("fade-copy.mp4", json!({"fade_in_ms": 200})),
        ("crossfade-copy.mp4", json!({"splice_crossfade_ms": 100})),
    ] {
        let reply = f
            .post(
                &format!("inputs/{clip}/export"),
                &json!({"destination": name, "mode": "stream_copy", "fades": fades}),
            )
            .await;
        assert_eq!(reply.status(), 400, "{name}: {}", reply.body);
        assert_eq!(reply.json()["code"], "InvalidParameter");
        assert_eq!(reply.json()["error"]["field"], "fades");
        assert!(!sandbox_dir.join(name).exists());
    }
    f.stop().await;
}

#[tokio::test]
async fn media_job_errors_and_failed_analysis_hide_filesystem_paths() {
    let root = tempdir().unwrap();
    let media_dir = root.path().join("media-secret-dir");
    let sandbox_dir = root.path().join("sandbox-secret-dir");
    fs::create_dir_all(&media_dir).unwrap();
    fs::create_dir_all(&sandbox_dir).unwrap();
    let source = media_dir.join("secret-source-sentinel.mp4");
    let existing = sandbox_dir.join("existing-dest-sentinel.mp4");
    let missing = media_dir.join("missing-source-sentinel.mp4");
    fs::write(&source, b"dummy").unwrap();
    fs::write(&existing, b"already-here").unwrap();

    let f = Fixture::start(Duration::from_secs(60), Some(sandbox_dir.clone())).await;
    let clip = f.add_video("Clip", source.to_string_lossy()).await;
    let missing_clip = f.add_video("Missing", missing.to_string_lossy()).await;
    let playlist = f
        .add_input(
            "Slides",
            InputSourceConfig::Playlist {
                items: vec![PlaylistEntry::new(
                    media_dir.join("slide.png").to_string_lossy().into_owned(),
                    "Slide",
                    5_000,
                )],
                shuffle: false,
            },
        )
        .await;

    let media_str = media_dir.to_string_lossy().into_owned();
    let sandbox_str = sandbox_dir.to_string_lossy().into_owned();
    let secrets = [
        media_str.as_str(),
        sandbox_str.as_str(),
        "media-secret-dir",
        "sandbox-secret-dir",
        "secret-source-sentinel.mp4",
        "existing-dest-sentinel.mp4",
        "missing-source-sentinel.mp4",
    ];

    let exists = f
        .post(
            &format!("inputs/{clip}/export"),
            &json!({"destination": "existing-dest-sentinel.mp4", "mode": "stream_copy"}),
        )
        .await;
    assert_eq!(exists.status(), 400, "{}", exists.body);
    assert_eq!(exists.json()["error"]["field"], "destination");
    assert_hides_paths(&exists.body, &secrets);

    let unreadable = f
        .post(
            &format!("inputs/{missing_clip}/export"),
            &json!({"destination": "fresh.mp4", "mode": "stream_copy"}),
        )
        .await;
    assert_eq!(unreadable.status(), 400, "{}", unreadable.body);
    assert_eq!(unreadable.json()["error"]["field"], "input");
    assert_hides_paths(&unreadable.body, &secrets);

    let still_analyze = f
        .post(&format!("inputs/{playlist}/analyze"), &json!({"entry": 0}))
        .await;
    assert_eq!(still_analyze.status(), 400);
    assert_eq!(still_analyze.json()["error"]["field"], "entry");

    let accepted = f
        .post(&format!("inputs/{missing_clip}/analyze"), &json!({}))
        .await;
    assert_eq!(accepted.status(), 202, "{}", accepted.body);
    let accepted_json = accepted.json();
    let id = accepted_json["id"].as_u64().unwrap();
    let status_url = accepted_json["status_url"].as_str().unwrap();
    assert_eq!(status_url, format!("/api/v1/media-jobs/analysis/{id}"));
    let status_resource = status_url.strip_prefix("/api/v1/").unwrap();

    let (status_body, status_json) = timeout(DEADLINE, async {
        loop {
            let reply = f.get(status_resource).await;
            assert_eq!(reply.status(), 200);
            assert_eq!(reply.header(VERSION_HEADER), Some("1"));
            let json = reply.json();
            if json["state"] != "running" {
                break (reply.body, json);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(status_json, json!({"id": id, "state": "failed"}));
    assert_hides_paths(&status_body, &secrets);

    assert_eq!(f.delete(status_resource).await.status(), 400);
    assert_eq!(f.get("media-jobs/unknown/999").await.status(), 400);
    f.stop().await;
}
