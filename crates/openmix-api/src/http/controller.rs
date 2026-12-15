use std::{
    collections::VecDeque,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use openmix_i18n::Locale;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::time::Instant;

use crate::{AuthMode, server::ServerState};

const TEMPLATE: &str = include_str!("controller.html");
const CATALOG_SLOT: &str = "/* OPENMIX_CATALOG */ {}";
const TICKET_TTL: Duration = Duration::from_secs(30);
const MAX_TICKETS: usize = 64;
const NO_STORE: [(header::HeaderName, &str); 1] = [(header::CACHE_CONTROL, "no-store")];

// Build the page once. Both the CSP and the response use these exact LF bytes.
static SHELL: LazyLock<String> = LazyLock::new(|| {
    let catalogs: serde_json::Map<String, Value> = Locale::ALL
        .into_iter()
        .map(|locale| {
            let catalog = serde_json::from_str(locale.catalog_json()).expect("bundled catalog");
            (locale.tag().to_owned(), catalog)
        })
        .collect();
    TEMPLATE.replace("\r\n", "\n").replace('\r', "\n").replacen(
        CATALOG_SLOT,
        &inline_json(&Value::Object(catalogs)),
        1,
    )
});

fn inline_json(value: &Value) -> String {
    // HTML parses script end tags before JavaScript sees string literals.
    value
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

#[test]
fn inline_catalog_remains_data_even_with_html_or_line_separators() {
    let original = json!({"text": "</script><script> & \"\r\n\u{2028}\u{2029}"});
    let encoded = inline_json(&original);
    assert!(!encoded.contains(['<', '>', '&', '\r', '\n', '\u{2028}', '\u{2029}']));
    assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap(), original);
}

static INLINE_HASHES: LazyLock<(String, String)> =
    LazyLock::new(|| (inline_hash("script"), inline_hash("style")));

fn inline_hash(tag: &str) -> String {
    let (_, rest) = SHELL
        .split_once(&format!("<{tag}>"))
        .expect("inline element");
    let (content, _) = rest
        .split_once(&format!("</{tag}>"))
        .expect("closing element");
    STANDARD.encode(Sha256::digest(content.as_bytes()))
}

pub(super) async fn redirect() -> Redirect {
    Redirect::temporary("/controller")
}

pub(super) async fn shell(headers: HeaderMap) -> Response {
    // Request policy has already checked this authority. Restrict its spelling
    // to host-source syntax before interpolating it into a CSP directive.
    let Some(host) = super::host_header(&headers).filter(|authority| {
        let host = authority.host();
        super::host_ip(host).is_some()
            || host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
    }) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let (script, style) = &*INLINE_HASHES;
    let csp = format!(
        "default-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; \
         script-src 'sha256-{script}'; style-src 'sha256-{style}'; \
         connect-src 'self' ws://{host} wss://{host}; img-src 'self' data:"
    );
    (
        [
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_str(&csp).expect("ASCII policy"),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        Html(SHELL.as_str()),
    )
        .into_response()
}

pub(super) async fn auth_info(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let scheme = match state.config.auth.mode {
        AuthMode::None => "none",
        AuthMode::BearerToken { .. } => "bearer",
        AuthMode::Basic { .. } => "basic",
    };
    (
        NO_STORE,
        Json(json!({"auth_required": scheme != "none", "scheme": scheme})),
    )
}

pub(super) async fn issue_ticket(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let response = match state.tickets.issue() {
        Ok(ticket) => {
            Json(json!({"ticket": ticket, "expires_in_secs": TICKET_TTL.as_secs()})).into_response()
        }
        Err(error) => {
            tracing::error!(%error, "failed to generate controller WebSocket ticket");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    };
    (NO_STORE, response)
}

pub(super) fn consume_ticket(state: &ServerState, headers: &HeaderMap) -> bool {
    headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|protocol| protocol.trim().strip_prefix("openmix-ticket."))
        .any(|ticket| state.tickets.consume(ticket))
}

#[derive(Debug, Default)]
pub(crate) struct TicketCache(Mutex<VecDeque<Ticket>>);

#[derive(Debug)]
struct Ticket {
    digest: [u8; 32],
    expires: Instant,
}

impl TicketCache {
    fn issue(&self) -> Result<String, getrandom::Error> {
        let mut random = [0; 32];
        getrandom::fill(&mut random)?;
        let ticket = URL_SAFE_NO_PAD.encode(random);
        let mut entries = self.0.lock().expect("ticket cache");
        let now = Instant::now();
        entries.retain(|entry| entry.expires > now);
        if entries.len() == MAX_TICKETS {
            entries.pop_front();
        }
        entries.push_back(Ticket {
            digest: Sha256::digest(ticket.as_bytes()).into(),
            expires: now + TICKET_TTL,
        });
        Ok(ticket)
    }

    fn consume(&self, ticket: &str) -> bool {
        let digest: [u8; 32] = Sha256::digest(ticket.as_bytes()).into();
        let mut entries = self.0.lock().expect("ticket cache");
        let now = Instant::now();
        entries.retain(|entry| entry.expires > now);
        let index = entries
            .iter()
            .position(|entry| bool::from(entry.digest.ct_eq(&digest)));
        index.and_then(|index| entries.remove(index)).is_some()
    }
}
