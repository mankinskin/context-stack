//! Credentials, the origin guard and the authentication of requests.

use axum::{
    extract::{
        Request as HttpRequest,
        State,
    },
    http::{
        header,
        HeaderValue,
        StatusCode,
    },
    middleware::Next,
    response::Response as HttpResponse,
    Extension,
};
use context_api::{
    ErrorKind,
    ErrorResponse,
};
use context_daemon::Caller;

use super::{
    error,
    error_reply,
    status_for,
    Listening,
};
use crate::state::{
    Access,
    AppState,
    Identity,
};

/// The credential of `Authorization: Bearer <credential>`.
pub(crate) fn bearer(headers: &header::HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
}

/// Subprotocol that selects nothing but is echoed to the browser.
pub(crate) const WS_PROTOCOL: &str = "context.v1";
/// Prefix of the subprotocol that carries a credential.
const WS_BEARER_PREFIX: &str = "context.bearer.";

/// The credential in `Sec-WebSocket-Protocol`.
fn subprotocol_credential(headers: &header::HeaderMap) -> Option<&str> {
    headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .find_map(|protocol| protocol.trim().strip_prefix(WS_BEARER_PREFIX))
}

/// The credential of a request: `Authorization`, and on `/v1/ws` the
/// subprotocol. Never a body, and never a query string.
fn credential(request: &HttpRequest) -> Option<&str> {
    bearer(request.headers()).or_else(|| {
        (request.uri().path() == "/v1/ws")
            .then(|| subprotocol_credential(request.headers()))
            .flatten()
    })
}

/// The caller of a request on the store socket: the tenant of the secret
/// in `Authorization: Bearer` (or the WebSocket subprotocol), else
/// anonymous. A secret anywhere else (query string, body) is not looked at.
/// An unknown secret gets `unknown_tenant` (404), so the client registers
/// again.
pub(super) async fn identify(
    State(state): State<AppState>,
    mut request: HttpRequest,
    next: Next,
) -> HttpResponse {
    let caller = match credential(&request) {
        None => Caller::Anonymous,
        Some(secret) => match state.host().authenticate(secret) {
            Ok(tenant) => Caller::Tenant(tenant),
            Err(err) => {
                // Read the body first: a connection closed while the client
                // still sends it loses this reply (the client sees a broken
                // pipe instead of `unknown_tenant` and cannot register again).
                let _ = axum::body::to_bytes(request.into_body(), crate::DEFAULT_MAX_BODY).await;
                let error = ErrorResponse::from(&err);
                return error_reply(status_for(error.kind), error);
            },
        },
    };
    request.extensions_mut().insert(caller);
    next.run(request).await
}

pub(crate) fn constant_time_eq(
    a: &[u8],
    b: &[u8],
) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Host without port (`[::1]:7878` → `[::1]`, `localhost:7878` → `localhost`).
fn host_name(host: &str) -> &str {
    match host.rfind(':') {
        Some(colon) if !host[colon..].contains(']') => &host[..colon],
        _ => host,
    }
}

fn is_loopback_host(host: &str) -> bool {
    let name = host_name(host);
    name.eq_ignore_ascii_case("localhost")
        || name == "[::1]"
        || name
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Browser protection for the API: requests carrying an `Origin` (every
/// cross-origin POST, including `no-cors`, and every WebSocket upgrade) must
/// come from the listener's own origin or one of its CORS origins; a
/// loopback listener only answers loopback host names (DNS rebinding). CLI,
/// MCP and other non-browser clients send no `Origin`.
pub(super) async fn origin_guard(
    Extension(listening): Extension<Listening>,
    request: HttpRequest,
    next: Next,
) -> HttpResponse {
    let headers = request.headers();
    let host = headers.get(header::HOST).and_then(|value| value.to_str().ok());
    if listening.loopback && host.is_some_and(|host| !is_loopback_host(host)) {
        return error_reply(
            StatusCode::FORBIDDEN,
            error(
                ErrorKind::Forbidden,
                "host not allowed: a loopback listener only answers loopback host names",
            ),
        );
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|value| value.to_str().ok()) {
        let same_origin = host.is_some_and(|host| {
            origin == format!("http://{host}") || origin == format!("https://{host}")
        });
        let listed = listening.cors.iter().any(|allowed| allowed == origin);
        if !same_origin && !listed {
            return error_reply(
                StatusCode::FORBIDDEN,
                error(
                    ErrorKind::Forbidden,
                    format!("origin {origin} not allowed; add it with --cors-origin"),
                ),
            );
        }
    }
    next.run(request).await
}

/// Authenticate a request of a public listener: a client token, or the
/// secret of a tenant that registered with one. A request without a valid
/// credential gets 401, one with a revoked token 403.
pub(super) async fn auth(
    State(state): State<AppState>,
    Extension(listening): Extension<Listening>,
    mut request: HttpRequest,
    next: Next,
) -> HttpResponse {
    let identity = match credential(&request) {
        Some(credential) => state.identify(credential),
        None => Identity::Unknown,
    };
    match identity {
        Identity::Granted(caller, grant) => {
            request.extensions_mut().insert(caller);
            request
                .extensions_mut()
                .insert(Access::client(grant, listening.stop));
            next.run(request).await
        },
        Identity::Revoked => error_reply(
            StatusCode::FORBIDDEN,
            error(ErrorKind::Forbidden, "the token was revoked"),
        ),
        Identity::Unknown => {
            let mut response = error_reply(
                StatusCode::UNAUTHORIZED,
                error(ErrorKind::Forbidden, "missing or invalid bearer token"),
            );
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            response
        },
    }
}
