#[path = "support/http.rs"]
#[allow(dead_code)]
mod http_support;

use std::{sync::Arc, time::Duration};

use http_support::http;
use openmix_api::{
    ApiAuthConfig, ApiConfig, ApiDispatcher, ApiServer, AuthMode, TestEngineActor,
    shortcuts::{OscArg, ShortcutEngine, UdpOscBackend, encode_osc_message},
};
use openmix_core::{
    CoreCommand, InputCategory, InputId, InputSourceConfig, MacroDefinition, MacroStep,
    MacroStepKind, MidiOscSettings, MixId, PersistedActivatorKind, PersistedActivatorRule,
    PersistedActivatorTarget, PersistedShortcutAction, PersistedShortcutRule,
    PersistedTriggerSource, ProductionSettings, StudioEngine,
};
use serde_json::json;
use tokio::{net::UdpSocket, time};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

fn step_fn(
    function: &str,
    target: Option<openmix_core::InputTarget>,
    value: &str,
    continue_on_error: bool,
) -> MacroStep {
    MacroStep {
        enabled: true,
        label: function.into(),
        continue_on_error,
        kind: MacroStepKind::Function {
            function: function.into(),
            target,
            value: value.into(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
        },
    }
}

fn step_wait(duration_ms: u32) -> MacroStep {
    MacroStep {
        enabled: true,
        label: "wait".into(),
        continue_on_error: false,
        kind: MacroStepKind::Wait { duration_ms },
    }
}

async fn setup_studio_with_osc() -> (
    openmix_api::ApiServerHandle,
    Arc<openmix_api::EngineCommandSink>,
    CancellationToken,
    InputId,
    InputId,
) {
    let mut engine = StudioEngine::new(ProductionSettings::default());
    let cam1 = InputId::new();
    let cam2 = InputId::new();
    for (id, title) in [(cam1, "Cam 1"), (cam2, "Cam 2")] {
        engine
            .apply(CoreCommand::AddInput {
                id: Some(id),
                title: title.into(),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::Blank,
                insert_at: None,
                auto_assign_bus: true,
            })
            .unwrap();
    }
    let shutdown = CancellationToken::new();
    let (sink, _actor) =
        TestEngineActor::spawn_with_cadence(engine, shutdown.clone(), Duration::from_secs(60), 256);
    let sink_arc = Arc::new(sink);
    let config = ApiConfig {
        http_bind: "127.0.0.1:0".parse().unwrap(),
        tcp_bind: "127.0.0.1:0".parse().unwrap(),
        auth: ApiAuthConfig {
            mode: AuthMode::None,
            allow_unauthenticated_health: true,
        },
        ..ApiConfig::default()
    };
    let osc = Arc::new(UdpOscBackend::new(
        tokio::runtime::Handle::current(),
        shutdown.child_token(),
    ));
    let shortcuts = ShortcutEngine::new(
        ApiDispatcher::new(sink_arc.clone(), &config, shutdown.child_token()),
        &shutdown,
    )
    .with_backends(None, Some(osc));
    let server = ApiServer::serve(
        config,
        sink_arc.clone(),
        Some(shortcuts),
        shutdown.child_token(),
    )
    .await
    .unwrap();
    (server, sink_arc, shutdown, cam1, cam2)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn macros_execute_cancel_continue_and_reject_recursion() {
    let (server, _sink, shutdown, _cam1, cam2) = setup_studio_with_osc().await;
    let addr = server.http_addr;
    let sc = server.shortcuts().clone();

    // 1. Ordered execution: SetPreview cam2 -> Wait 60ms -> Cut
    let run_id = Uuid::new_v4();
    let body = json!({
        "id": run_id,
        "name": "Cut Cam 2",
        "steps": [
            step_fn("PreviewInput", Some(openmix_core::InputTarget::Id(cam2)), "", false),
            step_wait(60),
            step_fn("Cut", None, "", false),
        ]
    });
    let res = http(
        addr,
        "POST",
        "/api/v1/macros",
        "Content-Type: application/json\r\n",
        &body.to_string(),
    )
    .await;
    assert_eq!(res.status(), 200);
    let run = http(
        addr,
        "POST",
        &format!("/api/v1/macros/{run_id}/run"),
        "",
        "",
    )
    .await;
    assert_eq!(run.status(), 200);
    time::sleep(Duration::from_millis(200)).await;
    let state = http(addr, "GET", "/api/v1/state", "", "").await.json();
    assert_eq!(state["mixes"][0]["program"], cam2.to_string());

    // 2. Cancellation via StopMacro
    let slow_id = Uuid::new_v4();
    let slow = json!({
        "id": slow_id,
        "name": "Slow",
        "steps": [step_wait(5000)]
    });
    assert_eq!(
        http(
            addr,
            "POST",
            "/api/v1/macros",
            "Content-Type: application/json\r\n",
            &slow.to_string()
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{slow_id}/run"),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    assert!(
        sc.macro_runtime_status()
            .running_macro_ids
            .contains(&slow_id)
    );
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{slow_id}/stop"),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    time::sleep(Duration::from_millis(40)).await;
    assert!(
        !sc.macro_runtime_status()
            .running_macro_ids
            .contains(&slow_id)
    );

    // 3. Direct recursion A -> A fails without panicking or hanging
    let rec_id = Uuid::new_v4();
    let rec = json!({
        "id": rec_id,
        "name": "Self Loop",
        "steps": [step_fn("RunMacro", None, &rec_id.to_string(), false)]
    });
    assert_eq!(
        http(
            addr,
            "POST",
            "/api/v1/macros",
            "Content-Type: application/json\r\n",
            &rec.to_string()
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{rec_id}/run"),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    time::sleep(Duration::from_millis(80)).await;
    let outcome = sc.macro_runtime_status().last_completed.unwrap();
    assert!(!outcome.success);
    assert!(outcome.error.unwrap_or_default().contains("recursive"));

    // 4. continue_on_error = true reaches the next step
    let err_ok_id = Uuid::new_v4();
    let err_ok = json!({
        "id": err_ok_id,
        "name": "Continue Err",
        "steps": [
            step_fn("NoSuchFunctionXYZ", None, "", true),
            step_wait(10),
        ]
    });
    assert_eq!(
        http(
            addr,
            "POST",
            "/api/v1/macros",
            "Content-Type: application/json\r\n",
            &err_ok.to_string()
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{err_ok_id}/run"),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    time::sleep(Duration::from_millis(100)).await;
    let outcome = sc.macro_runtime_status().last_completed.unwrap();
    assert_eq!(outcome.macro_id, err_ok_id);
    assert!(outcome.success);
    assert_eq!(outcome.steps_executed, 2);

    shutdown.cancel();
    server.wait().await.unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn live_osc_udp_triggers_macro_emits_tally_and_survives_reconfigure() {
    let (server, _sink, shutdown, _cam1, cam2) = setup_studio_with_osc().await;
    let addr = server.http_addr;

    // Bind a local tally receiver socket
    let tally_rx = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let tally_addr = tally_rx.local_addr().unwrap();

    // Configure OSC listener on ephemeral port
    let osc_cfg = MidiOscSettings {
        osc_enabled: true,
        osc_listen_host: "127.0.0.1".into(),
        osc_listen_port: 0,
        allow_remote_osc: false,
        midi_enabled: false,
        midi_input_device: None,
        midi_output_device: None,
    };
    let resp = http(
        addr,
        "POST",
        "/api/v1/automation/midi-osc",
        "Content-Type: application/json\r\n",
        &serde_json::to_string(&osc_cfg).unwrap(),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let bound1: std::net::SocketAddr = resp.json()["osc_bound_addr"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    // Create macro that cuts to cam2
    let macro_id = Uuid::new_v4();
    let macro_def = MacroDefinition {
        id: macro_id,
        name: "OSC Go Cam2".into(),
        description: String::new(),
        category: InputCategory::Green,
        allow_concurrent: false,
        steps: vec![step_fn(
            "CutDirect",
            Some(openmix_core::InputTarget::Id(cam2)),
            "",
            false,
        )],
    };
    assert_eq!(
        http(
            addr,
            "POST",
            "/api/v1/macros",
            "Content-Type: application/json\r\n",
            &serde_json::to_string(&macro_def).unwrap()
        )
        .await
        .status(),
        200
    );

    // Register OSC shortcut -> RunMacro (immediately synced!)
    let sc_rule = PersistedShortcutRule {
        id: Uuid::new_v4(),
        title: "OSC Trigger".into(),
        enabled: true,
        trigger: PersistedTriggerSource::Osc {
            address: "/openmix/go".into(),
        },
        action: PersistedShortcutAction {
            function: "RunMacro".into(),
            target: None,
            value: macro_id.to_string(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
            delay_ms: 0,
        },
    };
    assert_eq!(
        http(
            addr,
            "POST",
            "/api/v1/shortcuts",
            "Content-Type: application/json\r\n",
            &serde_json::to_string(&sc_rule).unwrap()
        )
        .await
        .status(),
        200
    );
    // Verify GET /api/v1/shortcuts immediately observes it (single source of truth)
    let listed = http(addr, "GET", "/api/v1/shortcuts", "", "").await.json();
    assert_eq!(listed.as_array().unwrap().len(), 1);

    // Register outbound OSC activator for cam2 Program tally
    let act = PersistedActivatorRule {
        id: Uuid::new_v4(),
        kind: PersistedActivatorKind::InputProgram,
        input: Some(cam2),
        target: PersistedActivatorTarget::OscOut {
            target_addr: tally_addr.to_string(),
            address: "/tally/cam2".into(),
        },
    };
    assert_eq!(
        http(
            addr,
            "POST",
            "/api/v1/activators",
            "Content-Type: application/json\r\n",
            &serde_json::to_string(&act).unwrap()
        )
        .await
        .status(),
        200
    );

    // Reconfigure OSC listener to a new ephemeral port to verify persistent inbound sender invariant!
    let mut osc_cfg2 = osc_cfg;
    osc_cfg2.osc_listen_port = 0;
    let resp2 = http(
        addr,
        "POST",
        "/api/v1/automation/midi-osc",
        "Content-Type: application/json\r\n",
        &serde_json::to_string(&osc_cfg2).unwrap(),
    )
    .await;
    assert_eq!(resp2.status(), 200);
    let bound2: std::net::SocketAddr = resp2.json()["osc_bound_addr"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(bound1.ip(), bound2.ip());

    // Send OSC trigger packet to the rebound port
    let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let pkt = encode_osc_message("/openmix/go", &[OscArg::Float(1.0)]).unwrap();
    sender.send_to(&pkt, bound2).await.unwrap();

    // Receive outbound OSC tally packet back over UDP (skipping the initial 0.0 registration packet)
    let mut buf = [0_u8; 256];
    let mut saw_on = false;
    let deadline = time::Instant::now() + Duration::from_secs(2);
    while time::Instant::now() < deadline {
        let (len, _) = time::timeout_at(deadline, tally_rx.recv_from(&mut buf))
            .await
            .expect("timed out waiting for OSC tally 1.0 packet")
            .unwrap();
        let decoded = openmix_api::shortcuts::decode_osc_packet(&buf[..len]).unwrap();
        assert_eq!(decoded[0].address, "/tally/cam2");
        if decoded[0].args == vec![OscArg::Float(1.0)] {
            saw_on = true;
            break;
        }
    }
    assert!(saw_on, "never received OSC tally Float(1.0)");

    // Confirm OSC Learn captured last_osc
    let status = http(addr, "GET", "/api/v1/automation/midi-osc", "", "")
        .await
        .json();
    assert_eq!(status["last_osc"]["address"], "/openmix/go");

    shutdown.cancel();
    server.wait().await.unwrap();
}
