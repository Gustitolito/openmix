//! Compatibility HTTP endpoints and native v1 REST.
mod audio_dsp;
mod auto_switch;
pub(crate) mod browser;
mod calls;
mod captions;
mod controller;
mod ecosystem;
mod ptz;
pub mod query;
mod replay;
mod rundown;
mod titles;
mod trim;
mod websocket;

pub(crate) use controller::TicketCache;

use std::{
    net::IpAddr,
    str::FromStr,
    sync::{Arc, atomic::Ordering},
};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use openmix_core::{CommandOutcome, CoreCommand, MixId, PRESET_FORMAT_ID, PRESET_SCHEMA_VERSION};
use openmix_video::plugins::abi::OPENMIX_PLUGIN_ABI_VERSION;
use serde_json::{Value, json};
use tower_http::cors::{AllowOrigin, CorsLayer};
use uuid::Uuid;

use crate::{
    API_CONTRACT_VERSION, API_MAJOR_VERSION, ApiError, HttpErrorMode,
    auth::{verify_http_authorization, www_authenticate_header_value},
    functions::function_catalog,
    server::{LocalSocketIp, ServerState},
    shortcuts::{ShortcutRule, TriggerSource},
};
use query::{CaseInsensitiveParams, FunctionParams, extract_function_params};

const API_VERSION_HEADER: HeaderName = HeaderName::from_static("x-openmix-api-version");

pub(crate) fn router(state: &Arc<ServerState>) -> Result<Router, ApiError> {
    let policy = Arc::new(RequestPolicy::new(&state.config)?);
    let cors_policy = policy.clone();
    let cors = AllowOrigin::predicate(move |origin, parts| {
        cors_policy.allows_origin(origin, host_header(&parts.headers).as_ref())
    });
    Ok(Router::new()
        .route("/api", get(legacy).post(legacy))
        .route("/api/", get(legacy).post(legacy))
        .route("/api/v1/health", get(health))
        .route("/api/v1/version", get(version))
        .route("/api/v1/diagnostics", get(diagnostics))
        .route("/api/v1/state", get(snapshot))
        .route("/api/v1/snapshot", get(snapshot))
        .route("/api/v1/calls", get(calls::list).post(calls::create))
        .route("/api/v1/calls/server", post(calls::configure))
        .route(
            "/api/v1/calls/{input_id}/return",
            post(calls::update_return),
        )
        .route("/api/v1/calls/{input_id}/rotate", post(calls::rotate))
        .route("/api/v1/calls/{input_id}/kick", post(calls::kick))
        .route("/api/v1/calls/{input_id}/cue", post(calls::cue))
        .route("/api/v1/titles/templates", get(titles::templates))
        .route("/api/v1/titles/{input}/animation", post(titles::animation))
        .route(
            "/api/v1/data-sources",
            get(titles::sources).post(titles::upsert),
        )
        .route("/api/v1/data-sources/{id}", delete(titles::remove))
        .route("/api/v1/data-sources/{id}/row", post(titles::row))
        .route("/api/v1/data-sources/{id}/refresh", post(titles::refresh))
        .route(
            "/api/v1/data-bindings",
            post(titles::bind).delete(titles::unbind),
        )
        .route("/api/v1/command", post(command))
        .route("/api/v1/functions", get(functions))
        .route("/api/v1/shortcuts", get(list_rules).post(upsert_rule))
        .route("/api/v1/shortcuts/{id}", delete(delete_rule))
        .route("/api/v1/ws", get(websocket::upgrade))
        .route("/api/v1/ws-ticket", post(controller::issue_ticket))
        .merge(trim::routes())
        .merge(rundown::routes())
        .merge(audio_dsp::routes())
        .merge(auto_switch::routes())
        .merge(replay::routes())
        .merge(captions::routes())
        .merge(ecosystem::routes())
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize))
        .route("/", get(controller::redirect))
        .route("/controller", get(controller::shell))
        .route("/controller/", get(controller::shell))
        .route("/web", get(controller::shell))
        .route("/api/v1/controller/auth-info", get(controller::auth_info))
        .layer(
            CorsLayer::new()
                .allow_origin(cors)
                .allow_methods([Method::GET, Method::POST, Method::DELETE])
                .expose_headers([header::ETAG, API_VERSION_HEADER])
                .allow_headers([
                    header::AUTHORIZATION,
                    header::CONTENT_TYPE,
                    header::IF_NONE_MATCH,
                ]),
        )
        .layer(middleware::from_fn_with_state(policy, validate_request))
        .layer(middleware::from_fn(api_version_header))
        .with_state(state.clone()))
}

