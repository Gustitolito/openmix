//! Exercise the actual module controller against an isolated loopback API and TCP server.
use openmix_api::{ApiAuthConfig, ApiConfig, ApiServer, AuthMode, TestEngineActor};
use openmix_core::{
    CoreCommand, CueId, ProductionSettings, RundownCue, RundownCueAction, StudioEngine,
};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn companion_rundown_actions_and_variables_over_both_transports() {
    let script =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../companion/test/live-studio.js");
    for scheme in ["basic", "bearer"] {
        let credential = uuid::Uuid::new_v4().to_string();
        let mode = if scheme == "basic" {
            AuthMode::Basic {
                username: "operator".into(),
                password: credential.clone(),
            }
        } else {
            AuthMode::BearerToken {
                token: credential.clone(),
            }
        };
        let config = ApiConfig {
            http_bind: "127.0.0.1:0".parse().unwrap(),
            tcp_bind: "127.0.0.1:0".parse().unwrap(),
            auth: ApiAuthConfig {
                mode,
                allow_unauthenticated_health: false,
            },
            ..ApiConfig::default()
        };
        let mut studio = StudioEngine::new(ProductionSettings::default());
        studio
            .apply(CoreCommand::RundownAddCue {
                cue: RundownCue::new(CueId::new(), "Welcome", RundownCueAction::SegmentMarker),
                insert_at: None,
            })
            .unwrap();
        let shutdown = CancellationToken::new();
        let (sink, actor) = TestEngineActor::spawn_with_cadence(
            studio,
            shutdown.clone(),
            Duration::from_millis(40),
            256,
        );
        let server = ApiServer::serve(config, Arc::new(sink), None, shutdown.child_token())
            .await
            .unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(35),
            tokio::process::Command::new("node")
                .arg(&script)
                .arg(server.http_addr.port().to_string())
                .arg(server.tcp_addr.port().to_string())
                .arg(scheme)
                .env("OPENMIX_API_TOKEN", credential)
                .kill_on_drop(true)
                .output(),
        )
        .await;
        shutdown.cancel();
        server.wait().await.unwrap();
        actor.await.unwrap();
        let response = result
            .expect("bounded loopback run")
            .expect("Node.js is required to run Companion tests");
        assert!(
            response.status.success(),
            "{scheme}: {}",
            String::from_utf8_lossy(&response.stderr)
        );
    }
}
