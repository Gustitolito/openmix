//! Broadcast audio controls. All persisted mutations go through the studio actor.
#![forbid(unsafe_code)]
use super::{
    ecosystem::reply,
    replay::{dispatch, read},
};
use crate::{ApiError, functions::resolve_input, server::ServerState};
use axum::{
    Router,
    extract::{Path, Request, State},
    response::Response,
    routing::{get, post},
};
use openmix_core::{
    AudioBusId, AudioDspConfig, AudioDspPresetKind, AudioDuckEndpoint, AutoDuckConfig,
    CoreCommand as C, LoudnessTargetConfig, MixId,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
type Server = Arc<ServerState>;
pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route(
            "/api/v1/audio/dsp/input/{input}",
            get(input).post(set_input),
        )
        .route("/api/v1/audio/dsp/bus/{bus}", get(bus).post(set_bus))
        .route("/api/v1/audio/dsp/preset", post(preset))
        .route("/api/v1/audio/ducking", get(ducking).post(set_ducking))
        .route("/api/v1/audio/ducking/enabled", post(enabled))
        .route(
            "/api/v1/audio/loudness-target",
            get(target).post(set_target),
        )
        .route("/api/v1/audio/loudness/reset", post(reset))
}
async fn input(State(s): State<Server>, Path(key): Path<String>) -> Response {
    let snapshot = s.dispatcher().sink().snapshot();
    reply(resolve_input(&snapshot, MixId::Main, &key).and_then(|id| {
        let input = snapshot
            .input_by_id(id)
            .ok_or(ApiError::InputNotFound(key))?;
        Ok(json!({"input_id":id,"dsp":input.audio.dsp}))
    }))
}
async fn set_input(State(s): State<Server>, Path(key): Path<String>, req: Request) -> Response {
    let cmd = read::<AudioDspConfig>(&s, req).await.and_then(|dsp| {
        let id = resolve_input(&s.dispatcher().sink().snapshot(), MixId::Main, &key)?;
        Ok(C::SetInputAudioDsp { id, dsp })
    });
    dispatch(&s, cmd).await
}
fn bus_id(key: &str) -> Result<AudioBusId, ApiError> {
    AudioBusId::from_wire_token(key)
        .ok_or_else(|| ApiError::invalid("bus", "expected master, M or A..G"))
}
async fn bus(State(s): State<Server>, Path(key): Path<String>) -> Response {
    reply(
        bus_id(&key).map(
            |bus| json!({"bus":bus,"dsp":s.dispatcher().sink().snapshot().audio.bus(bus).dsp}),
        ),
    )
}
async fn set_bus(State(s): State<Server>, Path(key): Path<String>, req: Request) -> Response {
    let cmd = read::<AudioDspConfig>(&s, req).await.and_then(|dsp| {
        Ok(C::SetBusDsp {
            bus: bus_id(&key)?,
            dsp,
        })
    });
    dispatch(&s, cmd).await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preset {
    target: AudioDuckEndpoint,
    preset: AudioDspPresetKind,
}
async fn preset(State(s): State<Server>, req: Request) -> Response {
    let cmd = read::<Preset>(&s, req)
        .await
        .map(|Preset { target, preset }| match target {
            AudioDuckEndpoint::Input(id) => C::ApplyInputAudioDspPreset { id, preset },
            AudioDuckEndpoint::Bus(bus) => C::ApplyBusAudioDspPreset { bus, preset },
        });
    dispatch(&s, cmd).await
}
async fn ducking(State(s): State<Server>) -> Response {
    reply(Ok(&s.dispatcher().sink().snapshot().audio.ducking))
}
async fn set_ducking(State(s): State<Server>, req: Request) -> Response {
    let cmd = read::<AutoDuckConfig>(&s, req)
        .await
        .map(|config| C::SetAudioDuckingConfig { config });
    dispatch(&s, cmd).await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enabled {
    enabled: bool,
}
async fn enabled(State(s): State<Server>, req: Request) -> Response {
    let cmd = read::<Enabled>(&s, req)
        .await
        .map(|body| C::SetAudioDuckingEnabled {
            enabled: body.enabled,
        });
    dispatch(&s, cmd).await
}
async fn target(State(s): State<Server>) -> Response {
    let sink = s.dispatcher().sink();
    reply(Ok(
        json!({"target":sink.snapshot().audio.loudness_target,"current":sink.meters().master_loudness}),
    ))
}
async fn set_target(State(s): State<Server>, req: Request) -> Response {
    let cmd = read::<LoudnessTargetConfig>(&s, req)
        .await
        .map(|target| C::SetLoudnessTarget { target });
    dispatch(&s, cmd).await
}
async fn reset(State(s): State<Server>) -> Response {
    reply(
        s.dispatcher()
            .sink()
            .reset_loudness()
            .map(|()| json!({"ok":true})),
    )
}