async fn api_version_header(request: Request, next: Next) -> Response {
    let is_v1 = request.uri().path().starts_with("/api/v1/");
    let mut response = next.run(request).await;
    if is_v1 {
        response
            .headers_mut()
            .insert(API_VERSION_HEADER, HeaderValue::from(API_MAJOR_VERSION));
    }
    response
}

struct RequestPolicy {
    bind_ip: IpAddr,
    allow_local_interface: bool,
    hosts: Vec<Authority>,
    origins: Vec<HeaderValue>,
}

impl RequestPolicy {
    fn new(config: &crate::ApiConfig) -> Result<Self, ApiError> {
        let hosts = config
            .http_allowed_hosts
            .iter()
            .map(|value| {
                parse_authority(value)
                    .ok_or_else(|| ApiError::invalid("http_allowed_hosts", "invalid HTTP host"))
            })
            .collect::<Result<_, _>>()?;
        let origins = config
            .cors_allowed_origins
            .iter()
            .map(|value| {
                let invalid = || ApiError::invalid("cors_allowed_origins", "invalid HTTP origin");
                origin_authority(value).ok_or_else(invalid)?;
                HeaderValue::from_str(value).map_err(|_| invalid())
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            bind_ip: config.effective_http_bind().ip(),
            allow_local_interface: config.http_bind.ip().is_unspecified() && config.allow_lan_bind,
            hosts,
            origins,
        })
    }

    fn allows_host(&self, authority: &Authority, local: Option<&LocalSocketIp>) -> bool {
        let host = authority.host();
        is_loopback_host(host)
            || (!self.bind_ip.is_unspecified() && host_ip(host) == Some(self.bind_ip))
            || (self.allow_local_interface
                && local.is_some_and(|ip| {
                    host_ip(host).is_some_and(|host| host.to_canonical() == ip.0.to_canonical())
                }))
            || self.hosts.iter().any(|allowed| {
                host.eq_ignore_ascii_case(allowed.host())
                    && allowed
                        .port_u16()
                        .is_none_or(|port| authority.port_u16() == Some(port))
            })
    }

    fn allows_origin(&self, value: &HeaderValue, host: Option<&Authority>) -> bool {
        if !self.origins.is_empty() {
            return self.origins.contains(value);
        }
        value
            .to_str()
            .ok()
            .and_then(origin_authority)
            .is_some_and(|origin| {
                is_loopback_host(origin.host())
                    || host.is_some_and(|host| origin.as_str().eq_ignore_ascii_case(host.as_str()))
            })
    }
}

fn parse_authority(value: &str) -> Option<Authority> {
    let authority = Authority::from_str(value).ok()?;
    (!value.contains('@') && (authority.port_u16().is_some() || value == authority.host()))
        .then_some(authority)
}

fn host_header(headers: &HeaderMap) -> Option<Authority> {
    let mut values = headers.get_all(header::HOST).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    parse_authority(value)
}

fn origin_authority(value: &str) -> Option<Authority> {
    let uri = Uri::from_str(value).ok()?;
    if !matches!(uri.scheme_str(), Some("http" | "https"))
        || uri.path() != "/"
        || uri.query().is_some()
    {
        return None;
    }
    parse_authority(uri.authority()?.as_str())
}

fn host_ip(host: &str) -> Option<IpAddr> {
    host.trim_matches(['[', ']']).parse().ok()
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host_ip(host).is_some_and(|ip| ip.is_loopback())
}

