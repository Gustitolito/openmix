use super::*;
use crate::VideoError;
use futures_util::SinkExt;
use openmix_core::{
    CoreCommand as C, DataBindingTargetKind, DataSourcePreset, InputId, InputSourceConfig,
    StudioEngine,
};
use parking_lot::Mutex;
use serde_json::json;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_tungstenite::{accept_async, tungstenite::Message};

#[test]
fn selectors_and_primitive_formats() {
    let data = json!([{"headline":"First"}, {"headline":"Last", "home":{"score":3}, "teams":[{"name":"ABC"}], "on":true, "n":null}]);
    for (selector, expected) in [
        ("headline", "Last"),
        ("$.home.score", "3"),
        ("$home.score", "3"),
        ("$.teams[0].name", "ABC"),
        ("teams.0.name", "ABC"),
        ("0.headline", "First"),
        ("$[0].headline", "First"),
        ("on", "true"),
        ("n", ""),
    ] {
        assert_eq!(
            extract_json_value(&data, 1, selector).as_deref(),
            Some(expected),
            "{selector}"
        );
    }
    assert_eq!(
        extract_json_value(&json!([2.5]), 0, "$").as_deref(),
        Some("2.5")
    );
    for selector in [
        "teams[",
        "teams[0]suffix",
        "teams..0",
        "home.unknown",
        "$[3]",
        "",
    ] {
        assert_eq!(extract_json_value(&data, 1, selector), None, "{selector}");
    }
    assert_eq!(extract_json_value(&data, 3, "headline"), None);
    assert_eq!(Payload::Json(data).preview(1)["teams[0].name"], "ABC");
}

#[test]
fn csv_numeric_headers_take_precedence_over_column_indices() {
    let table = parse_csv("2025,0,name\n42,7,team", ',', true);
    assert_eq!(table.value(0, "2025"), Some("42"));
    assert_eq!(table.value(0, "0"), Some("7"));
    assert_eq!(table.value(0, "2"), Some("team"));
}

#[test]
fn csv_quotes_columns_counts_and_preview() {
    let table = parse_csv(
        "Name;name;Notes\r\n\"A;B\";C;\"said \"\"Hi\"\"\r\nagain\"\r\nD;E;\n",
        ';',
        true,
    );
    assert_eq!(table.row_count(), 2);
    assert_eq!(table.value(0, "NAME"), Some("A;B"));
    assert_eq!(table.value(0, "name"), Some("C"));
    assert_eq!(table.value(0, "2"), Some("said \"Hi\"\r\nagain"));
    assert_eq!(table.value(1, "Notes"), Some(""));
    assert_eq!(table.value(2, "Name"), None);
    assert_eq!(table.preview_fields(1)["Name"], "D");
    assert_eq!(parse_csv("", ',', false).row_count(), 0);
    assert_eq!(parse_csv("only,header", ',', true).row_count(), 0);
    let table = parse_csv("one\t\"2\"\n\nthree\t", '\t', false);
    assert_eq!(table.row_count(), 3);
    assert_eq!(table.value(0, "1"), Some("2"));
    assert_eq!(table.value(1, "0"), Some(""));
    assert_eq!(table.preview_fields(2)["1"], "");
    let row = vec!["🍓".repeat(300); 70].join(",");
    let preview = parse_csv(&row, ',', false).preview_fields(0);
    assert_eq!(preview.len(), 64);
    assert_eq!(preview["0"], "🍓".repeat(256));
}

fn binding(id: DataSourceId, input_id: InputId) -> DataFieldBinding {
    DataFieldBinding {
        source_id: id,
        input_id,
        target_kind: DataBindingTargetKind::Text,
        field_name: "headline".into(),
        selector: "name".into(),
        fallback: "waiting".into(),
        format_template: String::new(),
    }
}

#[test]
fn formats_and_color_channels() {
    let mut b = binding(DataSourceId::new(), InputId::new());
    assert_eq!(parse::formatted(&b, Some("4".into())), "4");
    b.format_template = "{value} / {value}".into();
    assert_eq!(parse::formatted(&b, Some("4".into())), "4 / 4");
    b.format_template = "{value}".repeat(1024);
    assert_eq!(parse::formatted(&b, Some("x".repeat(8192))), "waiting");
    assert_eq!(parse::formatted(&b, None), "waiting");
    assert_eq!(parse::formatted(&b, Some(String::new())), "waiting");
    assert_eq!(parse::color("#aAbbCC"), Some([170, 187, 204, 255]));
    assert_eq!(parse::color("#aAbBcC01"), Some([170, 187, 204, 1]));
    for invalid in ["#FFF", "ffffff", "#zz0000", "#éff001"] {
        assert_eq!(parse::color(invalid), None);
    }
}

