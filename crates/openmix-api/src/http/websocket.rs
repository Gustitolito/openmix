use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket, close_code},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use openmix_core::{AudioMeterFrame, StudioEvent, StudioEventKind};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::broadcast,
    time::{self, Instant, MissedTickBehavior},
};

use super::{core_command, named_params};
use crate::{
    API_CONTRACT_VERSION, API_MAJOR_VERSION, ApiError,
    outbound::{self, Outbound, OutboundReader, WRITE_TIMEOUT},
    server::ServerState,
    shortcuts::TriggerSource,
};

pub(super) async fn upgrade(
    State(state): State<Arc<ServerState>>,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(permit) = state.admit(true) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    ws.max_message_size(state.config.max_http_body_bytes)
        .max_frame_size(state.config.max_http_body_bytes)
        .max_write_buffer_size(1_048_576)
        .protocols(["openmix-v1"])
        .on_upgrade(move |socket| async move {
            let tasks = state.sessions.clone();
            let task = tasks.spawn(async move {
                let _permit = permit;
                session(socket, &state).await;
            });
            let _ = task.await;
        })
}

#[derive(Debug)]
struct Streams {
    events: bool,
    tally: bool,
    meters: bool,
}

impl Default for Streams {
    fn default() -> Self {
        Self {
            events: true,
            tally: true,
            meters: true,
        }
    }
}

fn timer(ms: u64) -> time::Interval {
    let period = Duration::from_millis(ms.clamp(16, 1000));
    let mut timer = time::interval_at(Instant::now() + period, period);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    timer
}

async fn send(outbound: &Outbound<Message>, frame: Value, state: &ServerState) -> bool {
    outbound
        .send(Message::Text(frame.to_string().into()), &state.shutdown)
        .await
}

async fn snapshot(
    outbound: &Outbound<Message>,
    state: &ServerState,
    initial: bool,
) -> Option<(u64, String, Arc<AudioMeterFrame>)> {
    let sink = state.dispatcher().sink();
    let snapshot = sink.snapshot();
    let meters = sink.meters();
    let mut frame = json!({
        "type": "snapshot", "version": env!("CARGO_PKG_VERSION"), "revision": snapshot.revision,
        "snapshot": snapshot, "meters": meters,
    });
    if initial {
        // The initial snapshot is also the hello handshake for existing clients.
        frame["hello"] = json!({
            "type": "hello", "api_version": API_CONTRACT_VERSION, "api_major": API_MAJOR_VERSION,
        });
    }
    send(outbound, frame, state)
        .await
        .then(|| (snapshot.revision, snapshot.tally_string(), meters))
}

async fn session(socket: WebSocket, state: &ServerState) {
    let (writer, reader) = socket.split();
    let (outbound, queued) = outbound::channel(256);
    let mut writer = std::pin::pin!(transmit(writer, queued, state));
    tokio::select! {
        () = &mut writer => {}
        () = produce(reader, outbound, state) => { writer.await; }
    }
}

async fn transmit(
    mut writer: SplitSink<WebSocket, Message>,
    mut queued: OutboundReader<Message>,
    state: &ServerState,
) {
    loop {
        let message = tokio::select! {
            biased;
            () = state.shutdown.cancelled() => break,
            message = queued.recv() => message,
        };
        let Some(message) = message else {
            break;
        };
        tokio::select! {
            biased;
            () = state.shutdown.cancelled() => break,
            result = time::timeout(WRITE_TIMEOUT, writer.send(message)) => {
                if !matches!(result, Ok(Ok(()))) { return; }
            }
        }
    }
    if state.shutdown.is_cancelled() {
        let _ = time::timeout(
            Duration::from_millis(250),
            writer.send(Message::Close(Some(CloseFrame {
                code: close_code::AWAY,
                reason: "Server shutting down".into(),
            }))),
        )
        .await;
    }
}

