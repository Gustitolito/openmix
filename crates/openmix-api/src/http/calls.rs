use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Request, State},
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use openmix_core::{
    CallReturnAudio, CallRuntimeStatus, CallSourceConfig, CallVideoPreset, CoreCommand, CoreError,
    InputCategory, InputId, InputKind, InputSourceConfig, OutputRoutingSource, StudioSnapshot,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use uuid::Uuid;

use super::{body, error, has_json_content_type, parse_authority};
use crate::{ApiError, CallControlAction, HttpErrorMode, server::ServerState};

#[derive(Serialize)]
struct CallEntry<'a> {
    input_id: InputId,
    config: &'a CallSourceConfig,
    status: &'a CallRuntimeStatus,
}

#[derive(Deserialize)]
struct CreateCall {
    label: String,
    server_url: String,
    room_id: Option<String>,
    slot_id: Option<String>,
    title: Option<String>,
    category: Option<InputCategory>,
    #[serde(default)]
    return_video: OutputRoutingSource,
    #[serde(default)]
    return_audio: CallReturnAudio,
    #[serde(default)]
    return_video_preset: CallVideoPreset,
    #[serde(default)]
    relay_only: bool,
}

#[derive(Deserialize)]
struct ConfigureServer {
    server_url: String,
    host_api_key: String,
}

#[derive(Deserialize)]
struct UpdateReturn {
    return_video: Option<OutputRoutingSource>,
    return_audio: Option<CallReturnAudio>,
    return_video_preset: Option<CallVideoPreset>,
    relay_only: Option<bool>,
}

#[derive(Deserialize)]
struct Cue {
    text: String,
}

pub(super) async fn list(State(state): State<Arc<ServerState>>) -> Response {
    let snapshot = state.dispatcher().sink().snapshot();
    let idle = CallRuntimeStatus::default();
    let calls: Vec<_> = snapshot
        .inputs
        .iter()
        .filter_map(|input| {
            let InputSourceConfig::Call(config) = &input.source else {
                return None;
            };
            Some(CallEntry {
                input_id: input.id,
                config,
                status: snapshot.calls.get(&input.id).unwrap_or(&idle),
            })
        })
        .collect();
    ([(header::CACHE_CONTROL, "no-store")], Json(calls)).into_response()
}

pub(super) async fn create(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let result = async {
        let call: CreateCall = call_body(&state, request).await?;
        let label = call.label.trim().to_owned();
        if label.is_empty() {
            return Err(ApiError::invalid("label", "expected a guest label"));
        }
        let id = InputId::new();
        state
            .dispatcher()
            .execute_core(CoreCommand::AddInput {
                id: Some(id),
                title: call.title.unwrap_or_else(|| label.clone()),
                short_title: None,
                category: call.category.unwrap_or_default(),
                source: InputSourceConfig::Call(CallSourceConfig {
                    server_url: server_url(&call.server_url)?,
                    room_id: call.room_id.unwrap_or_default(),
                    slot_id: call.slot_id.unwrap_or_default(),
                    label,
                    return_video: call.return_video,
                    return_audio: call.return_audio,
                    return_video_preset: call.return_video_preset,
                    relay_only: call.relay_only,
                }),
                insert_at: None,
                auto_assign_bus: true,
            })
            .await?;
        Ok((StatusCode::CREATED, Json(json!({ "input_id": id }))))
    }
    .await;
    respond(result)
}

pub(super) async fn configure(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let result = async {
        let config: ConfigureServer = call_body(&state, request).await?;
        if config.host_api_key.trim().is_empty() {
            return Err(ApiError::invalid("host_api_key", "expected a host API key"));
        }
        let action = CallControlAction::ConfigureServer {
            server_url: server_url(&config.server_url)?,
            host_api_key: config.host_api_key,
        };
        let dispatcher = state.dispatcher();
        let _guard = dispatcher.mutation_guard().await?;
        dispatcher.sink().dispatch_call_action(action)?;
        Ok(StatusCode::OK)
    }
    .await;
    respond(result)
}

