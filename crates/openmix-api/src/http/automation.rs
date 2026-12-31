//! Track B Automation HTTP v1 routes: macros, activators, and MIDI/OSC control.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use openmix_core::{
    CoreCommand, InputCategory, MacroDefinition, MacroStep, MidiOscSettings, PersistedActivatorRule,
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::{HttpErrorMode, body, decode, error, has_json_content_type, json_error};
use crate::{ApiError, server::ServerState, shortcuts::ShortcutRule};

pub(super) fn routes() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/api/v1/macros", get(list_macros).post(upsert_macro))
        .route("/api/v1/macros/stop-all", post(stop_all_macros))
        .route("/api/v1/macros/{id}", delete(delete_macro))
        .route("/api/v1/macros/{id}/run", post(run_macro))
        .route("/api/v1/macros/{id}/stop", post(stop_macro))
        .route(
            "/api/v1/activators",
            get(list_activators).post(upsert_activator),
        )
        .route("/api/v1/activators/{id}", delete(delete_activator))
        .route(
            "/api/v1/automation/midi-osc",
            get(get_midi_osc).post(set_midi_osc),
        )
        .route("/api/v1/automation/midi/rescan", post(rescan_midi))
}

async fn sync_now(state: &ServerState) {
    let snapshot = state.dispatcher().sink().snapshot();
    state
        .shortcuts
        .sync_from_automation_async(
            &snapshot.automation,
            snapshot.session_revision,
            snapshot.revision,
            false,
        )
        .await;
}

#[derive(Deserialize)]
struct MacroInput {
    id: Option<Uuid>,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    category: InputCategory,
    #[serde(default)]
    allow_concurrent: bool,
    #[serde(default)]
    steps: Vec<MacroStep>,
}

async fn list_macros(State(state): State<Arc<ServerState>>) -> Response {
    let snapshot = state.dispatcher().sink().snapshot();
    let runtime = state.shortcuts.macro_runtime_status();
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "macros": snapshot.automation.macros,
            "runtime": runtime,
        })),
    )
        .into_response()
}

async fn upsert_macro(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    if !has_json_content_type(request.headers()) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let result = async {
        let input: MacroInput = decode(&body(&state, request).await?)?;
        let id = input.id.unwrap_or_else(Uuid::new_v4);
        let macro_def = MacroDefinition {
            id,
            name: input.name,
            description: input.description,
            category: input.category,
            allow_concurrent: input.allow_concurrent,
            steps: input.steps,
        };
        let outcome = state
            .dispatcher()
            .execute_core(CoreCommand::UpsertMacro { macro_def })
            .await?;
        sync_now(&state).await;
        Ok::<_, ApiError>((id, outcome))
    }
    .await;
    match result {
        Ok((id, outcome)) => Json(json!({
            "ok": true,
            "id": id,
            "revision": outcome.revision,
            "events": outcome.events,
        }))
        .into_response(),
        Err(err) => error(&err, HttpErrorMode::StrictSemantic, true),
    }
}

async fn delete_macro(State(state): State<Arc<ServerState>>, Path(id): Path<String>) -> Response {
    let Ok(id) = Uuid::parse_str(&id) else {
        return error(
            &ApiError::invalid("id", "expected a UUID"),
            HttpErrorMode::StrictSemantic,
            true,
        );
    };
    let exists = state
        .dispatcher()
        .sink()
        .snapshot()
        .automation
        .macros
        .iter()
        .any(|m| m.id == id);
    if !exists {
        return json_error(
            StatusCode::NOT_FOUND,
            "MacroNotFound",
            "macro not found",
            None,
        );
    }
    match state
        .dispatcher()
        .execute_core(CoreCommand::RemoveMacro { id })
        .await
    {
        Ok(_) => {
            sync_now(&state).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => error(&err, HttpErrorMode::StrictSemantic, true),
    }
}

async fn run_macro(State(state): State<Arc<ServerState>>, Path(id): Path<String>) -> Response {
    let Ok(id) = Uuid::parse_str(&id) else {
        return error(
            &ApiError::invalid("id", "expected a UUID"),
            HttpErrorMode::StrictSemantic,
            true,
        );
    };
    sync_now(&state).await;
    match state.shortcuts.run_macro(id) {
        Ok(()) => Json(json!({
            "ok": true,
            "id": id,
            "runtime": state.shortcuts.macro_runtime_status(),
        }))
        .into_response(),
        Err(err) => error(&err, HttpErrorMode::StrictSemantic, true),
    }
}

async fn stop_macro(State(state): State<Arc<ServerState>>, Path(id): Path<String>) -> Response {
    let Ok(id) = Uuid::parse_str(&id) else {
        return error(
            &ApiError::invalid("id", "expected a UUID"),
            HttpErrorMode::StrictSemantic,
            true,
        );
    };
    let stopped = state.shortcuts.stop_macro(id);
    Json(json!({
        "ok": true,
        "id": id,
        "stopped": stopped,
        "runtime": state.shortcuts.macro_runtime_status(),
    }))
    .into_response()
}

async fn stop_all_macros(State(state): State<Arc<ServerState>>) -> Response {
    let stopped = state.shortcuts.stop_all_macros();
    Json(json!({
        "ok": true,
        "stopped": stopped,
        "runtime": state.shortcuts.macro_runtime_status(),
    }))
    .into_response()
}

async fn list_activators(State(state): State<Arc<ServerState>>) -> Response {
    let snapshot = state.dispatcher().sink().snapshot();
    let rules: Vec<crate::shortcuts::ActivatorRule> = snapshot
        .automation
        .activators
        .iter()
        .cloned()
        .filter_map(|rule| crate::shortcuts::ActivatorRule::try_from(rule).ok())
        .collect();
    ([(header::CACHE_CONTROL, "no-store")], Json(rules)).into_response()
}

async fn upsert_activator(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    if !has_json_content_type(request.headers()) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let result = async {
        let bytes = body(&state, request).await?;
        let rule: PersistedActivatorRule = if let Ok(persisted) = decode(&bytes) {
            persisted
        } else {
            let api_rule: crate::shortcuts::ActivatorRule = decode(&bytes)?;
            api_rule.into()
        };
        let outcome = state
            .dispatcher()
            .execute_core(CoreCommand::UpsertAutomationActivator { rule: rule.clone() })
            .await?;
        sync_now(&state).await;
        Ok::<_, ApiError>((rule, outcome))
    }
    .await;
    match result {
        Ok((rule, outcome)) => Json(json!({
            "ok": true,
            "id": rule.id,
            "rule": rule,
            "revision": outcome.revision,
            "events": outcome.events,
        }))
        .into_response(),
        Err(err) => error(&err, HttpErrorMode::StrictSemantic, true),
    }
}

async fn delete_activator(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    let Ok(id) = Uuid::parse_str(&id) else {
        return error(
            &ApiError::invalid("id", "expected a UUID"),
            HttpErrorMode::StrictSemantic,
            true,
        );
    };
    let exists = state
        .dispatcher()
        .sink()
        .snapshot()
        .automation
        .activators
        .iter()
        .any(|r| r.id == id);
    if !exists {
        return json_error(
            StatusCode::NOT_FOUND,
            "ActivatorNotFound",
            "activator not found",
            None,
        );
    }
    match state
        .dispatcher()
        .execute_core(CoreCommand::RemoveAutomationActivator { id })
        .await
    {
        Ok(_) => {
            sync_now(&state).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => error(&err, HttpErrorMode::StrictSemantic, true),
    }
}

async fn get_midi_osc(State(state): State<Arc<ServerState>>) -> Response {
    let snapshot = state.dispatcher().sink().snapshot();
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "settings": snapshot.automation.midi_osc,
            "midi_devices": state.shortcuts.midi_devices(),
            "osc_bound_addr": state.shortcuts.osc_bound_addr().map(|a| a.to_string()),
            "last_midi": state.shortcuts.last_midi_inbound(),
            "last_osc": state.shortcuts.last_osc_inbound(),
            "backend_status": state.shortcuts.backend_apply_status(),
        })),
    )
        .into_response()
}

