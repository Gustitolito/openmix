//! Operator rundown. All mutations go through the same control queue as the desktop.
use super::titles::{execute, read};
use crate::{ApiError, server::ServerState};
use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use openmix_core::{CoreCommand as C, CueId, RundownCue};
use serde::Deserialize;
use std::sync::Arc;

pub(super) fn routes() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/api/v1/rundown", get(snapshot))
        .route("/api/v1/rundown/cues", post(add))
        .route("/api/v1/rundown/cues/{id}", post(update).delete(remove))
        .route("/api/v1/rundown/{action}", post(control))
}

async fn snapshot(State(state): State<Arc<ServerState>>) -> Response {
    let snapshot = state.dispatcher().sink().snapshot();
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(&snapshot.rundown),
    )
        .into_response()
}

#[derive(Deserialize)]
struct Create {
    cue: RundownCue,
    insert_at: Option<usize>,
}

async fn add(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    execute(
        &state,
        read::<Create>(&state, request)
            .await
            .map(|body| C::RundownAddCue {
                cue: body.cue,
                insert_at: body.insert_at,
            }),
    )
    .await
}

fn parse(raw: &str) -> Result<CueId, ApiError> {
    raw.parse()
        .map(CueId)
        .map_err(|_| ApiError::invalid("id", "expected cue UUID"))
}

async fn update(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let cmd = read::<RundownCue>(&state, request).await.and_then(|cue| {
        if cue.id != parse(&id)? {
            return Err(ApiError::invalid("id", "cue ID mismatch"));
        }
        Ok(C::RundownUpdateCue { cue })
    });
    execute(&state, cmd).await
}

async fn remove(State(state): State<Arc<ServerState>>, Path(id): Path<String>) -> Response {
    execute(
        &state,
        parse(&id).map(|cue_id| C::RundownRemoveCue { cue_id }),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    cue_id: Option<CueId>,
    enabled: Option<bool>,
    new_index: Option<usize>,
}

impl Control {
    fn command(self, action: &str) -> Result<C, ApiError> {
        let id = || {
            self.cue_id
                .ok_or_else(|| ApiError::invalid("cue_id", "required"))
        };
        Ok(match action {
            "hold" => self
                .enabled
                .map_or(C::RundownToggleHold, |held| C::RundownSetHold { held }),
            "auto-advance" => self.enabled.map_or(C::RundownToggleAutoAdvance, |enabled| {
                C::RundownSetAutoAdvance { enabled }
            }),
            "skip" => C::RundownSkip {
                cue_id: self.cue_id,
            },
            "unskip" => C::RundownSetCueSkipped {
                cue_id: id()?,
                skipped: false,
            },
            "select-next" => C::RundownSelectNext { cue_id: id()? },
            "jump-and-go" => C::RundownJumpAndGo { cue_id: id()? },
            "reorder" => C::RundownReorderCue {
                cue_id: id()?,
                new_index: self
                    .new_index
                    .ok_or_else(|| ApiError::invalid("new_index", "required"))?,
            },
            _ => return Err(ApiError::invalid("action", "unknown rundown action")),
        })
    }
}

async fn control(
    State(state): State<Arc<ServerState>>,
    Path(action): Path<String>,
    request: Request,
) -> Response {
    let command = match action.as_str() {
        "go" => Ok(C::RundownGo),
        "stop" => Ok(C::RundownStop),
        _ => read::<Control>(&state, request)
            .await
            .and_then(|opts| opts.command(&action)),
    };
    execute(&state, command).await
}