pub(super) async fn update_return(
    State(state): State<Arc<ServerState>>,
    Path(input_id): Path<String>,
    request: Request,
) -> Response {
    let result = async {
        let id = parse_id(&input_id)?;
        let update: UpdateReturn = call_body(&state, request).await?;
        let commands = [
            update
                .return_video
                .map(|source| CoreCommand::SetCallReturnVideo { id, source }),
            update
                .return_audio
                .map(|audio| CoreCommand::SetCallReturnAudio { id, audio }),
            update
                .return_video_preset
                .map(|preset| CoreCommand::SetCallVideoPreset { id, preset }),
            update
                .relay_only
                .map(|relay_only| CoreCommand::SetCallRelayOnly { id, relay_only }),
        ];
        if commands.iter().all(Option::is_none) {
            return Err(ApiError::invalid(
                "body",
                "expected at least one return setting",
            ));
        }
        let dispatcher = state.dispatcher();
        let _guard = dispatcher.mutation_guard().await?;
        for command in commands.into_iter().flatten() {
            dispatcher.dispatch(command).await?;
        }
        Ok(StatusCode::OK)
    }
    .await;
    respond(result)
}

pub(super) async fn rotate(
    State(state): State<Arc<ServerState>>,
    Path(input_id): Path<String>,
) -> Response {
    respond(
        dispatch_action(&state, &input_id, |id| CallControlAction::RotateInvite {
            id,
        })
        .await,
    )
}

pub(super) async fn kick(
    State(state): State<Arc<ServerState>>,
    Path(input_id): Path<String>,
) -> Response {
    respond(dispatch_action(&state, &input_id, |id| CallControlAction::KickGuest { id }).await)
}

pub(super) async fn cue(
    State(state): State<Arc<ServerState>>,
    Path(input_id): Path<String>,
    request: Request,
) -> Response {
    let result = async {
        let cue: Cue = call_body(&state, request).await?;
        if cue.text.trim().is_empty() || cue.text.chars().count() > 240 {
            return Err(ApiError::invalid(
                "text",
                "expected a cue of 1 to 240 characters",
            ));
        }
        dispatch_action(&state, &input_id, |id| CallControlAction::SendCue {
            id,
            text: cue.text,
        })
        .await
    }
    .await;
    respond(result)
}

async fn dispatch_action(
    state: &ServerState,
    input_id: &str,
    action: impl FnOnce(InputId) -> CallControlAction,
) -> Result<StatusCode, ApiError> {
    let id = parse_id(input_id)?;
    let dispatcher = state.dispatcher();
    let _guard = dispatcher.mutation_guard().await?;
    require_call(&dispatcher.sink().snapshot(), id)?;
    dispatcher.sink().dispatch_call_action(action(id))?;
    Ok(StatusCode::OK)
}

fn parse_id(value: &str) -> Result<InputId, ApiError> {
    Uuid::parse_str(value)
        .map(InputId)
        .map_err(|_| ApiError::invalid("input_id", "expected a UUID"))
}

fn require_call(snapshot: &StudioSnapshot, id: InputId) -> Result<(), CoreError> {
    let input = snapshot
        .input_by_id(id)
        .ok_or(CoreError::InputNotFound(id))?;
    if input.kind() != InputKind::Call {
        return Err(CoreError::InvalidOperation(format!(
            "input {id} is not a Call input"
        )));
    }
    Ok(())
}

fn server_url(value: &str) -> Result<String, ApiError> {
    let value = value.trim();
    let valid = value.parse::<Uri>().is_ok_and(|uri| {
        matches!(uri.scheme_str(), Some("http" | "https"))
            && uri.authority().is_some_and(|authority| {
                !authority.host().is_empty() && parse_authority(authority.as_str()).is_some()
            })
            && uri.query().is_none()
            && !value.contains('#')
    });
    if !valid {
        return Err(ApiError::invalid(
            "server_url",
            "expected an HTTP or HTTPS base URL with a host",
        ));
    }
    Ok(value.trim_end_matches('/').to_owned())
}

async fn call_body<T: DeserializeOwned>(
    state: &ServerState,
    request: Request,
) -> Result<T, ApiError> {
    if !has_json_content_type(request.headers()) {
        return Err(ApiError::UnsupportedMediaType);
    }
    // Deserializer errors can contain request values, including the host key.
    serde_json::from_slice(&body(state, request).await?)
        .map_err(|_| ApiError::invalid("body", "invalid Call request JSON"))
}

fn respond(result: Result<impl IntoResponse, ApiError>) -> Response {
    match result {
        Ok(response) => response.into_response(),
        Err(err) => error(&err, HttpErrorMode::StrictSemantic, true),
    }
}
