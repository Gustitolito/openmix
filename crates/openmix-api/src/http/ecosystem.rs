use std::{sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::stream;
use openmix_core::{AudioBusId, CoreCommand, MultiviewConfig};
use serde::Deserialize;
use serde::{Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;

use crate::{
    ApiError, ExternalOutputRequest, HttpErrorMode, VirtualCameraConfig, server::ServerState,
};

pub(super) fn routes() -> Router<Arc<ServerState>> {
    Router::new()
        .merge(super::ptz::routes())
        .merge(super::browser::routes())
        .route(
            "/api/v1/outputs/virtual-camera",
            get(status).post(configure),
        )
        .route("/api/v1/outputs/virtual-camera/stream.mjpeg", get(mjpeg))
        .route(
            "/api/v1/outputs/external",
            get(external_status).post(configure_external),
        )
        .route(
            "/api/v1/outputs/multiview",
            get(multiview).post(set_multiview),
        )
        .route(
            "/api/v1/outputs/dual-canvas",
            get(dual_canvas).post(set_dual_canvas),
        )
        .route(
            "/api/v1/outputs/dual-canvas/framing/{input}",
            post(framing).delete(framing),
        )
        .route("/api/v1/outputs/iso/audio-buses", post(set_iso_audio_buses))
        .route("/api/v1/plugins", get(plugins))
        .route("/api/v1/plugins/rescan", post(rescan))
        .route("/api/v1/audio/applications", get(applications))
}

pub(super) async fn read<T: DeserializeOwned>(
    state: &ServerState,
    request: Request,
    empty: Option<T>,
) -> Result<T, ApiError> {
    let json = super::has_json_content_type(request.headers());
    let bytes = super::body(state, request).await?;
    if bytes.is_empty()
        && let Some(value) = empty
    {
        return Ok(value);
    }
    if !json {
        return Err(ApiError::UnsupportedMediaType);
    }
    serde_json::from_slice(&bytes).map_err(|_| ApiError::invalid("body", "invalid request JSON"))
}

pub(super) fn reply<T: Serialize>(result: Result<T, ApiError>) -> Response {
    match result {
        Ok(value) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Err(err) => super::error(&err, HttpErrorMode::StrictSemantic, true),
    }
}

async fn dual_canvas(State(state): State<Arc<ServerState>>) -> Response {
    reply(Ok(&state
        .dispatcher()
        .sink()
        .snapshot()
        .outputs
        .dual_canvas))
}

async fn set_dual_canvas(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    super::replay::dispatch(
        &state,
        read(&state, request, None)
            .await
            .map(|config| CoreCommand::SetDualCanvasConfig { config }),
    )
    .await
}

async fn framing(
    State(state): State<Arc<ServerState>>,
    Path(selector): Path<String>,
    request: Request,
) -> Response {
    let command = async {
        let input = crate::functions::resolve_input(
            &state.dispatcher().sink().snapshot(),
            openmix_core::MixId::Main,
            &selector,
        )?;
        if request.method() == axum::http::Method::DELETE {
            Ok(CoreCommand::ClearDualCanvasInputFraming { input })
        } else {
            Ok(CoreCommand::SetDualCanvasInputFraming {
                input,
                framing: read(&state, request, None).await?,
            })
        }
    }
    .await;
    super::replay::dispatch(&state, command).await
}

async fn multiview(State(state): State<Arc<ServerState>>) -> Response {
    let snapshot = state.dispatcher().sink().snapshot();
    reply(Ok(&snapshot.outputs.multiview))
}

async fn set_multiview(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    super::titles::execute(
        &state,
        read::<MultiviewConfig>(&state, request, None)
            .await
            .map(|config| CoreCommand::SetMultiviewConfig { config }),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IsoAudioBuses {
    #[serde(default)]
    audio_buses: Vec<AudioBusId>,
    #[serde(default)]
    per_input_audio_buses: BTreeMap<String, Vec<AudioBusId>>,
}

async fn set_iso_audio_buses(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    super::titles::execute(
        &state,
        read::<IsoAudioBuses>(&state, request, None)
            .await
            .map(|body| CoreCommand::SetIsoAudioBuses {
                audio_buses: body.audio_buses,
                per_input_audio_buses: body.per_input_audio_buses,
            }),
    )
    .await
}

async fn status(State(state): State<Arc<ServerState>>) -> Response {
    reply(Ok(state.dispatcher().sink().virtual_camera_status()))
}

async fn configure(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    reply(
        async {
            let config = read::<VirtualCameraConfig>(&state, request, None).await?;
            let _guard = state.dispatcher().mutation_guard().await?;
            let sink = state.dispatcher().sink();
            sink.configure_virtual_camera(config).await?;
            Ok(sink.virtual_camera_status())
        }
        .await,
    )
}

async fn external_status(State(state): State<Arc<ServerState>>) -> Response {
    reply(Ok(state.dispatcher().sink().external_output_status()))
}

async fn configure_external(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    reply(
        async {
            let request = read::<ExternalOutputRequest>(&state, request, None).await?;
            let _guard = state.dispatcher().mutation_guard().await?;
            let sink = state.dispatcher().sink();
            sink.configure_external_output(request).await?;
            Ok(sink.external_output_status())
        }
        .await,
    )
}

async fn mjpeg(State(state): State<Arc<ServerState>>) -> Response {
    if !state.dispatcher().sink().virtual_camera_status().active {
        return StatusCode::CONFLICT.into_response();
    }
    let mut interval = tokio::time::interval(Duration::from_millis(100));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let frames = stream::unfold(
        (state, interval, None),
        |(state, mut interval, mut last)| async move {
            loop {
                tokio::select! {
                    biased;
                    () = state.shutdown.cancelled() => return None,
                    _ = interval.tick() => {}
                }
                let sink = state.dispatcher().sink();
                if !sink.virtual_camera_status().active {
                    return None;
                }
                let snapshot = tokio::select! {
                    biased;
                    () = state.shutdown.cancelled() => return None,
                    snapshot = sink.virtual_camera_latest_jpeg(last) => snapshot,
                };
                if let Some((sequence, jpeg)) = snapshot {
                    if !sink.virtual_camera_status().active {
                        return None;
                    }
                    last = Some(sequence);
                    let header = format!(
                        "--openmixframe\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                        jpeg.len()
                    );
                    let mut part = Vec::with_capacity(header.len() + jpeg.len() + 2);
                    part.extend_from_slice(header.as_bytes());
                    part.extend_from_slice(&jpeg);
                    part.extend_from_slice(b"\r\n");
                    return Some((
                        Ok::<_, std::convert::Infallible>(Bytes::from(part)),
                        (state, interval, last),
                    ));
                }
            }
        },
    );
    (
        [
            (
                header::CONTENT_TYPE,
                "multipart/x-mixed-replace; boundary=openmixframe",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(frames),
    )
        .into_response()
}

async fn plugins(State(state): State<Arc<ServerState>>) -> Response {
    reply(Ok(state.dispatcher().sink().plugin_status()))
}

async fn rescan(State(state): State<Arc<ServerState>>) -> Response {
    reply(state.dispatcher().sink().rescan_plugins().await)
}

async fn applications(State(state): State<Arc<ServerState>>) -> Response {
    reply(Ok(state.dispatcher().sink().audio_applications().await))
}
