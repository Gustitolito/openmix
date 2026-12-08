//! Compatibility HTTP endpoints and native v1 REST.
pub mod query;
mod websocket;

use std::{
    str::FromStr,
    sync::{Arc, atomic::Ordering},
};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use openmix_core::{CommandOutcome, CoreCommand};
use serde_json::{Value, json};
use tower_http::cors::{AllowOrigin, CorsLayer};
use uuid::Uuid;

use crate::{
    ApiError, HttpErrorMode,
    auth::{verify_http_authorization, www_authenticate_header_value},
    functions::function_catalog,
    server::ServerState,
    shortcuts::{ShortcutRule, TriggerSource},
};
use query::{CaseInsensitiveParams, FunctionParams, extract_function_params};

pub(crate) fn router(state: &Arc<ServerState>) -> Result<Router, ApiError> {
    let origins = state
        .config
        .cors_allowed_origins
        .iter()
        .map(|value| {
            HeaderValue::from_str(value)
                .map_err(|_| ApiError::invalid("cors_allowed_origins", "invalid origin header"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let cors = if origins.is_empty() {
        AllowOrigin::predicate(|value, parts| local_origin(value, &parts.headers))
    } else {
        AllowOrigin::list(origins)
    };
    Ok(Router::new()
        .route("/api", get(legacy).post(legacy))
        .route("/api/", get(legacy).post(legacy))
        .route("/api/v1/health", get(health))
        .route("/api/v1/state", get(snapshot))
        .route("/api/v1/command", post(command))
        .route("/api/v1/functions", get(functions))
        .route("/api/v1/shortcuts", get(list_rules).post(upsert_rule))
        .route("/api/v1/shortcuts/{id}", delete(delete_rule))
        .route("/api/v1/ws", get(websocket::upgrade))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize))
        .layer(
            CorsLayer::new()
                .allow_origin(cors)
                .allow_methods([Method::GET, Method::POST, Method::DELETE])
                .expose_headers([header::ETAG])
                .allow_headers([
                    header::AUTHORIZATION,
                    header::CONTENT_TYPE,
                    header::IF_NONE_MATCH,
                ]),
        )
        .with_state(state.clone()))
}

fn local_origin(value: &HeaderValue, headers: &HeaderMap) -> bool {
    let Ok(uri) = axum::http::Uri::from_str(value.to_str().unwrap_or_default()) else {
        return false;
    };
    let local = uri.host().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "[::1]")
    });
    let same_host = uri.authority().is_some_and(|authority| {
        headers
            .get(header::HOST)
            .and_then(|host| host.to_str().ok())
            .is_some_and(|host| host.eq_ignore_ascii_case(authority.as_str()))
    });
    (local || same_host) && matches!(uri.scheme_str(), Some("http" | "https"))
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
    // Browsers apply HTTP CORS response headers themselves. WebSocket upgrades
    // require a server-side Origin check.
    if path == "/api/v1/ws"
        && request.headers().get(header::ORIGIN).is_some_and(|origin| {
            let allowed = &state.config.cors_allowed_origins;
            if allowed.is_empty() {
                !local_origin(origin, request.headers())
            } else {
                !allowed
                    .iter()
                    .any(|configured| origin == configured.as_str())
            }
        })
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    tokio::select! {
        () = state.shutdown.cancelled() => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        response = next.run(request) => response,
    }
}

fn error(error: &ApiError, mode: HttpErrorMode, as_json: bool) -> Response {
    let status = error.http_status(mode);
    if as_json {
        (status, Json(error.to_json_payload())).into_response()
    } else {
        (status, error.to_string()).into_response()
    }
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
    let json_content = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
        });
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
        Err(err) => error(
            &err,
            state.config.http_error_mode(),
            as_json && state.config.strict_http_status,
        ),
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
        "clock_us":snapshot.clock_us, "ws_clients":state.ws_clients.load(Ordering::Relaxed), "tcp_clients":state.tcp_clients.load(Ordering::Relaxed),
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
        (
            StatusCode::NOT_FOUND,
            Json(json!({"ok":false,"code":"ShortcutNotFound","message":"shortcut not found"})),
        )
            .into_response()
    }
}
