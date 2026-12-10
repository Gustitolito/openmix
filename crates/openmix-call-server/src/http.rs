use std::collections::BTreeMap;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::{
    config::{digest, random_token},
    signaling,
    state::{AppState, Disconnect, Room, Slot, find_slot},
};

const GUEST_HTML: &str = include_str!("guest_ui.html");
type ApiResult<T> = Result<T, StatusCode>;

pub(crate) fn router(state: AppState) -> Router {
    let studio_api = Router::new()
        .route("/api/v1/rooms", post(create_room))
        .route("/api/v1/rooms/{room_id}", get(get_room).delete(delete_room))
        .route("/api/v1/rooms/{room_id}/slots", post(create_slot))
        .route(
            "/api/v1/rooms/{room_id}/slots/{slot_id}/rotate",
            post(rotate_slot),
        )
        .route(
            "/api/v1/rooms/{room_id}/slots/{slot_id}",
            axum::routing::delete(delete_slot),
        )
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize));
    let policy = guest_policy(state.config.ws_origin());
    let guest = move || async move {
        (
            [(header::CONTENT_SECURITY_POLICY, policy)],
            Html(GUEST_HTML),
        )
    };
    studio_api
        .route("/api/v1/guest/bootstrap", post(bootstrap))
        .route("/healthz", get(health))
        .route("/ws/studio", get(signaling::studio))
        .route("/ws/guest", get(signaling::guest))
        .route("/", get(guest.clone()))
        .route("/join/{token}", get(guest))
        .layer(DefaultBodyLimit::max(8 * 1024))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

fn guest_policy(ws_origin: &str) -> HeaderValue {
    fn hash_block(tag: &str) -> String {
        let (_, contents) = GUEST_HTML
            .split_once(&format!("<{tag}>"))
            .expect("embedded HTML has an inline block");
        let (contents, _) = contents
            .split_once(&format!("</{tag}>"))
            .expect("embedded HTML closes its inline block");
        // HTML parsers normalize line endings before checking inline CSP hashes.
        STANDARD.encode(digest(&contents.replace("\r\n", "\n")))
    }
    HeaderValue::from_str(&format!(
        "default-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; \
         script-src 'sha256-{}'; style-src 'sha256-{}'; connect-src 'self' {ws_origin}; \
         img-src 'self' data:; media-src 'self' blob:",
        hash_block("script"),
        hash_block("style"),
    ))
    .expect("CSP is constructed from an HTTP origin and hashes")
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn authorize(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let key = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| std::str::from_utf8(value.as_bytes()).ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, key)| key);
    if !key.is_some_and(|key| state.config.host_authorized(key)) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response();
    }
    next.run(request).await
}

async fn health(State(state): State<AppState>) -> Json<Value> {
    let rooms = state.rooms.lock().await;
    let connected_guests = rooms
        .values()
        .flat_map(|room| room.slots.values())
        .filter(|slot| slot.guest.is_some())
        .count();
    Json(json!({
        "status": "ok",
        "service": "openmix-call-server",
        "version": env!("CARGO_PKG_VERSION"),
        "rooms": rooms.len(),
        "connected_guests": connected_guests,
    }))
}

#[derive(Default, Deserialize)]
struct NewRoom {
    label: Option<String>,
    max_slots: Option<usize>,
}

async fn create_room(
    State(state): State<AppState>,
    body: Option<Json<NewRoom>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let NewRoom { label, max_slots } = body.map_or_else(NewRoom::default, |body| body.0);
    let label = label.unwrap_or_else(|| "Studio".into());
    let max_slots = max_slots.unwrap_or(state.config.max_slots_per_room);
    if max_slots == 0 || max_slots > state.config.max_slots_per_room {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut rooms = state.rooms.lock().await;
    if rooms.len() >= state.config.max_rooms {
        return Err(StatusCode::CONFLICT);
    }
    let room_id = format!("rm_{}", token()?);
    let host_token = format!("ht_{}", token()?);
    let response = json!({
        "room_id": room_id,
        "host_token": host_token,
        "label": label,
        "max_slots": max_slots,
        "ws_studio_url": format!("{}/ws/studio", state.config.ws_origin()),
    });
    rooms.insert(
        room_id,
        Room {
            host_digest: digest(&host_token),
            label,
            max_slots,
            last_disconnect: Instant::now(),
            studio: None,
            slots: BTreeMap::new(),
        },
    );
    Ok((StatusCode::CREATED, Json(response)))
}

async fn get_room(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let rooms = state.rooms.lock().await;
    let room = rooms.get(&room_id).ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(json!({
        "room_id": room_id,
        "label": room.label,
        "max_slots": room.max_slots,
        "studio_online": room.studio.is_some(),
        "slots": room.slot_summaries(&state.config),
    })))
}

