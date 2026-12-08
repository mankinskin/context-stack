//! HTTP routes: `/v1/execute`, the REST convenience routes, the control
//! routes, auth, CORS, body limit and the static frontend.
//!
//! The same routes serve the store socket ([`daemon_router`], admin scope:
//! callers are identified by `Authorization: Bearer <tenant_secret>`) and
//! the public TCP listeners (`public_router`, client scope: a per-client
//! token, origin guard and CORS).
//!
//! **Credentials** travel only in `Authorization: Bearer <credential>`, or,
//! on `/v1/ws` (browsers cannot set headers), in `Sec-WebSocket-Protocol:
//! context.v1, context.bearer.<credential>`; the server answers with
//! `context.v1`. A credential is a client token (before `hello` and for
//! anonymous requests) or a tenant secret (after it). A query string never
//! carries a credential.

mod auth;
mod control;
mod graph;
mod params;
mod read_stream;
mod reply;

use std::path::PathBuf;

use axum::{
    extract::{
        DefaultBodyLimit,
        State,
    },
    http::{
        header,
        HeaderValue,
        Method,
        StatusCode,
    },
    middleware,
    response::{
        IntoResponse,
        Response as HttpResponse,
    },
    routing::{
        any,
        delete,
        get,
        post,
    },
    Extension,
    Json,
    Router,
};
use context_api::ErrorKind;
use tokio_util::sync::CancellationToken;
use tower_http::{
    cors::{
        AllowOrigin,
        CorsLayer,
    },
    services::{
        ServeDir,
        ServeFile,
    },
};

pub(crate) use self::{
    auth::{
        constant_time_eq,
        WS_PROTOCOL,
    },
    control::control_reply,
    reply::{
        error,
        error_reply,
        reply,
    },
};
use self::{
    auth::{
        auth,
        identify,
        origin_guard,
    },
    control::{
        close,
        configure,
        hello,
        lease,
        listen,
        release,
        shutdown,
        status,
        token_issue,
        token_list,
        token_revoke,
        unlisten,
    },
    graph::{
        execute,
        info,
        list,
        read,
        render,
        save,
        search,
        vertex,
    },
};
use crate::{
    mcp,
    state::{
        Access,
        AppState,
    },
    ws,
};

/// HTTP status of an error kind.
pub fn status_for(kind: ErrorKind) -> StatusCode {
    match kind {
        ErrorKind::NotFound => StatusCode::NOT_FOUND,
        ErrorKind::AlreadyExists | ErrorKind::Locked | ErrorKind::Closed =>
            StatusCode::CONFLICT,
        ErrorKind::UnknownTenant => StatusCode::NOT_FOUND,
        ErrorKind::TooManyTenants => StatusCode::TOO_MANY_REQUESTS,
        ErrorKind::DaemonUnavailable | ErrorKind::DaemonIncompatible =>
            StatusCode::SERVICE_UNAVAILABLE,
        ErrorKind::InvalidInput => StatusCode::BAD_REQUEST,
        ErrorKind::Forbidden => StatusCode::FORBIDDEN,
        ErrorKind::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        ErrorKind::Unsupported => StatusCode::NOT_IMPLEMENTED,
        ErrorKind::Corrupt
        | ErrorKind::Io
        | ErrorKind::Internal
        | ErrorKind::Unknown =>
            StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// The routes of every listener (without `/v1/health`).
fn api_routes() -> Router<AppState> {
    Router::new()
        .route("/v1/execute", post(execute))
        .route("/v1/ws", get(ws::handler))
        .route("/v1/mcp", any(mcp::route))
        .route("/v1/graphs", get(list))
        .route("/v1/graphs/{graph}", get(info))
        .route("/v1/graphs/{graph}/search", get(search))
        .route("/v1/graphs/{graph}/vertex/{vertex}", get(vertex))
        .route("/v1/graphs/{graph}/render", get(render))
        .route("/v1/graphs/{graph}/read", post(read))
        .route("/v1/graphs/{graph}/save", post(save))
        .route("/v1/graphs/{graph}/close", post(close))
        .route("/v1/hello", post(hello))
        .route("/v1/leases", post(lease))
        .route("/v1/leases/{graph}", delete(release))
        .route("/v1/status", get(status))
        .route("/v1/daemon/shutdown", post(shutdown))
        .route("/v1/daemon/configure", post(configure))
        .route("/v1/daemon/listen", post(listen))
        .route("/v1/daemon/unlisten", post(unlisten))
        .route("/v1/daemon/tokens", get(token_list).post(token_issue))
        .route("/v1/daemon/tokens/{name}", delete(token_revoke))
}

/// The router of the store socket (admin scope): no token, origin guard,
/// CORS or static files, since only processes of the daemon's user can
/// connect; requests are identified by their tenant secret.
pub fn daemon_router(state: AppState) -> Router {
    let max_body = state.config().max_body;
    api_routes()
        .route_layer(middleware::from_fn_with_state(state.clone(), identify))
        .route("/v1/health", get(health))
        .layer(Extension(Access::admin()))
        .layer(DefaultBodyLimit::max(max_body))
        .with_state(state)
}

/// Settings of one public listener, shared by its requests.
#[derive(Clone)]
struct Listening {
    /// The listener is bound to a loopback address: only loopback host
    /// names are answered (DNS rebinding).
    loopback: bool,
    /// Origins allowed besides the listener's own.
    cors: Vec<String>,
    /// Cancelled when the listener is closed.
    stop: CancellationToken,
}

/// The router of a public listener (client scope): every request needs a
/// client token; origin guard and CORS apply.
pub(crate) fn public_router(
    state: AppState,
    addr: std::net::SocketAddr,
    cors: &[String],
    stop: CancellationToken,
) -> Router {
    let config = state.config().clone();
    let listening = Listening {
        loopback: addr.ip().is_loopback(),
        cors: cors.to_vec(),
        stop,
    };
    let api = api_routes()
        .route_layer(middleware::from_fn_with_state(state.clone(), auth))
        .route("/v1/health", get(health))
        .route_layer(middleware::from_fn(origin_guard))
        .layer(Extension(listening))
        .layer(DefaultBodyLimit::max(config.max_body))
        .with_state(state);
    let app = with_static_files(api, config.static_dir);
    if cors.is_empty() {
        return app;
    }
    let origins: Vec<HeaderValue> = cors
        .iter()
        .filter_map(|origin| HeaderValue::from_str(origin).ok())
        .collect();
    app.layer(
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(origins))
            .allow_methods([Method::GET, Method::POST, Method::DELETE])
            .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE]),
    )
}

fn with_static_files(
    router: Router,
    static_dir: Option<PathBuf>,
) -> Router {
    match static_dir {
        Some(dir) if dir.is_dir() => {
            let index = ServeFile::new(dir.join("index.html"));
            router.fallback_service(ServeDir::new(dir).fallback(index))
        },
        _ => router,
    }
}

async fn health(State(state): State<AppState>) -> HttpResponse {
    let info = state.info();
    Json(serde_json::json!({
        "status": "ok",
        "version": info.version,
        "protocol": info.protocol,
        "pid": info.pid,
        "started_at": info.started_at,
        "binary_replaced": info.binary_replaced,
        "graphs_open": state.open_graphs().await,
    }))
    .into_response()
}