async fn validate_request(
    State(policy): State<Arc<RequestPolicy>>,
    request: Request,
    next: Next,
) -> Response {
    let headers = request.headers();
    let Some(host) = host_header(headers)
        .filter(|host| policy.allows_host(host, request.extensions().get::<LocalSocketIp>()))
    else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let mut origins = headers.get_all(header::ORIGIN).iter();
    if request
        .uri()
        .authority()
        .is_some_and(|target| !host.as_str().eq_ignore_ascii_case(target.as_str()))
        || headers
            .get_all("sec-fetch-site")
            .iter()
            .any(|site| site.as_bytes().eq_ignore_ascii_case(b"cross-site"))
        || origins
            .next()
            .is_some_and(|origin| !policy.allows_origin(origin, Some(&host)))
        || origins.next().is_some()
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

async fn authorize(
    State(state): State<Arc<ServerState>>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if let Err(err) =
        verify_http_authorization(&state.config.auth, authorization, path == "/api/v1/health")
        && !(request.method() == Method::GET
            && path == "/api/v1/ws"
            && controller::consume_ticket(&state, request.headers()))
    {
        let mut response = error(
            &err,
            HttpErrorMode::StrictSemantic,
            path.starts_with("/api/v1/"),
        );
        if let Some(value) = www_authenticate_header_value(&state.config.auth.mode) {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static(value));
        }
        return response;
    }
    tokio::select! {
        () = state.shutdown.cancelled() => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        response = next.run(request) => response,
    }
}

fn error(error: &ApiError, mode: HttpErrorMode, as_json: bool) -> Response {
    let status = error.http_status(mode);
    if as_json {
        let payload = error.to_json_payload();
        let field = match error {
            ApiError::InvalidParameter { param, .. }
            | ApiError::RangeOrValidation { param, .. } => Some(*param),
            ApiError::MissingFunction => Some("Function"),
            _ => None,
        };
        json_error(status, payload.code, &payload.message, field)
    } else {
        (status, error.to_string()).into_response()
    }
}

fn json_error(status: StatusCode, code: &str, message: &str, field: Option<&str>) -> Response {
    // Preserve the original flat keys for existing v1 clients.
    (
        status,
        Json(json!({
            "ok": false, "code": code, "message": message,
            "error": {"code": code, "message": message, "field": field},
        })),
    )
        .into_response()
}

async fn body(state: &ServerState, request: Request) -> Result<axum::body::Bytes, ApiError> {
    if request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        .is_some_and(|n| n > state.config.max_http_body_bytes)
    {
        return Err(ApiError::PayloadTooLarge);
    }
    to_bytes(request.into_body(), state.config.max_http_body_bytes)
        .await
        .map_err(|err| {
            if std::error::Error::source(&err)
                .is_some_and(<dyn std::error::Error>::is::<http_body_util::LengthLimitError>)
            {
                ApiError::PayloadTooLarge
            } else {
                ApiError::invalid("body", "could not read request body")
            }
        })
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(bytes).map_err(|err| ApiError::invalid("body", &err.to_string()))
}

fn has_json_content_type(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(header::CONTENT_TYPE).iter();
    values
        .next()
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
        })
        && values.next().is_none()
}

async fn legacy(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let query = CaseInsensitiveParams::from_query(request.uri().query().unwrap_or_default());
    if request.method() == Method::GET && query.get("Function").is_none() {
        return match state.xml() {
            Ok(xml) => (
                [
                    (header::CONTENT_TYPE, "application/xml; charset=utf-8"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                xml,
            )
                .into_response(),
            Err(err) => error(&err, state.config.http_error_mode(), false),
        };
    }
    let accepts_json = request
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| {
            s.split(',').any(|item| {
                item.split(';')
                    .next()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
            })
        });
    let json_content = has_json_content_type(request.headers());
    let mut as_json = accepts_json
        || query
            .get("format")
            .is_some_and(|v| v.eq_ignore_ascii_case("json"));
    let result = async {
        let mut params = if request.method() == Method::POST {
            let bytes = body(&state, request).await?;
            if bytes.is_empty() {
                CaseInsensitiveParams::default()
            } else if json_content {
                CaseInsensitiveParams::from_json(&decode(&bytes)?)?
            } else {
                form_urlencoded::parse(&bytes).collect()
            }
        } else {
            CaseInsensitiveParams::default()
        };
        params.merge(query);
        let params = extract_function_params(&params)?;
        as_json |= params
            .format
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("json"));
        let result = named(&state, &params).await?;
        Ok::<_, ApiError>((params.function, result.revision))
    }
    .await;
    match result {
        Ok((function, revision)) if as_json => {
            Json(json!({"ok":true,"function":function,"revision":revision})).into_response()
        }
        Ok(_) => "Function completed successfully.".into_response(),
        Err(err) if as_json && state.config.strict_http_status => (
            err.http_status(state.config.http_error_mode()),
            Json(err.to_json_payload()),
        )
            .into_response(),
        Err(err) => error(&err, state.config.http_error_mode(), false),
    }
}

