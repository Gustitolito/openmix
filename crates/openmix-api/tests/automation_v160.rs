#[path = "support/http.rs"]
#[allow(dead_code)]
mod http_support;

use std::{sync::Arc, time::Duration};

use http_support::http;
use openmix_api::{
    ApiAuthConfig, ApiConfig, ApiDispatcher, ApiServer, AuthMode, CommandSink, TestEngineActor,
    shortcuts::{MidiBackend, OscArg, ShortcutEngine, UdpOscBackend, encode_osc_message},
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

    // Confirm OSC Learn captured last_osc with monotonic seq
    let status = http(addr, "GET", "/api/v1/automation/midi-osc", "", "")
        .await
        .json();
    assert_eq!(status["last_osc"]["address"], "/openmix/go");
    assert!(status["last_osc"]["seq"].as_u64().unwrap() >= 1);

    shutdown.cancel();
    server.wait().await.unwrap();
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises recursion, depth, cap, superseding, delete, and internal stop/clear"
)]
async fn macros_enforce_recursion_depth_concurrency_cap_superseding_and_delete_stop() {
    let (server, _sink, shutdown, _cam1, _cam2) = setup_studio_with_osc().await;
    let addr = server.http_addr;
    let sc = server.shortcuts().clone();

    let post_macro = |def: MacroDefinition| async move {
        let res = http(
            addr,
            "POST",
            "/api/v1/macros",
            "Content-Type: application/json\r\n",
            &serde_json::to_string(&def).unwrap(),
        )
        .await;
        assert_eq!(res.status(), 200);
    };

    // 1. Indirect recursion A -> B -> A
    let id_a = Uuid::new_v4();
    let id_b = Uuid::new_v4();
    post_macro(MacroDefinition {
        id: id_a,
        name: "A".into(),
        description: String::new(),
        category: InputCategory::None,
        allow_concurrent: false,
        steps: vec![step_fn("RunMacro", None, &id_b.to_string(), false)],
    })
    .await;
    post_macro(MacroDefinition {
        id: id_b,
        name: "B".into(),
        description: String::new(),
        category: InputCategory::None,
        allow_concurrent: false,
        steps: vec![step_fn("RunMacro", None, &id_a.to_string(), false)],
    })
    .await;
    assert_eq!(
        http(addr, "POST", &format!("/api/v1/macros/{id_a}/run"), "", "")
            .await
            .status(),
        200
    );
    time::sleep(Duration::from_millis(120)).await;
    let outcome = sc.macro_runtime_status().last_completed.unwrap();
    assert!(!outcome.success);
    assert!(
        outcome.error.unwrap_or_default().contains("recursive"),
        "expected recursive error for A -> B -> A"
    );

    // 2. Depth-5 chain M1 -> M2 -> M3 -> M4 -> M5 -> M6 rejected
    let chain: Vec<Uuid> = (0..6).map(|_| Uuid::new_v4()).collect();
    for (idx, id) in chain.iter().copied().enumerate() {
        let steps = if let Some(next) = chain.get(idx + 1) {
            vec![step_fn("RunMacro", None, &next.to_string(), false)]
        } else {
            vec![step_wait(10)]
        };
        post_macro(MacroDefinition {
            id,
            name: format!("Chain {idx}"),
            description: String::new(),
            category: InputCategory::None,
            allow_concurrent: false,
            steps,
        })
        .await;
    }
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{}/run", chain[0]),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    time::sleep(Duration::from_millis(180)).await;
    let outcome = sc.macro_runtime_status().last_completed.unwrap();
    assert!(!outcome.success);
    assert!(
        outcome.error.unwrap_or_default().contains("depth"),
        "expected depth error for chain length 6"
    );

    // 3. 16-run saturation (17th rejected)
    let sleeper = Uuid::new_v4();
    post_macro(MacroDefinition {
        id: sleeper,
        name: "Sleeper".into(),
        description: String::new(),
        category: InputCategory::None,
        allow_concurrent: true,
        steps: vec![step_wait(5000)],
    })
    .await;
    for _ in 0..16 {
        assert_eq!(
            http(
                addr,
                "POST",
                &format!("/api/v1/macros/{sleeper}/run"),
                "",
                ""
            )
            .await
            .status(),
            200
        );
    }
    let seventeenth = http(
        addr,
        "POST",
        &format!("/api/v1/macros/{sleeper}/run"),
        "",
        "",
    )
    .await;
    assert_ne!(seventeenth.status(), 200);
    assert_eq!(
        http(addr, "POST", "/api/v1/macros/stop-all", "", "")
            .await
            .status(),
        200
    );
    time::sleep(Duration::from_millis(60)).await;
    assert_eq!(sc.macro_runtime_status().active_run_count, 0);

    // 4. allow_concurrent == false supersedes prior run
    let single = Uuid::new_v4();
    post_macro(MacroDefinition {
        id: single,
        name: "Single".into(),
        description: String::new(),
        category: InputCategory::None,
        allow_concurrent: false,
        steps: vec![step_wait(5000)],
    })
    .await;
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{single}/run"),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{single}/run"),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    time::sleep(Duration::from_millis(60)).await;
    assert_eq!(sc.macro_runtime_status().active_run_count, 1);

    // 5. RemoveMacro cancels active run immediately (H6)
    let del = http(addr, "DELETE", &format!("/api/v1/macros/{single}"), "", "").await;
    assert_eq!(del.status(), 204);
    time::sleep(Duration::from_millis(60)).await;
    assert_eq!(sc.macro_runtime_status().active_run_count, 0);

    // 6. StopAllMacros & ClearPendingTriggers from inside a macro (M1)
    let victim = Uuid::new_v4();
    post_macro(MacroDefinition {
        id: victim,
        name: "Victim".into(),
        description: String::new(),
        category: InputCategory::None,
        allow_concurrent: true,
        steps: vec![step_wait(5000)],
    })
    .await;
    let killer = Uuid::new_v4();
    post_macro(MacroDefinition {
        id: killer,
        name: "Killer".into(),
        description: String::new(),
        category: InputCategory::None,
        allow_concurrent: false,
        steps: vec![step_fn("StopAllMacros", None, "", false)],
    })
    .await;
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{victim}/run"),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{killer}/run"),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    time::sleep(Duration::from_millis(120)).await;
    assert_eq!(sc.macro_runtime_status().active_run_count, 0);

    let clearer = Uuid::new_v4();
    post_macro(MacroDefinition {
        id: clearer,
        name: "Clearer".into(),
        description: String::new(),
        category: InputCategory::None,
        allow_concurrent: false,
        steps: vec![step_fn("ClearPendingTriggers", None, "", false)],
    })
    .await;
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{victim}/run"),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{clearer}/run"),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    time::sleep(Duration::from_millis(120)).await;
    assert_eq!(sc.macro_runtime_status().active_run_count, 0);

    shutdown.cancel();
    server.wait().await.unwrap();
}