async fn set_midi_osc(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    if !has_json_content_type(request.headers()) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let result = async {
        let settings: MidiOscSettings = decode(&body(&state, request).await?)?;
        let outcome = state
            .dispatcher()
            .execute_core(CoreCommand::SetMidiOscSettings { settings })
            .await?;
        sync_now(&state).await;
        Ok::<_, ApiError>(outcome)
    }
    .await;
    match result {
        Ok(outcome) => {
            let snapshot = state.dispatcher().sink().snapshot();
            Json(json!({
                "ok": true,
                "revision": outcome.revision,
                "events": outcome.events,
                "settings": snapshot.automation.midi_osc,
                "midi_devices": state.shortcuts.midi_devices(),
                "osc_bound_addr": state.shortcuts.osc_bound_addr().map(|a| a.to_string()),
                "backend_status": state.shortcuts.backend_apply_status(),
            }))
            .into_response()
        }
        Err(err) => error(&err, HttpErrorMode::StrictSemantic, true),
    }
}

async fn rescan_midi(State(state): State<Arc<ServerState>>) -> Response {
    let inventory = state.shortcuts.rescan_midi();
    Json(inventory).into_response()
}

pub(super) async fn list_shortcuts(
    State(state): State<Arc<ServerState>>,
) -> Json<Vec<ShortcutRule>> {
    let snapshot = state.dispatcher().sink().snapshot();
    Json(
        snapshot
            .automation
            .shortcuts
            .iter()
            .cloned()
            .map(ShortcutRule::from)
            .collect(),
    )
}

pub(super) async fn upsert_shortcut(
    State(state): State<Arc<ServerState>>,
    request: Request,
) -> Response {
    if !has_json_content_type(request.headers()) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let result = async {
        let rule: ShortcutRule = decode(&body(&state, request).await?)?;
        crate::shortcuts::validate_shortcut_rule(&rule)?;
        if !crate::functions::function_catalog()
            .iter()
            .any(|entry| entry.name.eq_ignore_ascii_case(&rule.action.function))
        {
            return Err(ApiError::UnknownFunction(rule.action.function));
        }
        let persisted = openmix_core::PersistedShortcutRule::from(rule.clone());
        let _ = state
            .dispatcher()
            .execute_core(CoreCommand::UpsertAutomationShortcut { rule: persisted })
            .await?;
        sync_now(&state).await;
        Ok::<_, ApiError>(rule)
    }
    .await;
    match result {
        Ok(rule) => Json(rule).into_response(),
        Err(err) => error(&err, HttpErrorMode::StrictSemantic, true),
    }
}

pub(super) async fn delete_shortcut(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    let Ok(id) = Uuid::parse_str(&id) else {
        return error(
            &ApiError::invalid("id", "expected a UUID"),
            HttpErrorMode::StrictSemantic,
            true,
        );
    };
    let exists = state
        .dispatcher()
        .sink()
        .snapshot()
        .automation
        .shortcuts
        .iter()
        .any(|r| r.id == id);
    if !exists {
        return json_error(
            StatusCode::NOT_FOUND,
            "ShortcutNotFound",
            "shortcut not found",
            None,
        );
    }
    match state
        .dispatcher()
        .execute_core(CoreCommand::RemoveAutomationShortcut { id })
        .await
    {
        Ok(_) => {
            sync_now(&state).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => error(&err, HttpErrorMode::StrictSemantic, true),
    }
}
