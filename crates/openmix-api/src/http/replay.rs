use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use axum::{
    Json, Router,
    extract::{Path as RoutePath, Query, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use openmix_core::{
    CommandOutcome, CoreCommand as C, MAX_REPLAY_SPEED, MIN_REPLAY_SPEED, ReplayChannel,
    ReplayConfig, ReplayEventId,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;

use super::{body, decode, error, has_json_content_type};
use crate::{
    ApiError, HttpErrorMode, ReplayControlAction,
    auth::validate_sandboxed_path,
    replay_params::{bank_index, camera_index, channel_value},
    server::ServerState,
};

pub(super) fn routes() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/api/v1/history/undo", post(undo))
        .route("/api/v1/history/redo", post(redo))
        .route("/api/v1/replay", get(state))
        .route("/api/v1/replay/config", post(config))
        .route("/api/v1/replay/recording", post(recording))
        .route("/api/v1/replay/mark", post(mark))
        .route("/api/v1/replay/events", get(events))
        .route("/api/v1/replay/events/{id}", post(update).delete(remove))
        .route("/api/v1/replay/banks/{bank}/clear", post(clear))
        .route(
            "/api/v1/replay/channel/{channel}/transport",
            post(transport),
        )
        .route("/api/v1/replay/events/{id}/export", post(export))
}

async fn state(State(server): State<Arc<ServerState>>) -> impl IntoResponse {
    Json(&server.dispatcher().sink().snapshot().replay).into_response()
}

pub(super) async fn read<T: DeserializeOwned>(
    state: &ServerState,
    request: Request,
) -> Result<T, ApiError> {
    if !has_json_content_type(request.headers()) {
        return Err(ApiError::UnsupportedMediaType);
    }
    decode(&body(state, request).await?)
}

fn respond<T: IntoResponse>(result: Result<T, ApiError>) -> Response {
    match result {
        Ok(response) => response.into_response(),
        Err(err) => error(&err, HttpErrorMode::StrictSemantic, true),
    }
}

#[derive(serde::Serialize)]
struct Ack {
    ok: bool,
    revision: u64,
    events: Vec<openmix_core::StudioEvent>,
}

impl From<CommandOutcome> for Ack {
    fn from(outcome: CommandOutcome) -> Self {
        Self {
            ok: true,
            revision: outcome.revision,
            events: outcome.events,
        }
    }
}

fn ack(outcome: CommandOutcome) -> Json<Ack> {
    Json(outcome.into())
}

pub(super) async fn dispatch(state: &ServerState, command: Result<C, ApiError>) -> Response {
    respond(async { state.dispatcher().execute_core(command?).await.map(ack) }.await)
}

async fn undo(State(state): State<Arc<ServerState>>) -> Response {
    dispatch(&state, Ok(C::Undo)).await
}

async fn redo(State(state): State<Arc<ServerState>>) -> Response {
    dispatch(&state, Ok(C::Redo)).await
}

async fn config(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let command = read::<ReplayConfig>(&state, request)
        .await
        .map(|config| C::SetReplayConfig { config });
    dispatch(&state, command).await
}

#[derive(Deserialize)]
struct Recording {
    active: bool,
}

async fn recording(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let command = read::<Recording>(&state, request)
        .await
        .map(|body| C::SetReplayRecording {
            active: body.active,
        });
    dispatch(&state, command).await
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", tag = "action")]
enum Mark {
    In {
        at_ms: Option<u64>,
    },
    Out {
        at_ms: Option<u64>,
        #[serde(flatten)]
        options: MarkOptions,
    },
    LastSeconds {
        seconds: Option<u32>,
        #[serde(flatten)]
        options: MarkOptions,
    },
    Cancel,
}

#[derive(Deserialize)]
struct MarkOptions {
    name: Option<String>,
    bank: Option<u8>,
    camera: Option<u8>,
    speed: Option<f32>,
}

async fn mark(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    respond(
        async {
            let mark = read::<Mark>(&state, request).await?;
            let dispatcher = state.dispatcher();
            let _guard = dispatcher.mutation_guard().await?;
            let command = match mark {
                Mark::In { at_ms } => C::ReplayMarkIn { at_ms },
                Mark::Out { at_ms, options } => C::ReplayMarkOut {
                    at_ms,
                    name: options.name,
                    bank: options.bank.map(bank_index).transpose()?,
                    camera: options.camera.map(camera_index).transpose()?,
                    speed: options.speed,
                },
                Mark::LastSeconds { seconds, options } => C::ReplayMarkLastSeconds {
                    seconds: seconds.unwrap_or_else(|| {
                        dispatcher
                            .sink()
                            .snapshot()
                            .replay
                            .config
                            .default_clip_seconds
                    }),
                    name: options.name,
                    bank: options.bank.map(bank_index).transpose()?,
                    camera: options.camera.map(camera_index).transpose()?,
                    speed: options.speed,
                },
                Mark::Cancel => C::ReplayMarkCancel,
            };
            dispatcher.dispatch(command).await.map(ack)
        }
        .await,
    )
}

#[derive(Deserialize)]
struct EventFilter {
    bank: Option<String>,
}

fn parse_bank(raw: &str) -> Result<u8, ApiError> {
    bank_index(
        raw.parse()
            .map_err(|_| ApiError::invalid("bank", "expected 1..=8"))?,
    )
}

fn parse_event(raw: &str) -> Result<ReplayEventId, ApiError> {
    raw.parse()
        .map_err(|_| ApiError::invalid("id", "expected a replay event UUID"))
}

async fn events(
    State(state): State<Arc<ServerState>>,
    Query(filter): Query<EventFilter>,
) -> Response {
    respond((|| {
        let bank = filter.bank.as_deref().map(parse_bank).transpose()?;
        let snapshot = state.dispatcher().sink().snapshot();
        let events: Vec<_> = snapshot
            .replay
            .events
            .iter()
            .filter(|event| bank.is_none_or(|bank| event.bank == bank))
            .collect();
        Ok(Json(events).into_response())
    })())
}

#[derive(Deserialize)]
struct Update {
    name: Option<String>,
    bank: Option<u8>,
    mark_in_ms: Option<u64>,
    mark_out_ms: Option<u64>,
    #[serde(alias = "camera")]
    default_camera: Option<u8>,
    speed: Option<f32>,
    favorite: Option<bool>,
}

async fn update(
    State(state): State<Arc<ServerState>>,
    RoutePath(id): RoutePath<String>,
    request: Request,
) -> Response {
    let command = async {
        let id = parse_event(&id)?;
        let update = read::<Update>(&state, request).await?;
        Ok(C::UpdateReplayEvent {
            id,
            name: update.name,
            bank: update.bank.map(bank_index).transpose()?,
            mark_in_ms: update.mark_in_ms,
            mark_out_ms: update.mark_out_ms,
            default_camera: update.default_camera.map(camera_index).transpose()?,
            speed: update.speed,
            favorite: update.favorite,
        })
    }
    .await;
    dispatch(&state, command).await
}

async fn remove(
    State(state): State<Arc<ServerState>>,
    RoutePath(id): RoutePath<String>,
) -> Response {
    dispatch(
        &state,
        parse_event(&id).map(|id| C::RemoveReplayEvent { id }),
    )
    .await
}

async fn clear(
    State(state): State<Arc<ServerState>>,
    RoutePath(bank): RoutePath<String>,
) -> Response {
    dispatch(
        &state,
        parse_bank(&bank).map(|bank| C::ClearReplayBank { bank }),
    )
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", tag = "action")]
enum Transport {
    Play,
    Pause,
    Toggle,
    Stop {
        #[serde(default)]
        return_to_live: bool,
    },
    Seek {
        position_ms: u64,
    },
    JumpRelative {
        delta_ms: i64,
    },
    StepFrames {
        delta_frames: i32,
    },
    Live,
    Speed {
        speed: f32,
    },
    Camera {
        camera: u8,
    },
    Loop {
        enabled: bool,
    },
    QuadView {
        enabled: bool,
    },
    PlayEvent {
        event_id: ReplayEventId,
        camera: Option<u8>,
        speed: Option<f32>,
        #[serde(default)]
        to_air: bool,
    },
    PlayLast {
        camera: Option<u8>,
        speed: Option<f32>,
        #[serde(default)]
        to_air: bool,
    },
    PlayBank {
        bank: u8,
        #[serde(default)]
        to_air: bool,
    },
    ToAir,
    ReturnToLive,
}

impl Transport {
    fn command(self, channel: ReplayChannel) -> Result<C, ApiError> {
        Ok(match self {
            Self::Play => C::ReplayChannelPlay { channel },
            Self::Pause => C::ReplayChannelPause { channel },
            Self::Toggle => C::ReplayChannelTogglePlayPause { channel },
            Self::Stop { return_to_live } => C::ReplayChannelStop {
                channel,
                return_to_live,
            },
            Self::Seek { position_ms } => C::ReplayChannelSeek {
                channel,
                position_ms,
            },
            Self::JumpRelative { delta_ms } => C::ReplayChannelJumpRelative { channel, delta_ms },
            Self::StepFrames { delta_frames } => C::ReplayChannelStepFrames {
                channel,
                delta_frames,
            },
            Self::Live => C::ReplayChannelGoLive { channel },
            Self::Speed { speed } => C::ReplayChannelSetSpeed { channel, speed },
            Self::Camera { camera } => C::ReplayChannelSelectCamera {
                channel,
                camera: camera_index(camera)?,
            },
            Self::QuadView { enabled } => C::ReplaySetQuadView { channel, enabled },
            Self::Loop { enabled } => C::ReplayChannelSetLoop { channel, enabled },
            Self::PlayEvent {
                event_id,
                camera,
                speed,
                to_air,
            } => C::ReplayPlayEvent {
                channel,
                event_id,
                camera: camera.map(camera_index).transpose()?,
                speed,
                to_air,
            },
            Self::PlayLast {
                camera,
                speed,
                to_air,
            } => C::ReplayPlayLastEvent {
                channel,
                camera: camera.map(camera_index).transpose()?,
                speed,
                to_air,
            },
            Self::PlayBank { bank, to_air } => C::ReplayPlayBank {
                channel,
                bank: bank_index(bank)?,
                to_air,
            },
            Self::ToAir => C::ReplayTransitionToAir { channel },
            Self::ReturnToLive => C::ReplayReturnToLive { channel },
        })
    }
}

async fn transport(
    State(state): State<Arc<ServerState>>,
    RoutePath(channel): RoutePath<String>,
    request: Request,
) -> Response {
    let command = async {
        let channel = channel_value(&channel)?;
        read::<Transport>(&state, request).await?.command(channel)
    }
    .await;
    dispatch(&state, command).await
}

#[derive(Deserialize)]
struct Export {
    output_path: String,
    camera: Option<u8>,
    speed: Option<f32>,
}

async fn export(
    State(state): State<Arc<ServerState>>,
    RoutePath(id): RoutePath<String>,
    request: Request,
) -> Response {
    respond(
        async {
            let event_id = parse_event(&id)?;
            let export = read::<Export>(&state, request).await?;
            let dispatcher = state.dispatcher();
            let _guard = dispatcher.mutation_guard().await?;
            let snapshot = dispatcher.sink().snapshot();
            let replay = &snapshot.replay;
            let event = replay
                .events
                .iter()
                .find(|event| event.id == event_id)
                .ok_or_else(|| ApiError::invalid("id", "unknown replay event"))?;
            let camera = export
                .camera
                .map(camera_index)
                .transpose()?
                .unwrap_or(event.default_camera);
            if event.enabled_cameras.get(usize::from(camera)) != Some(&true) {
                return Err(ApiError::range(
                    "camera",
                    "camera unavailable for replay event",
                ));
            }
            let speed = export.speed.unwrap_or(event.speed);
            if !(MIN_REPLAY_SPEED..=MAX_REPLAY_SPEED).contains(&speed) {
                return Err(ApiError::range("speed", "expected 0.10..=1.00"));
            }
            let directory = replay.config.storage_directory.clone();
            let output_path =
                tokio::task::spawn_blocking(move || export_path(&export.output_path, &directory))
                    .await
                    .map_err(|err| ApiError::Io(err.to_string()))??;
            dispatcher
                .sink()
                .dispatch_replay_action(ReplayControlAction::ExportClip {
                    event_id,
                    camera,
                    speed,
                    output_path,
                })?;
            Ok((StatusCode::ACCEPTED, Json(json!({"ok":true}))))
        }
        .await,
    )
}

fn export_path(raw: &str, directory: &str) -> Result<PathBuf, ApiError> {
    let path = Path::new(raw);
    if raw.split(['/', '\\']).any(|part| part == "..")
        || path.components().any(|component| {
            cfg!(windows)
                && matches!(component, Component::Normal(name)
            if name.to_str().is_some_and(|name| name.contains(':') || name.ends_with([' ', '.'])))
        })
    {
        return Err(ApiError::ForbiddenPath(raw.into()));
    }
    if !path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["mp4", "mkv", "mov"]
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        })
    {
        return Err(ApiError::invalid(
            "output_path",
            "expected .mp4, .mkv or .mov",
        ));
    }
    let path = validate_sandboxed_path(raw, (!directory.is_empty()).then(|| Path::new(directory)))?;
    // Pass a filesystem path to the encoder even for filenames that resemble protocol URLs.
    Ok(std::path::absolute(path)?)
}