#[tokio::test]
async fn session_replacement_cancels_sleeping_macros_and_resets_osc() {
    let (server, sink, shutdown, _cam1, _cam2) = setup_studio_with_osc().await;
    let addr = server.http_addr;
    let sc = server.shortcuts().clone();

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
    assert!(resp.json()["osc_bound_addr"].is_string());

    let sleep_id = Uuid::new_v4();
    let macro_def = MacroDefinition {
        id: sleep_id,
        name: "Long Sleep".into(),
        description: String::new(),
        category: InputCategory::None,
        allow_concurrent: false,
        steps: vec![step_wait(5000)],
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
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{sleep_id}/run"),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    assert_eq!(sc.macro_runtime_status().active_run_count, 1);

    // Replace studio session via ResetStudio (H1)
    let _ = sink;
    let reset = http(
        addr,
        "POST",
        "/api/v1/command",
        "Content-Type: application/json\r\n",
        r#"{"kind":"core","command":"ResetStudio"}"#,
    )
    .await;
    assert_eq!(reset.status(), 200);

    // Wait briefly for TriggerCursor refresh to process session replacement
    let deadline = time::Instant::now() + Duration::from_secs(2);
    while time::Instant::now() < deadline {
        if sc.macro_runtime_status().active_run_count == 0 && sc.osc_bound_addr().is_none() {
            break;
        }
        time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(sc.macro_runtime_status().active_run_count, 0);
    assert!(
        sc.osc_bound_addr().is_none(),
        "OSC listener should close on session reset"
    );

    shutdown.cancel();
    server.wait().await.unwrap();
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies distinct OSC ports, real same-port rebind, ephemeral MIDI-only stability, continuous coalescing, discrete non-coalescing, disable, and bind error"
)]
async fn osc_port_change_same_port_rebind_and_continuous_fader() {
    let (server, _sink, shutdown, cam1, _cam2) = setup_studio_with_osc().await;
    let addr = server.http_addr;

    // Hold probe1 while reserving probe2 so the two ports are guaranteed distinct.
    let probe1 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let probe2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port1 = probe1.local_addr().unwrap().port();
    let port2 = probe2.local_addr().unwrap().port();
    assert_ne!(port1, port2);
    drop((probe1, probe2));

    let cfg = |port| MidiOscSettings {
        osc_enabled: true,
        osc_listen_host: "127.0.0.1".into(),
        osc_listen_port: port,
        allow_remote_osc: false,
        midi_enabled: false,
        midi_input_device: None,
        midi_output_device: None,
    };

    // Ephemeral port must stay stable across MIDI-only edits (H3).
    let r_eph1 = http(
        addr,
        "POST",
        "/api/v1/automation/midi-osc",
        "Content-Type: application/json\r\n",
        &serde_json::to_string(&cfg(0)).unwrap(),
    )
    .await;
    assert_eq!(r_eph1.status(), 200);
    let eph_addr1 = r_eph1.json()["osc_bound_addr"].as_str().unwrap().to_owned();
    let mut eph_midi = cfg(0);
    eph_midi.midi_input_device = Some("NonExistentTestDevice".into());
    let r_eph2 = http(
        addr,
        "POST",
        "/api/v1/automation/midi-osc",
        "Content-Type: application/json\r\n",
        &serde_json::to_string(&eph_midi).unwrap(),
    )
    .await;
    assert_eq!(r_eph2.status(), 200);
    assert_eq!(
        r_eph2.json()["osc_bound_addr"].as_str().unwrap(),
        eph_addr1,
        "MIDI-only edit must not replace ephemeral-port OSC listener"
    );

    // Register a continuous fader rule (/fader/cam1 -> SetVolume) and verify
    // receipt both BEFORE and AFTER a real distinct port replacement.
    let fader_rule = PersistedShortcutRule {
        id: Uuid::new_v4(),
        title: "Cam1 Fader".into(),
        enabled: true,
        trigger: PersistedTriggerSource::Osc {
            address: "/fader/cam1".into(),
        },
        action: PersistedShortcutAction {
            function: "SetVolume".into(),
            target: Some(openmix_core::InputTarget::Id(cam1)),
            value: String::new(),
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
            &serde_json::to_string(&fader_rule).unwrap()
        )
        .await
        .status(),
        200
    );

    // Bind port1 and verify receipt BEFORE replacement.
    let r1 = http(
        addr,
        "POST",
        "/api/v1/automation/midi-osc",
        "Content-Type: application/json\r\n",
        &serde_json::to_string(&cfg(port1)).unwrap(),
    )
    .await;
    assert_eq!(r1.status(), 200);
    assert_eq!(r1.json()["osc_bound_addr"], format!("127.0.0.1:{port1}"));
    let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let pkt1 = encode_osc_message("/fader/cam1", &[OscArg::Float(0.25)]).unwrap();
    sender
        .send_to(&pkt1, format!("127.0.0.1:{port1}"))
        .await
        .unwrap();
    let wait_vol = |expected: f64| async move {
        let deadline = time::Instant::now() + Duration::from_secs(2);
        while time::Instant::now() < deadline {
            let state = http(addr, "GET", "/api/v1/state", "", "").await.json();
            let vol = state["inputs"][0]["audio"]["volume"]
                .as_f64()
                .unwrap_or(-1.0);
            if (vol - expected).abs() < 1.0 {
                return true;
            }
            time::sleep(Duration::from_millis(20)).await;
        }
        false
    };
    assert!(wait_vol(25.0).await, "expected cam1 volume ~25 on port1");

    // Real same-port rebind: disable -> re-enable on port1 (must not AddrInUse).
    let mut off1 = cfg(port1);
    off1.osc_enabled = false;
    assert!(
        http(
            addr,
            "POST",
            "/api/v1/automation/midi-osc",
            "Content-Type: application/json\r\n",
            &serde_json::to_string(&off1).unwrap(),
        )
        .await
        .json()["osc_bound_addr"]
            .is_null()
    );
    let r_rebind = http(
        addr,
        "POST",
        "/api/v1/automation/midi-osc",
        "Content-Type: application/json\r\n",
        &serde_json::to_string(&cfg(port1)).unwrap(),
    )
    .await;
    assert_eq!(r_rebind.status(), 200);
    assert_eq!(
        r_rebind.json()["osc_bound_addr"],
        format!("127.0.0.1:{port1}")
    );

    // Move to distinct port2 and flood continuous fader updates (latest value 0.42 wins — H4).
    let r2 = http(
        addr,
        "POST",
        "/api/v1/automation/midi-osc",
        "Content-Type: application/json\r\n",
        &serde_json::to_string(&cfg(port2)).unwrap(),
    )
    .await;
    assert_eq!(r2.status(), 200);
    assert_eq!(r2.json()["osc_bound_addr"], format!("127.0.0.1:{port2}"));
    for i in 1_u8..=20 {
        let v = if i == 20 {
            0.42
        } else {
            f32::from(i).mul_add(0.01, 0.1)
        };
        let pkt = encode_osc_message("/fader/cam1", &[OscArg::Float(v)]).unwrap();
        sender
            .send_to(&pkt, format!("127.0.0.1:{port2}"))
            .await
            .unwrap();
    }
    let spam = encode_osc_message("/unmatched/noise", &[OscArg::Float(0.99)]).unwrap();
    sender
        .send_to(&spam, format!("127.0.0.1:{port2}"))
        .await
        .unwrap();
    assert!(
        wait_vol(42.0).await,
        "expected latest fader value ~42 on port2"
    );

    // Disable OSC and verify backend_status reports no error and applied_revision == desired_revision (H2, M4).
    let mut off = cfg(port2);
    off.osc_enabled = false;
    let r_off = http(
        addr,
        "POST",
        "/api/v1/automation/midi-osc",
        "Content-Type: application/json\r\n",
        &serde_json::to_string(&off).unwrap(),
    )
    .await;
    assert_eq!(r_off.status(), 200);
    let r_off_json = r_off.json();
    assert!(r_off_json["osc_bound_addr"].is_null());
    assert!(r_off_json["backend_status"]["osc_error"].is_null());
    assert_eq!(
        r_off_json["backend_status"]["applied_revision"],
        r_off_json["backend_status"]["desired_revision"]
    );

    // Unrelated macro edit advances applied_revision when transport settings are unchanged (H2).
    let m_res = http(
        addr,
        "POST",
        "/api/v1/macros",
        "Content-Type: application/json\r\n",
        &serde_json::to_string(&MacroDefinition {
            id: Uuid::new_v4(),
            name: "Noop".into(),
            description: String::new(),
            category: InputCategory::None,
            allow_concurrent: false,
            steps: vec![],
        })
        .unwrap(),
    )
    .await;
    assert_eq!(m_res.status(), 200);
    let st_after = http(addr, "GET", "/api/v1/automation/midi-osc", "", "")
        .await
        .json();
    assert_eq!(
        st_after["backend_status"]["applied_revision"],
        st_after["backend_status"]["desired_revision"],
        "applied_revision must advance on unchanged transport settings"
    );

    // Bind conflict surfaces in backend_status.osc_error (H2).
    let blocker = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let blocked_port = blocker.local_addr().unwrap().port();
    let r_fail = http(
        addr,
        "POST",
        "/api/v1/automation/midi-osc",
        "Content-Type: application/json\r\n",
        &serde_json::to_string(&cfg(blocked_port)).unwrap(),
    )
    .await;
    assert_eq!(r_fail.status(), 200);
    assert!(
        r_fail.json()["backend_status"]["osc_error"].is_string(),
        "expected osc_error on bind failure"
    );
    drop(blocker);

    shutdown.cancel();
    server.wait().await.unwrap();
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies continue_on_error=false step suppression and ClearPendingTriggers cancelling macro + delayed shortcut"
)]
async fn continue_on_error_false_suppresses_next_step_and_clear_pending_cancels_delayed_shortcut() {
    let (server, _sink, shutdown, _cam1, cam2) = setup_studio_with_osc().await;
    let addr = server.http_addr;
    let sc = server.shortcuts().clone();

    // 1. continue_on_error = false suppresses the subsequent CutDirect step.
    let stop_id = Uuid::new_v4();
    let macro_def = MacroDefinition {
        id: stop_id,
        name: "Stop On Err".into(),
        description: String::new(),
        category: InputCategory::Red,
        allow_concurrent: false,
        steps: vec![
            step_fn("NoSuchFunctionXYZ", None, "", false),
            step_fn(
                "CutDirect",
                Some(openmix_core::InputTarget::Id(cam2)),
                "",
                false,
            ),
        ],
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
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{stop_id}/run"),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    time::sleep(Duration::from_millis(120)).await;
    let state = http(addr, "GET", "/api/v1/state", "", "").await.json();
    assert_ne!(
        state["mixes"][0]["program"],
        cam2.to_string(),
        "second step must not run after continue_on_error = false failure"
    );

    // 2. ClearPendingTriggers cancels BOTH a sleeping macro AND a delayed shortcut.
    let delayed_cut = PersistedShortcutRule {
        id: Uuid::new_v4(),
        title: "Delayed Cut".into(),
        enabled: true,
        trigger: PersistedTriggerSource::Osc {
            address: "/delayed/cut".into(),
        },
        action: PersistedShortcutAction {
            function: "CutDirect".into(),
            target: Some(openmix_core::InputTarget::Id(cam2)),
            value: String::new(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
            delay_ms: 300,
        },
    };
    let sleeper = MacroDefinition {
        id: Uuid::new_v4(),
        name: "Sleep Victim".into(),
        description: String::new(),
        category: InputCategory::None,
        allow_concurrent: false,
        steps: vec![step_wait(5000)],
    };
    for (route, payload) in [
        (
            "/api/v1/shortcuts",
            serde_json::to_string(&delayed_cut).unwrap(),
        ),
        ("/api/v1/macros", serde_json::to_string(&sleeper).unwrap()),
    ] {
        assert_eq!(
            http(
                addr,
                "POST",
                route,
                "Content-Type: application/json\r\n",
                &payload
            )
            .await
            .status(),
            200
        );
    }
    let osc_cfg = MidiOscSettings {
        osc_enabled: true,
        osc_listen_host: "127.0.0.1".into(),
        osc_listen_port: 0,
        allow_remote_osc: false,
        midi_enabled: false,
        midi_input_device: None,
        midi_output_device: None,
    };
    let r = http(
        addr,
        "POST",
        "/api/v1/automation/midi-osc",
        "Content-Type: application/json\r\n",
        &serde_json::to_string(&osc_cfg).unwrap(),
    )
    .await;
    let bound: std::net::SocketAddr = r.json()["osc_bound_addr"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{}/run", sleeper.id),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let pkt = encode_osc_message("/delayed/cut", &[OscArg::Float(1.0)]).unwrap();
    sender.send_to(&pkt, bound).await.unwrap();
    time::sleep(Duration::from_millis(40)).await;

    let clear = http(
        addr,
        "POST",
        "/api/v1/command",
        "Content-Type: application/json\r\n",
        r#"{"kind":"function","function":"ClearPendingTriggers","params":{}}"#,
    )
    .await;
    assert_eq!(clear.status(), 200);
    time::sleep(Duration::from_millis(380)).await;
    assert_eq!(sc.macro_runtime_status().active_run_count, 0);
    let state2 = http(addr, "GET", "/api/v1/state", "", "").await.json();
    assert_ne!(
        state2["mixes"][0]["program"],
        cam2.to_string(),
        "delayed shortcut must have been cancelled by ClearPendingTriggers"
    );

    shutdown.cancel();
    server.wait().await.unwrap();
}

#[tokio::test]
async fn load_preset_cancels_sleeping_macro_on_identical_fixed_port() {
    let (server, _sink, shutdown, _cam1, cam2) = setup_studio_with_osc().await;
    let addr = server.http_addr;
    let sc = server.shortcuts().clone();

    let probe = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let fixed_port = probe.local_addr().unwrap().port();
    drop(probe);

    let osc_cfg = MidiOscSettings {
        osc_enabled: true,
        osc_listen_host: "127.0.0.1".into(),
        osc_listen_port: fixed_port,
        allow_remote_osc: false,
        midi_enabled: false,
        midi_input_device: None,
        midi_output_device: None,
    };
    assert_eq!(
        http(
            addr,
            "POST",
            "/api/v1/automation/midi-osc",
            "Content-Type: application/json\r\n",
            &serde_json::to_string(&osc_cfg).unwrap()
        )
        .await
        .status(),
        200
    );
    let sleeper = MacroDefinition {
        id: Uuid::new_v4(),
        name: "Preset Sleep".into(),
        description: String::new(),
        category: InputCategory::None,
        allow_concurrent: false,
        steps: vec![step_wait(5000)],
    };
    assert_eq!(
        http(
            addr,
            "POST",
            "/api/v1/macros",
            "Content-Type: application/json\r\n",
            &serde_json::to_string(&sleeper).unwrap()
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        http(
            addr,
            "POST",
            &format!("/api/v1/macros/{}/run", sleeper.id),
            "",
            ""
        )
        .await
        .status(),
        200
    );
    assert_eq!(sc.macro_runtime_status().active_run_count, 1);

    // Build a replacement preset keeping the exact same fixed OSC port.
    let mut preset = openmix_core::StudioPreset::from_snapshot(
        &openmix_core::StudioEngine::new(ProductionSettings::default()).snapshot(),
        "Replacement",
        "",
    );
    preset.automation.midi_osc = osc_cfg;
    let load_cmd = json!({
        "kind": "core",
        "command": {
            "LoadPreset": {
                "preset": preset,
                "source_label": "replacement.json"
            }
        }
    });
    let res = http(
        addr,
        "POST",
        "/api/v1/command",
        "Content-Type: application/json\r\n",
        &load_cmd.to_string(),
    )
    .await;
    assert_eq!(res.status(), 200);

    let deadline = time::Instant::now() + Duration::from_secs(2);
    while time::Instant::now() < deadline {
        if sc.macro_runtime_status().active_run_count == 0 {
            break;
        }
        time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        sc.macro_runtime_status().active_run_count,
        0,
        "LoadPreset must cancel sleeping macros even on identical fixed port"
    );
    let _ = cam2;

    shutdown.cancel();
    server.wait().await.unwrap();
}

#[derive(Debug)]
struct MockMidi {
    tx: tokio::sync::mpsc::Sender<openmix_api::shortcuts::MidiInboundEvent>,
    rx: std::sync::Mutex<
        Option<tokio::sync::mpsc::Receiver<openmix_api::shortcuts::MidiInboundEvent>>,
    >,
    generation: std::sync::atomic::AtomicU64,
}

impl MockMidi {
    fn new() -> Arc<Self> {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        Arc::new(Self {
            tx,
            rx: std::sync::Mutex::new(Some(rx)),
            generation: std::sync::atomic::AtomicU64::new(0),
        })
    }

    fn push(&self, kind: openmix_api::shortcuts::MidiMessageKind, number: u8, value: u8) {
        let _ = self.tx.try_send(openmix_api::shortcuts::MidiInboundEvent {
            device: "MockPad".into(),
            channel: 1,
            kind,
            number,
            value,
            seq: 1,
            generation: self.generation.load(std::sync::atomic::Ordering::Acquire),
        });
    }
}

impl openmix_api::shortcuts::MidiBackend for MockMidi {
    fn send_message(&self, _device: Option<&str>, _bytes: [u8; 3]) -> Result<(), String> {
        Ok(())
    }
    fn take_inbound_rx(
        &self,
    ) -> Option<tokio::sync::mpsc::Receiver<openmix_api::shortcuts::MidiInboundEvent>> {
        self.rx.lock().unwrap().take()
    }
    fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Acquire)
    }
    fn invalidate_generation(&self) {
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "covers NoteOn & PitchBend MIDI routing, older forced sync rejection, deleted macro rejection, nested stop-all race, and queued OSC drop across LoadPreset"
)]
async fn deterministic_midi_note_pitchbend_and_concurrency_guards() {
    use openmix_core::PersistedMidiMessageKind;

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
    let midi = MockMidi::new();
    let osc = Arc::new(UdpOscBackend::new(
        tokio::runtime::Handle::current(),
        shutdown.child_token(),
    ));
    let sc = ShortcutEngine::new(
        ApiDispatcher::new(sink_arc.clone(), &config, shutdown.child_token()),
        &shutdown,
    )
    .with_backends(Some(midi.clone()), Some(osc));
    let server = ApiServer::serve(
        config,
        sink_arc.clone(),
        Some(sc.clone()),
        shutdown.child_token(),
    )
    .await
    .unwrap();
    let addr = server.http_addr;

    // 1. Inbound MIDI NoteOn (CutDirect cam2) & PitchBend (SetVolume cam1).
    let note_rule = PersistedShortcutRule {
        id: Uuid::new_v4(),
        title: "MIDI NoteOn Cut".into(),
        enabled: true,
        trigger: PersistedTriggerSource::Midi {
            device: Some("MockPad".into()),
            channel: 1,
            kind: PersistedMidiMessageKind::NoteOn,
            number: 36,
            value_match: Some(127),
        },
        action: PersistedShortcutAction {
            function: "CutDirect".into(),
            target: Some(openmix_core::InputTarget::Id(cam2)),
            value: String::new(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
            delay_ms: 0,
        },
    };
    let pb_rule = PersistedShortcutRule {
        id: Uuid::new_v4(),
        title: "MIDI PitchBend Vol".into(),
        enabled: true,
        trigger: PersistedTriggerSource::Midi {
            device: Some("MockPad".into()),
            channel: 1,
            kind: PersistedMidiMessageKind::PitchBend,
            number: 0,
            value_match: None,
        },
        action: PersistedShortcutAction {
            function: "SetVolume".into(),
            target: Some(openmix_core::InputTarget::Id(cam1)),
            value: String::new(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
            delay_ms: 0,
        },
    };
    for r in [&note_rule, &pb_rule] {
        assert_eq!(
            http(
                addr,
                "POST",
                "/api/v1/shortcuts",
                "Content-Type: application/json\r\n",
                &serde_json::to_string(r).unwrap(),
            )
            .await
            .status(),
            200
        );
    }
    midi.push(openmix_api::shortcuts::MidiMessageKind::NoteOn, 36, 127);
    midi.push(openmix_api::shortcuts::MidiMessageKind::PitchBend, 0, 64);

    let deadline = time::Instant::now() + Duration::from_secs(2);
    let mut midi_ok = false;
    while time::Instant::now() < deadline {
        let st = http(addr, "GET", "/api/v1/state", "", "").await.json();
        let prog_ok = st["mixes"][0]["program"] == cam2.to_string();
        let vol = st["inputs"][0]["audio"]["volume"].as_f64().unwrap_or(-1.0);
        if prog_ok && (vol - 50.4).abs() < 1.5 {
            midi_ok = true;
            break;
        }
        time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        midi_ok,
        "expected MIDI NoteOn CutDirect and PitchBend SetVolume"
    );

    // 2. H2: Older forced sync (session, rev N) MUST NOT overwrite newer (session, rev N+1).
    let snap = sink_arc.snapshot();
    let mut newer_auto = snap.automation.clone();
    newer_auto.midi_osc.allow_remote_osc = false;
    sc.sync_from_automation_async(
        &newer_auto,
        snap.session_revision,
        snap.revision + 10,
        false,
    )
    .await;
    let mut stale_auto = snap.automation.clone();
    stale_auto.midi_osc.allow_remote_osc = true;
    sc.sync_from_automation_async(&stale_auto, snap.session_revision, snap.revision + 5, true)
        .await;
    assert!(
        !sc.midi_osc_settings().allow_remote_osc,
        "stale forced sync must never overwrite newer revision"
    );

    // 3. H6: Deleted macro ID is rejected by run_macro (never executes).
    let deleted_id = Uuid::new_v4();
    let del_macro = MacroDefinition {
        id: deleted_id,
        name: "Temp".into(),
        description: String::new(),
        category: InputCategory::None,
        allow_concurrent: false,
        steps: vec![step_wait(100)],
    };
    assert_eq!(
        http(
            addr,
            "POST",
            "/api/v1/macros",
            "Content-Type: application/json\r\n",
            &serde_json::to_string(&del_macro).unwrap()
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        http(
            addr,
            "DELETE",
            &format!("/api/v1/macros/{deleted_id}"),
            "",
            ""
        )
        .await
        .status(),
        204
    );
    assert!(
        sc.run_macro(deleted_id).is_err(),
        "deleted macro must be rejected on spawn"
    );

    // 4. H1 + M3: Queued MIDI event stamped with old generation is dropped across LoadPreset.
    let stale_midi_event = openmix_api::shortcuts::MidiInboundEvent {
        device: "MockPad".into(),
        channel: 1,
        kind: openmix_api::shortcuts::MidiMessageKind::NoteOn,
        number: 36,
        value: 127,
        seq: 99,
        generation: midi.generation(),
    };
    // Switch back to cam1 first
    let _ = http(
        addr,
        "POST",
        "/api/v1/command",
        "Content-Type: application/json\r\n",
        &json!({"kind":"function","function":"CutDirect","params":{"Input":cam1.to_string()}})
            .to_string(),
    )
    .await;
    let preset = openmix_core::StudioPreset::from_snapshot(&sink_arc.snapshot(), "Reload", "");
    assert_eq!(
        http(
            addr,
            "POST",
            "/api/v1/command",
            "Content-Type: application/json\r\n",
            &json!({"kind":"core","command":{"LoadPreset":{"preset":preset,"source_label":"r.json"}}})
                .to_string()
        )
        .await
        .status(),
        200
    );
    // Give event loop a tick to invalidate generation
    time::sleep(Duration::from_millis(50)).await;
    let _ = midi.tx.try_send(stale_midi_event);
    time::sleep(Duration::from_millis(80)).await;
    let after_stale = http(addr, "GET", "/api/v1/state", "", "").await.json();
    assert_eq!(
        after_stale["mixes"][0]["program"],
        cam1.to_string(),
        "stale-generation queued MIDI event must be dropped after LoadPreset"
    );

    // 5. NEW-M1: Shutdown cleanly rejects subsequent sync/reconfigure.
    shutdown.cancel();
    server.wait().await.unwrap();
    sc.sync_from_automation_async(
        &stale_auto,
        snap.session_revision + 1,
        snap.revision + 50,
        true,
    )
    .await;
    assert!(sc.osc_bound_addr().is_none());
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies discrete numeric OSC buttons do not coalesce and continuous faders remain bounded"
)]
async fn discrete_numeric_osc_presses_are_not_coalesced_and_continuous_fader_coalesces() {
    let (server, _sink, shutdown, cam1, cam2) = setup_studio_with_osc().await;
    let addr = server.http_addr;
    let sc = server.shortcuts().clone();

    let osc_cfg = MidiOscSettings {
        osc_enabled: true,
        osc_listen_host: "127.0.0.1".into(),
        osc_listen_port: 0,
        allow_remote_osc: false,
        midi_enabled: false,
        midi_input_device: None,
        midi_output_device: None,
    };
    let bound: std::net::SocketAddr = http(
        addr,
        "POST",
        "/api/v1/automation/midi-osc",
        "Content-Type: application/json\r\n",
        &serde_json::to_string(&osc_cfg).unwrap(),
    )
    .await
    .json()["osc_bound_addr"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    // 1. Numeric OSC discrete button mapped to RunMacro (concurrent sleeper) MUST NOT coalesce.
    let sleeper = MacroDefinition {
        id: Uuid::new_v4(),
        name: "Discrete Run".into(),
        description: String::new(),
        category: InputCategory::Green,
        allow_concurrent: true,
        steps: vec![step_wait(400)],
    };
    let discrete_rule = PersistedShortcutRule {
        id: Uuid::new_v4(),
        title: "Numeric Button RunMacro".into(),
        enabled: true,
        trigger: PersistedTriggerSource::Osc {
            address: "/btn/run".into(),
        },
        action: PersistedShortcutAction {
            function: "RunMacro".into(),
            target: None,
            value: sleeper.id.to_string(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
            delay_ms: 0,
        },
    };
    let fader_rule = PersistedShortcutRule {
        id: Uuid::new_v4(),
        title: "Continuous Fader".into(),
        enabled: true,
        trigger: PersistedTriggerSource::Osc {
            address: "/fader/1".into(),
        },
        action: PersistedShortcutAction {
            function: "SetVolume".into(),
            target: Some(openmix_core::InputTarget::Id(cam1)),
            value: String::new(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
            delay_ms: 0,
        },
    };
    for (route, body) in [
        ("/api/v1/macros", serde_json::to_string(&sleeper).unwrap()),
        (
            "/api/v1/shortcuts",
            serde_json::to_string(&discrete_rule).unwrap(),
        ),
        (
            "/api/v1/shortcuts",
            serde_json::to_string(&fader_rule).unwrap(),
        ),
    ] {
        assert_eq!(
            http(
                addr,
                "POST",
                route,
                "Content-Type: application/json\r\n",
                &body
            )
            .await
            .status(),
            200
        );
    }

    let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for _ in 0..3 {
        let pkt = encode_osc_message("/btn/run", &[OscArg::Float(1.0)]).unwrap();
        sender.send_to(&pkt, bound).await.unwrap();
    }
    let deadline = time::Instant::now() + Duration::from_secs(2);
    while time::Instant::now() < deadline {
        if sc.macro_runtime_status().active_run_count == 3 {
            break;
        }
        time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        sc.macro_runtime_status().active_run_count,
        3,
        "all 3 discrete numeric OSC button presses must execute without coalescing"
    );

    // 2. Continuous fader flood settles at final 0.42.
    let before_rev = http(addr, "GET", "/api/v1/state", "", "").await.json()["revision"]
        .as_u64()
        .unwrap();
    for i in 1_u8..=40 {
        let v = if i == 40 {
            0.42
        } else {
            f32::from(i).mul_add(0.01, 0.1)
        };
        let pkt = encode_osc_message("/fader/1", &[OscArg::Float(v)]).unwrap();
        sender.send_to(&pkt, bound).await.unwrap();
    }
    let deadline = time::Instant::now() + Duration::from_secs(2);
    let mut final_rev = before_rev;
    while time::Instant::now() < deadline {
        let st = http(addr, "GET", "/api/v1/state", "", "").await.json();
        let vol = st["inputs"][0]["audio"]["volume"].as_f64().unwrap_or(-1.0);
        final_rev = st["revision"].as_u64().unwrap();
        if (vol - 42.0).abs() < 1.0 {
            break;
        }
        time::sleep(Duration::from_millis(20)).await;
    }
    let st = http(addr, "GET", "/api/v1/state", "", "").await.json();
    let vol = st["inputs"][0]["audio"]["volume"].as_f64().unwrap_or(-1.0);
    assert!(
        (vol - 42.0).abs() < 1.0,
        "expected final volume ~42, got {vol}"
    );
    assert!(
        final_rev - before_rev <= 40,
        "continuous fader updates must be bounded"
    );
    let _ = cam2;

    shutdown.cancel();
    server.wait().await.unwrap();
}