fn http_tag(params: &FunctionParams) -> String {
    if params.extra.is_empty() {
        params.function.clone()
    } else {
        params.extra.clone()
    }
}

async fn named(state: &ServerState, params: &FunctionParams) -> Result<CommandOutcome, ApiError> {
    state
        .shortcuts
        .execute_function(
            params,
            TriggerSource::Http {
                endpoint_tag: http_tag(params),
            },
        )
        .await
}

async fn health(State(state): State<Arc<ServerState>>) -> Json<Value> {
    let snapshot = state.dispatcher().sink().snapshot();
    Json(json!({
        "status":"ok", "version":env!("CARGO_PKG_VERSION"), "revision":snapshot.revision,
        "api_version":API_CONTRACT_VERSION, "preset_schema_version":PRESET_SCHEMA_VERSION,
        "clock_us":snapshot.clock_us, "ws_clients":state.ws_clients.load(Ordering::Relaxed), "tcp_clients":state.tcp_clients.load(Ordering::Relaxed),
    }))
}

async fn version() -> Json<Value> {
    Json(json!({
        "app_version": env!("CARGO_PKG_VERSION"),
        "api_version": API_CONTRACT_VERSION,
        "api_major": API_MAJOR_VERSION,
        "preset_format": PRESET_FORMAT_ID,
        "preset_schema_version": PRESET_SCHEMA_VERSION,
        "plugin_abi_version": OPENMIX_PLUGIN_ABI_VERSION,
        "protocols": {
            "http_json": API_CONTRACT_VERSION, "legacy_xml": API_CONTRACT_VERSION,
            "websocket": API_CONTRACT_VERSION, "tcp_tally": API_CONTRACT_VERSION,
        },
        "capabilities": [
            "switcher", "overlays", "extended_overlays", "audio_mixer", "recording", "iso_recording",
            "streaming", "openmix_call", "fullscreen_outputs", "web_controller",
            "animated_titles", "live_data_sources", "instant_replay", "virtual_camera",
            "web_browser", "ptz", "media_plugins", "app_audio", "media_trim", "media_cues", "rundown", "multiview_24", "iso_audio_buses", "replay_quad_view", "config_history", "dual_canvas",
            "omt_transport", "reference_plugins", "live_captions", "closed_captions_cea608", "voice_auto_switch",
            "broadcast_audio_dsp", "audio_auto_ducking",
        ],
    }))
}

