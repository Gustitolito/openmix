//! Voice-activity auto-switching: configuration, arming and manual-override release.
use super::replay::{dispatch, read};
use crate::{ApiError, server::ServerState};
use axum::{
    Json, Router,
    extract::{Request, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use openmix_core::{AutoSwitchConfig, CoreCommand as C};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

pub(super) fn routes() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/api/v1/auto-switch", get(read_state).post(configure))
        .route("/api/v1/auto-switch/enabled", post(enabled))
        .route("/api/v1/auto-switch/resume", post(resume))
}

async fn read_state(State(state): State<Arc<ServerState>>) -> Response {
    let sink = state.dispatcher().sink();
    let snapshot = sink.snapshot();
    let mut runtime = (*sink.auto_switch_runtime()).clone();
    // The snapshot is authoritative for the coarse fields.
    runtime.status = snapshot.auto_switch.status;
    runtime.last_switch_reason = snapshot.auto_switch.last_switch_reason;
    runtime.switches_performed = snapshot.auto_switch.switches_performed;
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"config": snapshot.auto_switch.config, "runtime": runtime})),
    )
        .into_response()
}

async fn configure(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let command = read::<AutoSwitchConfig>(&state, request)
        .await
        .map(|config| C::SetAutoSwitchConfig { config });
    dispatch(&state, command).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enabled {
    enabled: bool,
}

async fn enabled(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let command = read::<Enabled>(&state, request)
        .await
        .map(|body| C::SetAutoSwitchEnabled {
            enabled: body.enabled,
        });
    dispatch(&state, command).await
}

async fn resume(State(state): State<Arc<ServerState>>) -> Response {
    dispatch(&state, Ok::<_, ApiError>(C::ClearAutoSwitchOverride)).await
}