async fn delete_room(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
) -> ApiResult<StatusCode> {
    let mut rooms = state.rooms.lock().await;
    let room = rooms.remove(&room_id).ok_or(StatusCode::NOT_FOUND)?;
    if let Some(studio) = room.studio {
        studio.close(Disconnect::ROOM_DELETED);
    }
    for slot in room.slots.into_values() {
        if let Some(guest) = slot.guest {
            guest.peer.close(Disconnect::ROOM_DELETED);
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct NewSlot {
    label: String,
}

async fn create_slot(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    Json(body): Json<NewSlot>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let label = body.label;
    let mut rooms = state.rooms.lock().await;
    let room = rooms.get_mut(&room_id).ok_or(StatusCode::NOT_FOUND)?;
    if room.slots.len() >= room.max_slots {
        return Err(StatusCode::CONFLICT);
    }
    let slot_id = format!("sl_{}", token()?);
    let token = token()?;
    let response = json!({
        "slot_id": slot_id,
        "label": label,
        "guest_token": token,
        "join_url": state.config.join_url(&token),
    });
    room.slots.insert(
        slot_id,
        Slot {
            label,
            token_digest: digest(&token),
            token,
            guest: None,
        },
    );
    Ok((StatusCode::CREATED, Json(response)))
}

async fn rotate_slot(
    State(state): State<AppState>,
    Path((room_id, slot_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let mut rooms = state.rooms.lock().await;
    let room = rooms.get_mut(&room_id).ok_or(StatusCode::NOT_FOUND)?;
    let slot = room.slots.get_mut(&slot_id).ok_or(StatusCode::NOT_FOUND)?;
    let token = token()?;
    let response = json!({
        "slot_id": slot_id,
        "guest_token": token,
        "join_url": state.config.join_url(&token),
    });
    slot.token_digest = digest(&token);
    slot.token = token;
    room.close_guest(&slot_id, Disconnect::ROTATED);
    Ok(Json(response))
}

async fn delete_slot(
    State(state): State<AppState>,
    Path((room_id, slot_id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let mut rooms = state.rooms.lock().await;
    let room = rooms.get_mut(&room_id).ok_or(StatusCode::NOT_FOUND)?;
    room.close_guest(&slot_id, Disconnect::SLOT_DELETED);
    room.slots.remove(&slot_id).ok_or(StatusCode::NOT_FOUND)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Bootstrap {
    token: Option<String>,
}

async fn bootstrap(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<Bootstrap>>,
) -> ApiResult<Json<Value>> {
    let token = body
        .as_ref()
        .and_then(|body| body.token.as_deref())
        .or_else(|| {
            headers
                .get("x-guest-token")
                .and_then(|value| value.to_str().ok())
        })
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let rooms = state.rooms.lock().await;
    let (room_id, slot_id) = find_slot(&rooms, token).ok_or(StatusCode::UNAUTHORIZED)?;
    let room = &rooms[&room_id];
    Ok(Json(json!({
        "room_label": room.label,
        "slot_id": slot_id,
        "slot_label": room.slots[&slot_id].label,
        "ws_url": format!("{}/ws/guest", state.config.ws_origin()),
        "ice_servers": state.config.ice_servers(&slot_id),
    })))
}

fn token() -> ApiResult<String> {
    random_token::<16>().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}
