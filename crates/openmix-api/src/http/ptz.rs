use std::sync::Arc;

use axum::{
    Router,
    extract::{Path, Request, State},
    response::Response,
    routing::{delete, get, post},
};
use openmix_core::{
    CoreCommand, InputId, InputRecord, MAX_PTZ_PRESETS, MixId, PtzConfig, StudioSnapshot,
};
use openmix_video::{PtzFocusCommand, VideoCommand};
use serde::Deserialize;
use serde_json::json;

use super::ecosystem::{read, reply};
use crate::{ApiError, functions::resolve_input, server::ServerState};

pub(super) fn routes() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/api/v1/ptz/discover", post(discover))
        .route("/api/v1/ptz/{input}", get(status))
        .route("/api/v1/ptz/{input}/config", post(configure))
        .route("/api/v1/ptz/{input}/move", post(movement))
        .route("/api/v1/ptz/{input}/stop", post(stop))
        .route("/api/v1/ptz/{input}/focus", post(focus))
        .route("/api/v1/ptz/{input}/home", post(home))
        .route("/api/v1/ptz/{input}/presets/{slot}/save", post(save))
        .route("/api/v1/ptz/{input}/presets/{slot}/recall", post(recall))
        .route("/api/v1/ptz/{input}/presets/{slot}", delete(remove))
}

fn record<'a>(snapshot: &'a StudioSnapshot, input: &str) -> Result<&'a InputRecord, ApiError> {
    let id = resolve_input(snapshot, MixId::Main, input)?;
    snapshot
        .input_by_id(id)
        .ok_or_else(|| ApiError::InputNotFound(input.into()))
}

async fn status(State(state): State<Arc<ServerState>>, Path(input): Path<String>) -> Response {
    reply(record(&state.dispatcher().sink().snapshot(), &input).map(|record| {
        json!({"config": record.ptz.as_ref().map(PtzConfig::redacted), "status": record.ptz_status})
    }))
}

#[derive(Deserialize)]
struct Configuration {
    #[serde(flatten)]
    config: PtzConfig,
    #[serde(default)]
    clear_password: bool,
}

async fn configure(
    State(state): State<Arc<ServerState>>,
    Path(input): Path<String>,
    request: Request,
) -> Response {
    reply(
        async {
            let Configuration {
                mut config,
                clear_password,
            } = read(&state, request, None).await?;
            let dispatcher = state.dispatcher();
            let _guard = dispatcher.mutation_guard().await?;
            let snapshot = dispatcher.sink().snapshot();
            let record = record(&snapshot, &input)?;
            if clear_password {
                config.password.clear();
            } else if config.password.is_empty() || config.password == "***" {
                config.password = record
                    .ptz
                    .as_ref()
                    .map_or_else(String::new, |saved| saved.password.clone());
            }
            let outcome = dispatcher
                .dispatch(CoreCommand::SetInputPtzConfig {
                    id: record.id,
                    config: Some(config),
                })
                .await?;
            Ok(json!({"ok": true, "revision": outcome.revision}))
        }
        .await,
    )
}

fn action(
    state: &ServerState,
    input: &str,
    command: impl FnOnce(InputId) -> VideoCommand,
) -> Result<serde_json::Value, ApiError> {
    let sink = state.dispatcher().sink();
    let snapshot = sink.snapshot();
    let record = record(&snapshot, input)?;
    if !record.ptz.as_ref().is_some_and(|config| config.enabled) {
        return Err(ApiError::invalid("input", "PTZ is disabled"));
    }
    sink.dispatch_ecosystem_action(command(record.id))?;
    Ok(json!({"ok": true}))
}

#[derive(Deserialize)]
struct Movement {
    pan: f32,
    tilt: f32,
    zoom: f32,
}

async fn movement(
    State(state): State<Arc<ServerState>>,
    Path(input): Path<String>,
    request: Request,
) -> Response {
    reply(
        async {
            let Movement { pan, tilt, zoom } = read(&state, request, None).await?;
            if ![pan, tilt, zoom]
                .iter()
                .all(|value| (-1.0..=1.0).contains(value))
            {
                return Err(ApiError::invalid(
                    "movement",
                    "expected finite pan, tilt and zoom in -1..=1",
                ));
            }
            action(&state, &input, |id| VideoCommand::PtzMove {
                id,
                pan,
                tilt,
                zoom,
            })
        }
        .await,
    )
}

async fn stop(State(state): State<Arc<ServerState>>, Path(input): Path<String>) -> Response {
    reply(action(&state, &input, |id| VideoCommand::PtzStop { id }))
}

async fn home(State(state): State<Arc<ServerState>>, Path(input): Path<String>) -> Response {
    reply(action(&state, &input, |id| VideoCommand::PtzHome { id }))
}

#[derive(Deserialize)]
struct Focus {
    mode: String,
    speed: Option<f32>,
}

async fn focus(
    State(state): State<Arc<ServerState>>,
    Path(input): Path<String>,
    request: Request,
) -> Response {
    reply(
        async {
            let Focus { mode, speed } = read(&state, request, None).await?;
            let speed = speed.unwrap_or(0.5);
            if !(0.0..=1.0).contains(&speed) {
                return Err(ApiError::invalid("speed", "expected finite speed in 0..=1"));
            }
            let mode = match mode.as_str() {
                "auto" => PtzFocusCommand::Auto,
                "manual" => PtzFocusCommand::Manual,
                "near" => PtzFocusCommand::Near(speed),
                "far" => PtzFocusCommand::Far(speed),
                "stop" => PtzFocusCommand::Stop,
                _ => return Err(ApiError::invalid("mode", "unknown focus mode")),
            };
            action(&state, &input, |id| VideoCommand::PtzFocus { id, mode })
        }
        .await,
    )
}

fn preset_slot(slot: &str) -> Result<u8, ApiError> {
    slot.parse()
        .ok()
        .filter(|slot| (1..=MAX_PTZ_PRESETS).contains(slot))
        .ok_or_else(|| ApiError::invalid("slot", "expected a preset slot in 1..=16"))
}

#[derive(Default, Deserialize)]
struct Preset {
    name: Option<String>,
}

async fn save(
    State(state): State<Arc<ServerState>>,
    Path((input, slot)): Path<(String, String)>,
    request: Request,
) -> Response {
    reply(
        async {
            let slot = preset_slot(&slot)?;
            let Preset { name } = read(&state, request, Some(Preset::default())).await?;
            action(&state, &input, |id| VideoCommand::PtzSavePreset {
                id,
                slot,
                name,
            })
        }
        .await,
    )
}

async fn recall(
    State(state): State<Arc<ServerState>>,
    Path((input, slot)): Path<(String, String)>,
) -> Response {
    reply(preset_slot(&slot).and_then(|slot| {
        action(&state, &input, |id| VideoCommand::PtzRecallPreset {
            id,
            slot,
        })
    }))
}

async fn remove(
    State(state): State<Arc<ServerState>>,
    Path((input, slot)): Path<(String, String)>,
) -> Response {
    reply(
        async {
            let slot = preset_slot(&slot)?;
            let dispatcher = state.dispatcher();
            let _guard = dispatcher.mutation_guard().await?;
            let id = record(&dispatcher.sink().snapshot(), &input)?.id;
            let outcome = dispatcher
                .dispatch(CoreCommand::PtzRemovePreset { id, slot })
                .await?;
            Ok(json!({"ok": true, "revision": outcome.revision}))
        }
        .await,
    )
}

async fn discover(State(state): State<Arc<ServerState>>) -> Response {
    reply(state.dispatcher().sink().discover_ptz_cameras().await)
}
