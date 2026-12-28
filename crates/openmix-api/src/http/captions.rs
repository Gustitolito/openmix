use super::{
    ecosystem::{read, reply},
    replay::dispatch,
};
use crate::server::ServerState;
use axum::{
    Router,
    extract::{Request, State},
    response::Response,
    routing::{get, post},
};
use openmix_core::CoreCommand;
use serde::Deserialize;
use std::sync::Arc;

pub(super) fn routes() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/api/v1/captions", get(status))
        .route("/api/v1/captions/config", post(config))
        .route("/api/v1/captions/text", post(text))
        .route("/api/v1/captions/clear", post(clear))
}
async fn status(State(state): State<Arc<ServerState>>) -> Response {
    reply(Ok(&state.dispatcher().sink().snapshot().captions))
}
async fn config(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    dispatch(
        &state,
        read(&state, request, None)
            .await
            .map(|config| CoreCommand::SetCaptionConfig { config }),
    )
    .await
}
#[derive(Deserialize)]
struct CaptionRequest {
    text: String,
    is_final: Option<bool>,
    speaker: Option<String>,
}
async fn text(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    dispatch(
        &state,
        read(&state, request, None)
            .await
            .map(|t: CaptionRequest| CoreCommand::PushCaptionText {
                text: t.text,
                is_final: t.is_final.unwrap_or(true),
                speaker: t.speaker,
            }),
    )
    .await
}
async fn clear(State(state): State<Arc<ServerState>>) -> Response {
    dispatch(&state, Ok(CoreCommand::ClearCaptions)).await
}