async fn diagnostics(State(state): State<Arc<ServerState>>) -> Json<Value> {
    let sink = state.dispatcher().sink();
    let snapshot = sink.snapshot();
    let outputs = &snapshot.outputs;
    Json(json!({
        "app_version": env!("CARGO_PKG_VERSION"),
        "api_version": API_CONTRACT_VERSION,
        "uptime_ms": u64::try_from(state.started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
        "revision": snapshot.revision,
        "clock_us": snapshot.clock_us,
        "input_count": snapshot.inputs.len(),
        "active_program_input": snapshot.mix(MixId::Main).program,
        "ws_clients": state.ws_clients.load(Ordering::Relaxed),
        "tcp_clients": state.tcp_clients.load(Ordering::Relaxed),
        "recording_active": outputs.recording.active,
        "iso_active": outputs.iso_recorder.active,
        "streaming_active_channels": outputs.streaming.channels.iter()
            .filter(|channel| channel.status.is_active()).count(),
        "virtual_camera_active": sink.virtual_camera_status().active,
        "replay_recording": snapshot.replay.recording,
        "replay_playing": snapshot.replay.channels.iter().any(|channel| channel.playing),
        "preflight": sink.preflight(),
    }))
}

async fn snapshot(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    request: Request,
) -> Response {
    let sink = state.dispatcher().sink();
    let snapshot = sink.snapshot();
    let etag = format!("\"{}\"", snapshot.revision);
    let cached = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|tag| matches!(tag.trim(), "*") || tag.trim().trim_start_matches("W/") == etag)
        });
    let params = CaseInsensitiveParams::from_query(request.uri().query().unwrap_or_default());
    let mut response = if cached {
        StatusCode::NOT_MODIFIED.into_response()
    } else if params
        .get("meters")
        .is_some_and(|s| s.eq_ignore_ascii_case("true"))
    {
        Json(json!({"snapshot":snapshot, "meters":sink.meters()})).into_response()
    } else {
        Json(snapshot).into_response()
    };
    if let Ok(etag) = HeaderValue::from_str(&etag) {
        response.headers_mut().insert(header::ETAG, etag);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(super) fn named_params(value: &Value) -> Result<FunctionParams, ApiError> {
    let mut params = match value.get("params") {
        Some(params) => CaseInsensitiveParams::from_json(params)?,
        None => CaseInsensitiveParams::default(),
    };
    let top = value
        .as_object()
        .ok_or_else(|| ApiError::invalid("body", "expected an object"))?
        .iter()
        .filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "params" | "type" | "id" | "kind" | "client_tag"
            )
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    params.merge(CaseInsensitiveParams::from_json(&Value::Object(top))?);
    extract_function_params(&params)
}

pub(super) fn core_command(value: &Value) -> Result<CoreCommand, ApiError> {
    serde_json::from_value(
        value
            .get("command")
            .cloned()
            .ok_or_else(|| ApiError::invalid("command", "missing command"))?,
    )
    .map_err(|err| ApiError::invalid("command", &err.to_string()))
}

async fn command(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    if !has_json_content_type(request.headers()) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let result = async {
        let value: Value = decode(&body(&state, request).await?)?;
        match value.get("kind").and_then(Value::as_str) {
            Some("core") => state.dispatcher().execute_core(core_command(&value)?).await,
            Some("function") => named(&state, &named_params(&value)?).await,
            _ => Err(ApiError::invalid("kind", "expected core or function")),
        }
    }
    .await;
    match result {
        Ok(result) => Json(json!({"ok":true,"revision":result.revision,"events":result.events}))
            .into_response(),
        Err(err) => error(&err, HttpErrorMode::StrictSemantic, true),
    }
}

async fn functions() -> Json<&'static [crate::functions::FunctionDefinition]> {
    Json(function_catalog())
}

async fn list_rules(State(state): State<Arc<ServerState>>) -> Json<Vec<ShortcutRule>> {
    Json(state.shortcuts.rules())
}

async fn upsert_rule(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    if !has_json_content_type(request.headers()) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let result = async {
        let rule: ShortcutRule = decode(&body(&state, request).await?)?;
        state.shortcuts.upsert(rule.clone())?;
        Ok::<_, ApiError>(rule)
    }
    .await;
    match result {
        Ok(rule) => Json(rule).into_response(),
        Err(err) => error(&err, HttpErrorMode::StrictSemantic, true),
    }
}

async fn delete_rule(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let Ok(id) = Uuid::parse_str(&id) else {
        return error(
            &ApiError::invalid("id", "expected a UUID"),
            HttpErrorMode::StrictSemantic,
            true,
        );
    };
    if state.shortcuts.remove(id) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        json_error(
            StatusCode::NOT_FOUND,
            "ShortcutNotFound",
            "shortcut not found",
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_host_accepts_ipv4_for_mapped_local_address() {
        let policy = RequestPolicy::new(&crate::ApiConfig {
            http_bind: "[::]:0".parse().unwrap(),
            allow_lan_bind: true,
            ..crate::ApiConfig::default()
        })
        .unwrap();
        let local = LocalSocketIp("::ffff:192.0.2.10".parse().unwrap());
        assert!(policy.allows_host(&"192.0.2.10:8080".parse().unwrap(), Some(&local)));
        assert!(policy.allows_host(&"[::ffff:192.0.2.10]:8080".parse().unwrap(), Some(&local)));
        assert!(!policy.allows_host(&"192.0.2.11:8080".parse().unwrap(), Some(&local)));
    }
}
