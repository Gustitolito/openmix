//! Authenticated title transport and live data configuration.
use super::{body, error, has_json_content_type};
use crate::{ApiError, HttpErrorMode, functions::resolve_input, server::ServerState};
use axum::{
    Json,
    extract::{Path, Request, State},
    http::header,
    response::{IntoResponse, Response},
};
use openmix_core::{
    CoreCommand as C, DataBindingTargetKind, DataFieldBinding, DataSourceId, DataSourcePreset,
    InputId, InputKind, MixId, TitlePlaybackPhase as Phase,
    title::{BUILTIN_TITLE_TEMPLATE_CATALOG, BuiltinTitleTemplateInfo},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) async fn templates() -> Json<&'static [BuiltinTitleTemplateInfo]> {
    Json(BUILTIN_TITLE_TEMPLATE_CATALOG)
}

pub(super) async fn sources(State(state): State<Arc<ServerState>>) -> Response {
    let snapshot = state.dispatcher().sink().snapshot();
    let sources: Vec<_> = snapshot
        .data_sources
        .iter()
        .map(|s| {
            // Runtime telemetry is intentionally skipped by the preset serializer.
            let mut entry = json!(s.redacted_for_api());
            entry["health"] = json!(s.health);
            entry["row_count"] = json!(s.row_count);
            entry["last_updated_ms"] = json!(s.last_updated_ms);
            entry["preview_fields"] = json!(s.preview_fields);
            entry["refresh_seq"] = json!(s.refresh_seq);
            entry
        })
        .collect();
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"sources": sources, "bindings": snapshot.data_bindings})),
    )
        .into_response()
}

pub(super) async fn read<T: DeserializeOwned>(
    state: &ServerState,
    request: Request,
) -> Result<T, ApiError> {
    if !has_json_content_type(request.headers()) {
        return Err(ApiError::UnsupportedMediaType);
    }
    // Serde error strings can include arbitrary fragments of secret input.
    serde_json::from_slice(&body(state, request).await?)
        .map_err(|_| ApiError::invalid("body", "invalid request JSON"))
}

pub(super) async fn execute(state: &ServerState, command: Result<C, ApiError>) -> Response {
    let result = async {
        let command = command?;
        let id = match &command {
            C::UpsertDataSource { source } => Some(source.id),
            _ => None,
        };
        let outcome = state.dispatcher().execute_core(command).await?;
        let mut reply = json!({"ok":true, "revision":outcome.revision});
        if let Some(id) = id {
            reply["id"] = json!(id);
        }
        Ok::<_, ApiError>(Json(reply))
    }
    .await;
    match result {
        Ok(reply) => reply.into_response(),
        Err(err) => error(&err, HttpErrorMode::StrictSemantic, true),
    }
}

#[derive(Deserialize)]
struct Animation {
    action: String,
}

pub(super) async fn animation(
    State(state): State<Arc<ServerState>>,
    Path(input): Path<String>,
    request: Request,
) -> Response {
    let command = read::<Animation>(&state, request).await.and_then(|body| {
        let snapshot = state.dispatcher().sink().snapshot();
        let id = resolve_input(&snapshot, MixId::Main, &input)?;
        if !snapshot
            .input_by_id(id)
            .is_some_and(|i| i.kind() == InputKind::Title)
        {
            return Err(ApiError::invalid("input", "expected a Title input"));
        }
        let phase = match body.action.as_str() {
            "intro" => Phase::Intro,
            "outro" => Phase::Outro,
            "hold" => Phase::Hold,
            "hide" => Phase::Hidden,
            "pause" | "resume" => {
                return Ok(C::SetTitleRenderPaused {
                    id,
                    paused: body.action == "pause",
                });
            }
            _ => return Err(ApiError::invalid("action", "unknown title action")),
        };
        Ok(C::TriggerTitleAnimation { id, phase })
    });
    execute(&state, command).await
}

pub(super) async fn upsert(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let command = read::<Value>(&state, request).await.and_then(|mut value| {
        if let Some(object) = value.as_object_mut() {
            object
                .entry("id")
                .or_insert_with(|| json!(DataSourceId::new()));
        }
        let source = serde_json::from_value::<DataSourcePreset>(value)
            .map_err(|_| ApiError::invalid("body", "invalid data source"))?;
        Ok(C::UpsertDataSource { source })
    });
    execute(&state, command).await
}

fn source_id(value: &str) -> Result<DataSourceId, ApiError> {
    uuid::Uuid::parse_str(value)
        .map(DataSourceId)
        .map_err(|_| ApiError::invalid("id", "expected a UUID"))
}

pub(super) async fn remove(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    execute(&state, source_id(&id).map(|id| C::RemoveDataSource { id })).await
}

pub(super) async fn refresh(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    execute(
        &state,
        source_id(&id).map(|id| C::RequestDataSourceRefresh { id }),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, untagged)]
enum Row {
    Select { row: usize },
    Step { delta: isize },
}

pub(super) async fn row(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let id = match source_id(&id) {
        Ok(id) => id,
        Err(err) => return error(&err, HttpErrorMode::StrictSemantic, true),
    };
    let command = read::<Row>(&state, request)
        .await
        .and_then(|body| match body {
            Row::Select { row } => Ok(C::SetDataSourceRow { id, row }),
            Row::Step {
                delta: delta @ (-1 | 1),
            } => Ok(C::StepDataSourceRow { id, delta }),
            Row::Step { .. } => Err(ApiError::invalid("delta", "expected -1 or 1")),
        });
    execute(&state, command).await
}

pub(super) async fn bind(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let command = read::<DataFieldBinding>(&state, request)
        .await
        .map(|binding| C::UpsertDataBinding { binding });
    execute(&state, command).await
}

#[derive(Deserialize)]
struct BindingKey {
    input_id: InputId,
    field_name: String,
    target_kind: DataBindingTargetKind,
}

pub(super) async fn unbind(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let command = read::<BindingKey>(&state, request)
        .await
        .map(|t| C::RemoveDataBinding {
            input_id: t.input_id,
            field_name: t.field_name,
            target_kind: t.target_kind,
        });
    execute(&state, command).await
}
