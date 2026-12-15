use std::sync::Arc;

use axum::{
    Router,
    extract::{Path, Request, State},
    response::Response,
    routing::post,
};
use openmix_core::{
    BrowserKeyEvent, BrowserMouseEvent, InputId, InputSourceConfig, MixId, StudioSnapshot,
    WebBrowserConfig,
};
use openmix_video::VideoCommand;
use serde::Deserialize;
use serde_json::json;

use super::ecosystem::{read, reply};
use crate::{ApiError, functions::resolve_input, server::ServerState};

pub(super) fn routes() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/api/v1/browser/{input}/reload", post(reload))
        .route("/api/v1/browser/{input}/navigate", post(navigate))
        .route("/api/v1/browser/{input}/css", post(css))
        .route("/api/v1/browser/{input}/interact", post(interact))
}

pub(crate) fn config(
    snapshot: &StudioSnapshot,
    id: InputId,
) -> Result<&WebBrowserConfig, ApiError> {
    match snapshot.input_by_id(id).map(|record| &record.source) {
        Some(InputSourceConfig::WebBrowser(config)) => Ok(config),
        _ => Err(ApiError::invalid("input", "expected a Web Browser input")),
    }
}

pub(crate) fn validate(config: &WebBrowserConfig) -> Result<(), ApiError> {
    config
        .validate()
        .map_err(|error| ApiError::BadRequest(error.to_string()))
}

async fn reload(State(state): State<Arc<ServerState>>, Path(input): Path<String>) -> Response {
    reply((|| {
        let sink = state.dispatcher().sink();
        let snapshot = sink.snapshot();
        let id = resolve_input(&snapshot, MixId::Main, &input)?;
        config(&snapshot, id)?;
        sink.dispatch_ecosystem_action(VideoCommand::BrowserReload { id })?;
        Ok(json!({"ok": true}))
    })())
}

#[derive(Deserialize)]
struct Navigate {
    url: String,
}
#[derive(Deserialize)]
struct Css {
    css: String,
}

async fn update(
    state: &ServerState,
    input: &str,
    edit: impl FnOnce(&mut WebBrowserConfig),
) -> Result<serde_json::Value, ApiError> {
    let dispatcher = state.dispatcher();
    let _guard = dispatcher.mutation_guard().await?;
    let snapshot = dispatcher.sink().snapshot();
    let id = resolve_input(&snapshot, MixId::Main, input)?;
    let mut config = config(&snapshot, id)?.clone();
    edit(&mut config);
    validate(&config)?;
    let outcome = dispatcher
        .dispatch(openmix_core::CoreCommand::UpdateWebBrowserConfig { id, config })
        .await?;
    Ok(json!({"ok": true, "revision": outcome.revision}))
}

async fn navigate(
    State(state): State<Arc<ServerState>>,
    Path(input): Path<String>,
    request: Request,
) -> Response {
    reply(
        async {
            let Navigate { url } = read(&state, request, None).await?;
            update(&state, &input, |config| config.url = url).await
        }
        .await,
    )
}

async fn css(
    State(state): State<Arc<ServerState>>,
    Path(input): Path<String>,
    request: Request,
) -> Response {
    reply(
        async {
            let Css { css } = read(&state, request, None).await?;
            update(&state, &input, |config| config.custom_css = css).await
        }
        .await,
    )
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Interaction {
    Mouse(BrowserMouseEvent),
    Key(BrowserKeyEvent),
}

async fn interact(
    State(state): State<Arc<ServerState>>,
    Path(input): Path<String>,
    request: Request,
) -> Response {
    reply(
        async {
            let event = read(&state, request, None).await?;
            let sink = state.dispatcher().sink();
            let snapshot = sink.snapshot();
            let id = resolve_input(&snapshot, MixId::Main, &input)?;
            config(&snapshot, id)?;
            sink.dispatch_ecosystem_action(match event {
                Interaction::Mouse(event) => VideoCommand::BrowserMouse { id, event },
                Interaction::Key(event) => VideoCommand::BrowserKey { id, event },
            })?;
            Ok(json!({"ok": true}))
        }
        .await,
    )
}