#[test]
fn image_feeds_reject_absolute_paths_and_parent_components() {
    let mut b = binding(DataSourceId::new(), InputId::new());
    b.target_kind = DataBindingTargetKind::Image;
    b.fallback = "safe.png".into();
    for (source, expected) in [
        ("/private/file.png", "safe.png"),
        ("../private.png", "safe.png"),
        ("team/../private.png", "safe.png"),
        ("team/logo.png", "team/logo.png"),
    ] {
        let payload = Payload::Json(json!({"name": source}));
        let update = parse::change(
            Some(&payload),
            0,
            &b,
            &openmix_core::InputDynamicFields::default(),
        );
        assert!(
            matches!(update, Some(openmix_core::DynamicFieldUpdate::Image { path, .. }) if path == expected)
        );
    }
}

#[test]
fn rejects_network_and_device_prefixes() {
    for path in [
        r"\\server\share\data",
        "//server/share/data",
        r"\\.\pipe\data",
        r"\\?\UNC\host\share\data",
        r"\\?\GLOBALROOT\Device\data",
    ] {
        assert!(worker::local_path(path).is_err(), "{path}");
    }
    assert!(worker::local_path("scores.json").is_ok());
}

#[test]
fn parses_utf8_bom_json_payloads() {
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(br#"{"home":{"score":3}}"#);
    let Payload::Json(value) = worker::json(&bytes).expect("UTF-8 BOM JSON should parse") else {
        panic!("expected JSON payload");
    };
    assert_eq!(
        extract_json_value(&value, 0, "home.score").as_deref(),
        Some("3")
    );
}

#[derive(Debug)]
struct Studio {
    engine: Mutex<StudioEngine>,
    store: StudioStore,
    id: DataSourceId,
    input: InputId,
    reports: AtomicUsize,
    batches: AtomicUsize,
}

impl CoreCommandSender for Studio {
    fn try_send_core(&self, cmd: C) -> Result<(), VideoError> {
        if matches!(cmd, C::ReportDataSourceStatus { .. }) {
            self.reports.fetch_add(1, Ordering::Relaxed);
        }
        if matches!(cmd, C::ApplyDynamicFieldBatch { .. }) {
            self.batches.fetch_add(1, Ordering::Relaxed);
        }
        let mut engine = self.engine.lock();
        engine.apply(cmd).unwrap();
        self.store.publish_snapshot(Arc::new(engine.snapshot()));
        Ok(())
    }
}

struct Live {
    studio: Arc<Studio>,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl Live {
    fn start(kind: DataSourceKind) -> Self {
        let engine = StudioEngine::new(openmix_core::ProductionSettings::default());
        let input = InputId::new();
        let id = DataSourceId::new();
        let studio = Arc::new(Studio {
            store: StudioStore::new(engine.snapshot()),
            engine: Mutex::new(engine),
            id,
            input,
            reports: AtomicUsize::default(),
            batches: AtomicUsize::default(),
        });
        for command in [
            C::AddInput {
                id: Some(input),
                title: "Title".into(),
                source: InputSourceConfig::Title {
                    template_path: "builtin://lower-third-clean".into(),
                },
                short_title: None,
                category: openmix_core::InputCategory::None,
                insert_at: None,
                auto_assign_bus: true,
            },
            C::UpsertDataSource {
                source: DataSourcePreset {
                    kind,
                    id,
                    name: "Live".into(),
                    enabled: true,
                    selected_row: 0,
                },
            },
            C::UpsertDataBinding {
                binding: binding(id, input),
            },
        ] {
            studio.try_send_core(command).unwrap();
        }
        let stop = CancellationToken::new();
        let task = DataSourceManager::spawn(studio.store.clone(), studio.clone(), stop.clone());
        Self { studio, stop, task }
    }

    async fn wait(&self, predicate: impl Fn(&StudioSnapshot) -> bool) {
        time::timeout(Duration::from_secs(5), async {
            while !predicate(&self.studio.store.load_snapshot()) {
                time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    async fn headline(&self, value: &str) {
        self.wait(|s| {
            s.inputs[0]
                .dynamic_fields
                .text
                .get("headline")
                .is_some_and(|v| v == value)
        })
        .await;
    }

    async fn finish(self) {
        self.stop.cancel();
        time::timeout(Duration::from_secs(1), self.task)
            .await
            .unwrap()
            .unwrap();
    }
}

struct File(PathBuf);
impl File {
    fn new(text: &str) -> Self {
        let path = std::env::temp_dir().join(format!("openmix-{}.data", DataSourceId::new()));
        fs::write(&path, text).unwrap();
        Self(path)
    }
    fn path(&self) -> String {
        self.0.to_str().unwrap().into()
    }
}
impl Drop for File {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn json_file_changes_rebinds_deduplicates_and_enforces_limit() {
    let file = File::new(r#"{"name":"First"}"#);
    let live = Live::start(DataSourceKind::JsonFile {
        path: file.path(),
        poll_interval_ms: 100,
    });
    live.headline("First").await;
    fs::write(&file.0, r##"{"name":"Second","accent":"#00aa11"}"##).unwrap();
    live.headline("Second").await;
    let s = &live.studio;
    let mut color = binding(s.id, s.input);
    color.field_name = "accent".into();
    color.selector = "accent".into();
    color.target_kind = DataBindingTargetKind::Color;
    s.try_send_core(C::UpsertDataBinding { binding: color })
        .unwrap();
    live.wait(|s| s.inputs[0].dynamic_fields.color.get("accent") == Some(&[0, 170, 17, 255]))
        .await;
    let before = (
        s.reports.load(Ordering::Relaxed),
        s.batches.load(Ordering::Relaxed),
    );
    s.try_send_core(C::RequestDataSourceRefresh { id: s.id })
        .unwrap();
    time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        before,
        (
            s.reports.load(Ordering::Relaxed),
            s.batches.load(Ordering::Relaxed)
        )
    );
    fs::write(&file.0, vec![b' '; 4 * 1024 * 1024 + 1]).unwrap();
    live.wait(|s| matches!(&s.data_sources[0].health, DataSourceHealth::Error(msg) if msg.contains("4 MiB"))).await;
    live.finish().await;
}

#[tokio::test]
async fn csv_row_and_refresh_bypass_long_poll_interval() {
    let file = File::new("Name|x\nFirst|1\nSecond|2");
    let live = Live::start(DataSourceKind::CsvFile {
        path: file.path(),
        poll_interval_ms: 60_000,
        delimiter: '|',
        has_header: true,
    });
    live.headline("First").await;
    let s = &live.studio;
    assert_eq!(s.store.load_snapshot().data_sources[0].row_count, 2);
    s.try_send_core(C::StepDataSourceRow { id: s.id, delta: 1 })
        .unwrap();
    live.headline("Second").await;
    fs::write(&file.0, "Name|x\nFirst|1\nThird|3").unwrap();
    s.try_send_core(C::RequestDataSourceRefresh { id: s.id })
        .unwrap();
    live.headline("Third").await;
    let mut source = DataSourcePreset::from(&s.store.load_snapshot().data_sources[0]);
    source.enabled = false;
    s.try_send_core(C::UpsertDataSource {
        source: source.clone(),
    })
    .unwrap();
    time::sleep(Duration::from_millis(100)).await;
    fs::write(&file.0, "Name|x\nFirst|1\nFourth|4").unwrap();
    s.try_send_core(C::RequestDataSourceRefresh { id: s.id })
        .unwrap();
    time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        s.store.load_snapshot().data_sources[0].health,
        DataSourceHealth::Idle
    );
    assert_eq!(
        s.store.load_snapshot().inputs[0].dynamic_fields.text["headline"],
        "Third"
    );
    source.enabled = true;
    s.try_send_core(C::UpsertDataSource { source }).unwrap();
    live.headline("Fourth").await;
    live.finish().await;
}

#[tokio::test]
async fn http_headers_and_streamed_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/?token=private-query",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        for payload in [
            br#"{"name":"Online"}"#.to_vec(),
            vec![b' '; 2 * 1024 * 1024 + 1],
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            assert!(
                String::from_utf8(request)
                    .unwrap()
                    .to_ascii_lowercase()
                    .contains("x-api-key: private-header\r\n")
            );
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            socket.write_all(&payload).await.unwrap();
        }
    });
    let live = Live::start(DataSourceKind::HttpJson {
        url,
        poll_interval_ms: 60_000,
        headers: BTreeMap::from([("X-Api-Key".into(), "private-header".into())]),
    });
    live.headline("Online").await;
    live.studio
        .try_send_core(C::RequestDataSourceRefresh { id: live.studio.id })
        .unwrap();
    live.wait(|s| matches!(&s.data_sources[0].health, DataSourceHealth::Error(msg) if msg.contains("2 MiB") && !msg.contains("private"))).await;
    server.await.unwrap();
    live.finish().await;
}

#[tokio::test]
async fn websocket_live_frames_and_cached_row_change() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let live = Live::start(DataSourceKind::WebSocketJson {
        url: format!("ws://{}/", listener.local_addr().unwrap()),
    });
    let mut socket = time::timeout(Duration::from_secs(5), async {
        let (stream, _) = listener.accept().await.unwrap();
        accept_async(stream).await.unwrap()
    })
    .await
    .unwrap();
    socket
        .send(Message::text(r#"{"name":"First"}"#))
        .await
        .unwrap();
    live.headline("First").await;
    socket
        .send(Message::text(r#"[{"name":"Second"},{"name":"Third"}]"#))
        .await
        .unwrap();
    live.headline("Second").await;
    live.studio
        .try_send_core(C::SetDataSourceRow {
            id: live.studio.id,
            row: 1,
        })
        .unwrap();
    live.headline("Third").await;
    live.finish().await;
}