async fn produce(
    mut reader: SplitStream<WebSocket>,
    outbound: Outbound<Message>,
    state: &ServerState,
) {
    let sink = state.dispatcher().sink();
    let mut events = sink.subscribe_events();
    let Some((mut baseline, mut tally, mut meters)) = snapshot(&outbound, state, true).await else {
        return;
    };
    let mut streams = Streams::default();
    let mut interval = timer(state.config.default_meter_interval_ms);
    loop {
        let sent = tokio::select! {
            biased;
            () = state.shutdown.cancelled() => break,
            received = reader.next() => match received {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<Value>(&text) {
                    Ok(value) => {
                        let frame = tokio::select! {
                            () = state.shutdown.cancelled() => break,
                            frame = inbound(state, &value, &mut streams, &mut interval) => frame,
                        };
                        if !streams.meters { outbound.update(None); }
                        if let Some(frame) = frame {
                            send(&outbound, frame, state).await
                        } else { true }
                    }
                    Err(_) => send(&outbound, wire_error(&Value::Null, &ApiError::invalid("frame", "invalid JSON")), state).await,
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                Some(Ok(Message::Binary(_))) => send(&outbound, wire_error(&Value::Null, &ApiError::invalid("frame", "expected a JSON text frame")), state).await,
                Some(Ok(Message::Ping(payload))) => outbound.send(Message::Pong(payload), &state.shutdown).await,
                Some(Ok(Message::Pong(_))) => true,
            },
            event = events.recv() => match event {
                Ok(event) if event.revision > baseline => push_event(&outbound, state, &streams, &mut tally, &event).await,
                Ok(_) => true,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    outbound.update(None);
                    let Some(resync) = snapshot(&outbound, state, false).await else { break; };
                    (baseline, tally, meters) = resync;
                    true
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = interval.tick(), if streams.meters => {
                let current = sink.meters();
                if meter_changed(&meters, &current) {
                    meters = current;
                    outbound.update(Some(Message::Text(json!({"type":"meters", "meters":meters}).to_string().into())));
                    true
                } else { true }
            }
        };
        if !sent {
            break;
        }
    }
}

async fn push_event(
    outbound: &Outbound<Message>,
    state: &ServerState,
    streams: &Streams,
    tally: &mut String,
    event: &StudioEvent,
) -> bool {
    let revision = event.revision;
    if streams.events {
        let mut frame = json!({"type":"event","revision":revision,"timestamp_us":event.timestamp_us,"event":event.kind});
        if matches!(
            event.kind,
            StudioEventKind::ReplayStateChanged | StudioEventKind::ReplayUpdated
        ) {
            let snapshot = state.dispatcher().sink().snapshot();
            frame["replay"] = json!(snapshot.replay);
            frame["replay_revision"] = json!(snapshot.revision);
        }
        if !send(outbound, frame, state).await {
            return false;
        }
    }
    if !streams.tally {
        return true;
    }
    let snapshot;
    let (current, program, preview, revision) = match &event.kind {
        StudioEventKind::TallyChanged {
            mix: openmix_core::MixId::Main,
            tally_string,
            program,
            preview,
        } => (tally_string.clone(), *program, *preview, revision),
        StudioEventKind::InputAdded { .. }
        | StudioEventKind::InputRemoved { .. }
        | StudioEventKind::InputReordered { .. }
        | StudioEventKind::OverlayStateChanged { .. }
        | StudioEventKind::PresetLoaded { .. }
        | StudioEventKind::StudioReset => {
            snapshot = state.dispatcher().sink().snapshot();
            (
                snapshot.tally_string(),
                snapshot.mixes[0].program,
                snapshot.mixes[0].preview,
                snapshot.revision,
            )
        }
        _ => return true,
    };
    if *tally == current {
        return true;
    }
    *tally = current;
    send(outbound, json!({"type":"tally","revision":revision,"tally_string":tally,"program":program,"preview":preview}), state).await
}

async fn inbound(
    state: &ServerState,
    value: &Value,
    streams: &mut Streams,
    interval: &mut time::Interval,
) -> Option<Value> {
    let id = &value["id"];
    let result = match value["type"].as_str() {
        Some("function") => match named_params(value) {
            Ok(params) => {
                let client_tag = value["client_tag"]
                    .as_str()
                    .filter(|tag| !tag.is_empty())
                    .unwrap_or_else(|| {
                        if params.extra.is_empty() {
                            &params.function
                        } else {
                            &params.extra
                        }
                    })
                    .to_owned();
                state
                    .shortcuts
                    .execute_function(&params, TriggerSource::WebSocket { client_tag })
                    .await
            }
            Err(err) => Err(err),
        },
        Some("command") => match core_command(value) {
            Ok(command) => state.dispatcher().execute_core(command).await,
            Err(err) => Err(err),
        },
        Some("subscribe") => {
            if let Some(names) = value["streams"].as_array() {
                let contains = |name| names.iter().any(|value| value.as_str() == Some(name));
                *streams = Streams {
                    events: contains("events"),
                    tally: contains("tally"),
                    meters: contains("meters"),
                };
                *interval = timer(
                    value["meter_interval_ms"]
                        .as_u64()
                        .unwrap_or(state.config.default_meter_interval_ms),
                );
                return None;
            }
            Err(ApiError::invalid("streams", "expected a stream array"))
        }
        Some("ping") => return Some(json!({"type":"pong","ts":value["ts"]})),
        _ => Err(ApiError::invalid(
            "type",
            "expected function, command, subscribe or ping",
        )),
    };
    Some(match result {
        Ok(outcome) => json!({"type":"ack","id":id,"ok":true,"revision":outcome.revision}),
        Err(err) => wire_error(id, &err),
    })
}

fn wire_error(id: &Value, error: &ApiError) -> Value {
    json!({"type":"error","id":id,"code":error.json_code(),"message":error.to_string()})
}

fn meter_changed(a: &AudioMeterFrame, b: &AudioMeterFrame) -> bool {
    use openmix_core::StereoMeterReading;
    fn changed(a: f32, b: f32) -> bool {
        (a - b).abs() >= 1e-5 || a.is_finite() != b.is_finite()
    }
    fn stereo(a: &StereoMeterReading, b: &StereoMeterReading) -> bool {
        a.clip != b.clip
            || changed(a.peak_left, b.peak_left)
            || changed(a.peak_right, b.peak_right)
            || changed(a.rms_left, b.rms_left)
            || changed(a.rms_right, b.rms_right)
    }
    let (x, y) = (&a.master_loudness, &b.master_loudness);
    changed(x.momentary_lufs, y.momentary_lufs)
        || changed(x.short_term_lufs, y.short_term_lufs)
        || changed(x.integrated_lufs, y.integrated_lufs)
        || changed(x.true_peak_dbtp, y.true_peak_dbtp)
        || a.buses.iter().zip(&b.buses).any(|(a, b)| stereo(a, b))
        || a.inputs.len() != b.inputs.len()
        || a.inputs
            .iter()
            .any(|(id, a)| b.inputs.get(id).is_none_or(|b| stereo(a, b)))
}
