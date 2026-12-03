//! HTTP routes: `/v1/execute`, the REST convenience routes, the control
//! routes, auth, CORS, body limit and the static frontend.
//!
//! The same routes serve the store socket ([`daemon_router`], admin scope:
//! callers are identified by `Authorization: Bearer <tenant_secret>`) and
//! TCP listeners ([`router`], client scope: the server's bearer token,
//! origin guard and CORS; every request is anonymous).

use std::{
    collections::HashMap,
    path::PathBuf,
};

use axum::{
    body::{
        Body,
        Bytes,
    },
    extract::{
        rejection::BytesRejection,
        DefaultBodyLimit,
        Path,
        Query,
        Request as HttpRequest,
        State,
    },
    http::{
        header,
        HeaderValue,
        Method,
        StatusCode,
    },
    middleware::{
        self,
        Next,
    },
    response::{
        IntoResponse,
        Response as HttpResponse,
    },
    routing::{
        delete,
        get,
        post,
    },
    Extension,
    Json,
    Router,
};
use context_api::{
    command::DRY_RUN_REMOVED,
    host::Caller,
    types::{
        Gate,
        Input,
        LabelWidth,
        Limits,
        RenderFormat,
        SavePolicy,
        SearchView,
        Span,
        Split,
        VertexRef,
    },
    Command,
    CommandResult,
    Control,
    ControlOutcome,
    ControlRequest,
    ControlResponse,
    ErrorKind,
    ErrorResponse,
    Outcome,
    Request,
    Response,
};
use serde::{
    de::{
        DeserializeOwned,
        IgnoredAny,
    },
    Deserialize,
};
use serde_json::{
    Map,
    Value,
};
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

use crate::{
    state::{
        AppState,
        Scope,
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
}

/// The router of the store socket (admin scope): no token, origin guard,
/// CORS or static files, since only processes of the daemon's user can
/// connect; requests are identified by their tenant secret.
pub fn daemon_router(state: AppState) -> Router {
    let max_body = state.config().max_body;
    api_routes()
        .route_layer(middleware::from_fn_with_state(state.clone(), identify))
        .route("/v1/health", get(health))
        .layer(Extension(Scope::Admin))
        .layer(DefaultBodyLimit::max(max_body))
        .with_state(state)
}

/// The router of a TCP listener (client scope).
pub fn router(state: AppState) -> Router {
    let config = state.config().clone();
    let api = api_routes()
        .route_layer(middleware::from_fn_with_state(state.clone(), auth))
        .route("/v1/health", get(health))
        .route_layer(middleware::from_fn_with_state(state.clone(), origin_guard))
        .layer(Extension(Scope::Client))
        .layer(Extension(Caller::Anonymous))
        .layer(DefaultBodyLimit::max(config.max_body))
        .with_state(state);
    let app = with_static_files(api, config.static_dir);
    if config.cors_origins.is_empty() {
        return app;
    }
    let origins: Vec<HeaderValue> = config
        .cors_origins
        .iter()
        .filter_map(|origin| HeaderValue::from_str(origin).ok())
        .collect();
    app.layer(
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(origins))
            .allow_methods([Method::GET, Method::POST])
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

// ── responses ───────────────────────────────────────────────────────

/// The response JSON with the status of its outcome.
pub(crate) fn reply(response: Response) -> HttpResponse {
    let status = match &response.outcome {
        Outcome::Ok(_) => StatusCode::OK,
        Outcome::Error(error) => status_for(error.kind),
    };
    (status, Json(response)).into_response()
}

pub(crate) fn error(
    kind: ErrorKind,
    message: impl Into<String>,
) -> ErrorResponse {
    ErrorResponse {
        kind,
        message: message.into(),
        hint: None,
        hints: Vec::new(),
        holder: None,
        eta_ms: None,
    }
}

fn error_reply(
    status: StatusCode,
    error: ErrorResponse,
) -> HttpResponse {
    let response = Response {
        id: None,
        outcome: Outcome::Error(error),
    };
    (status, Json(response)).into_response()
}

/// A refused request, replied as `{"error": ...}` with its status.
struct Rejected(StatusCode, ErrorResponse);

impl IntoResponse for Rejected {
    fn into_response(self) -> HttpResponse {
        error_reply(self.0, self.1)
    }
}

fn bad_request(message: impl Into<String>) -> Rejected {
    Rejected(
        StatusCode::BAD_REQUEST,
        error(ErrorKind::InvalidInput, message),
    )
}

/// The request body, or the error reply of a failed read (413 above the
/// body limit).
fn body(body: Result<Bytes, BytesRejection>) -> Result<Bytes, Rejected> {
    body.map_err(|rejection| {
        let status = rejection.status();
        let kind = if status == StatusCode::PAYLOAD_TOO_LARGE {
            ErrorKind::TooLarge
        } else {
            ErrorKind::InvalidInput
        };
        Rejected(status, error(kind, rejection.body_text()))
    })
}

// ── auth ────────────────────────────────────────────────────────────

/// The credential of `Authorization: Bearer <credential>`.
pub(crate) fn bearer(headers: &header::HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
}

/// The caller of a request on the store socket: the tenant of the secret
/// in `Authorization: Bearer`, else anonymous. A secret anywhere else (query
/// string, body) is not looked at. An unknown secret gets `unknown_tenant`
/// (404), so the client registers again.
async fn identify(
    State(state): State<AppState>,
    mut request: HttpRequest,
    next: Next,
) -> HttpResponse {
    let caller = match bearer(request.headers()) {
        None => Caller::Anonymous,
        Some(secret) => match state.host().authenticate(secret) {
            Ok(tenant) => Caller::Tenant(tenant),
            Err(err) => {
                let error = ErrorResponse::from(&err);
                return error_reply(status_for(error.kind), error);
            },
        },
    };
    request.extensions_mut().insert(caller);
    next.run(request).await
}

fn constant_time_eq(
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
/// come from the server's own origin or a configured CORS origin; without a
/// token the `Host` must be a loopback name (DNS rebinding). CLI, MCP and
/// other non-browser clients send no `Origin`.
async fn origin_guard(
    State(state): State<AppState>,
    request: HttpRequest,
    next: Next,
) -> HttpResponse {
    let headers = request.headers();
    let host = headers.get(header::HOST).and_then(|value| value.to_str().ok());
    if state.config().token.is_none() && host.is_some_and(|host| !is_loopback_host(host)) {
        return error_reply(
            StatusCode::FORBIDDEN,
            error(
                ErrorKind::Forbidden,
                "host not allowed: a server without a token only answers loopback host names",
            ),
        );
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|value| value.to_str().ok()) {
        let same_origin = host.is_some_and(|host| {
            origin == format!("http://{host}") || origin == format!("https://{host}")
        });
        let listed = state.config().cors_origins.iter().any(|allowed| allowed == origin);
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

/// Require the configured bearer token (`Authorization: Bearer <token>`,
/// or `?token=` on the WebSocket route).
async fn auth(
    State(state): State<AppState>,
    request: HttpRequest,
    next: Next,
) -> HttpResponse {
    let Some(token) = state.config().token.as_deref() else {
        return next.run(request).await;
    };
    let matches = |candidate: &str| {
        constant_time_eq(candidate.as_bytes(), token.as_bytes())
    };
    let by_header = bearer(request.headers()).is_some_and(matches);
    let by_query = request.uri().path() == "/v1/ws"
        && Query::<HashMap<String, String>>::try_from_uri(request.uri())
            .ok()
            .and_then(|query| {
                query.0.get("token").map(|candidate| matches(candidate))
            })
            .unwrap_or(false);
    if by_header || by_query {
        return next.run(request).await;
    }
    let mut response = error_reply(
        StatusCode::UNAUTHORIZED,
        error(ErrorKind::Forbidden, "missing or invalid bearer token"),
    );
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

// ── handlers ────────────────────────────────────────────────────────

async fn health(State(state): State<AppState>) -> HttpResponse {
    let info = state.info();
    Json(serde_json::json!({
        "status": "ok",
        "version": info.version,
        "build_id": info.build_id,
        "protocol": info.protocol,
        "pid": info.pid,
        "started_at": info.started_at,
        "graphs_open": state.open_graphs().await,
    }))
    .into_response()
}

/// Whether a request body is a control (`{"control": ...}`).
#[derive(Deserialize)]
struct Probe {
    #[serde(default)]
    control: Option<IgnoredAny>,
}

/// A graph [`Request`] or a [`ControlRequest`]; `?wait_ms=` bounds the
/// waits of a graph command for locks held by others.
async fn execute(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(scope): Extension<Scope>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    let parsed = (|| {
        known_params(&params, &["wait_ms"])?;
        let wait_ms = u64_param(&params, "wait_ms")?;
        let raw = body(raw)?;
        let control = serde_json::from_slice::<Probe>(&raw)
            .is_ok_and(|probe| probe.control.is_some());
        if control {
            return serde_json::from_slice::<ControlRequest>(&raw)
                .map(Err)
                .map_err(|err| bad_request(format!("invalid control: {err}")));
        }
        serde_json::from_slice::<Request>(&raw)
            .map(|request| Ok((request, wait_ms)))
            .map_err(|err| bad_request(format!("invalid request: {err}")))
    })();
    match parsed {
        Ok(Ok((request, wait_ms))) =>
            reply(state.execute_as(caller, request, wait_ms).await),
        Ok(Err(control)) =>
            control_reply(state.control(caller, scope, control).await),
        Err(rejected) => rejected.into_response(),
    }
}

/// The control response JSON with the status of its outcome.
pub(crate) fn control_reply(response: ControlResponse) -> HttpResponse {
    let status = match &response.outcome {
        ControlOutcome::Ok(_) => StatusCode::OK,
        ControlOutcome::Error(error) => status_for(error.kind),
    };
    (status, Json(response)).into_response()
}

/// Run control `name`: its fields are the JSON object of the body (empty:
/// none) plus the `graph` of the route.
async fn control_route(
    state: &AppState,
    caller: Caller,
    scope: Scope,
    params: &HashMap<String, String>,
    raw: Result<Bytes, BytesRejection>,
    name: &str,
    graph: Option<String>,
) -> HttpResponse {
    let control: Result<Control, Rejected> = (|| {
        known_params(params, &[])?;
        let raw = body(raw)?;
        let mut fields = if raw.iter().all(u8::is_ascii_whitespace) {
            Map::new()
        } else {
            match serde_json::from_slice::<Value>(&raw) {
                Ok(Value::Object(fields)) => fields,
                Ok(_) => return Err(bad_request("the body must be a JSON object")),
                Err(err) => return Err(bad_request(format!("invalid JSON: {err}"))),
            }
        };
        if fields.contains_key("control") {
            return Err(bad_request("the control is given by the route"));
        }
        if let Some(graph) = graph {
            if fields.insert("graph".into(), Value::String(graph)).is_some() {
                return Err(bad_request("the graph is given by the route"));
            }
        }
        fields.insert("control".into(), Value::String(name.into()));
        Control::deserialize(Value::Object(fields))
            .map_err(|err| bad_request(format!("invalid {name}: {err}")))
    })();
    match control {
        Ok(control) => control_reply(
            state.control(caller, scope, ControlRequest::new(control)).await,
        ),
        Err(rejected) => rejected.into_response(),
    }
}

async fn hello(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(scope): Extension<Scope>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, scope, &params, raw, "hello", None).await
}

async fn lease(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(scope): Extension<Scope>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, scope, &params, raw, "lease", None).await
}

async fn release(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(scope): Extension<Scope>,
    Path(graph): Path<String>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, scope, &params, raw, "release", Some(graph))
        .await
}

async fn close(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(scope): Extension<Scope>,
    Path(graph): Path<String>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, scope, &params, raw, "close", Some(graph))
        .await
}

async fn status(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(scope): Extension<Scope>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, scope, &params, raw, "status", None).await
}

async fn shutdown(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(scope): Extension<Scope>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, scope, &params, raw, "shutdown", None).await
}

async fn configure(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(scope): Extension<Scope>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, scope, &params, raw, "configure", None).await
}

async fn run(
    state: &AppState,
    caller: Caller,
    command: Command,
) -> HttpResponse {
    reply(state.execute_as(caller, Request::new(command), None).await)
}

async fn list(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Query(params): Params,
) -> HttpResponse {
    run_without_params(&state, caller, &params, Command::List).await
}

async fn info(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path(graph): Path<String>,
    Query(params): Params,
) -> HttpResponse {
    run_without_params(&state, caller, &params, Command::Info { graph }).await
}

async fn save(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path(graph): Path<String>,
    Query(params): Params,
) -> HttpResponse {
    run_without_params(&state, caller, &params, Command::Save { graph }).await
}

type Params = Query<HashMap<String, String>>;

/// Refuse query parameters a route does not know, so a misspelled or
/// removed option never runs as a different command.
fn known_params(
    params: &HashMap<String, String>,
    known: &[&str],
) -> Result<(), Rejected> {
    let mut unknown: Vec<&str> = params
        .keys()
        .map(String::as_str)
        .filter(|name| !known.contains(name))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    unknown.sort_unstable();
    let expected = if known.is_empty() {
        "this route takes none".to_string()
    } else {
        format!("expected {}", known.join(", "))
    };
    Err(bad_request(format!(
        "unknown query parameter{} {}; {expected}",
        if unknown.len() == 1 { "" } else { "s" },
        unknown.join(", ")
    )))
}

/// Run `command` unless the request has query parameters.
async fn run_without_params(
    state: &AppState,
    caller: Caller,
    params: &HashMap<String, String>,
    command: Command,
) -> HttpResponse {
    match known_params(params, &[]) {
        Ok(()) => run(state, caller, command).await,
        Err(rejected) => rejected.into_response(),
    }
}

/// A `snake_case` enum value of a query parameter.
fn enum_param<T: DeserializeOwned>(
    params: &HashMap<String, String>,
    name: &str,
) -> Result<Option<T>, Rejected> {
    params
        .get(name)
        .map(|value| {
            serde_json::from_value(serde_json::Value::String(value.clone()))
                .map_err(|_| bad_request(format!("invalid {name} '{value}'")))
        })
        .transpose()
}

fn u64_param(
    params: &HashMap<String, String>,
    name: &str,
) -> Result<Option<u64>, Rejected> {
    params
        .get(name)
        .map(|value| {
            value.parse().map_err(|_| {
                bad_request(format!(
                    "invalid {name} '{value}': expected a number"
                ))
            })
        })
        .transpose()
}

fn usize_param(
    params: &HashMap<String, String>,
    name: &str,
) -> Result<Option<usize>, Rejected> {
    params
        .get(name)
        .map(|value| {
            value.parse().map_err(|_| {
                bad_request(format!(
                    "invalid {name} '{value}': expected a number"
                ))
            })
        })
        .transpose()
}

/// A parameter in its text form (`FromStr`, e.g. `label_width=full`,
/// `span=0..200`).
fn parsed_param<T: std::str::FromStr<Err = String>>(
    params: &HashMap<String, String>,
    name: &str,
) -> Result<Option<T>, Rejected> {
    params
        .get(name)
        .map(|value| value.parse().map_err(bad_request))
        .transpose()
}

fn bool_param(
    params: &HashMap<String, String>,
    name: &str,
) -> Result<bool, Rejected> {
    match params.get(name).map(String::as_str) {
        None | Some("false" | "0" | "no") => Ok(false),
        Some("" | "true" | "1" | "yes") => Ok(true),
        Some(value) => Err(bad_request(format!(
            "invalid {name} '{value}': expected true or false"
        ))),
    }
}

/// Digits select a vertex by index, anything else by text.
fn vertex_ref(text: String) -> VertexRef {
    match text.parse() {
        Ok(index) if text.bytes().all(|b| b.is_ascii_digit()) =>
            VertexRef::Index(index),
        _ => VertexRef::Text(text),
    }
}

async fn search(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path(graph): Path<String>,
    Query(params): Params,
) -> HttpResponse {
    let command: Result<Command, Rejected> = (|| {
        known_params(&params, &["q", "view", "limit", "label_width"])?;
        let query = params
            .get("q")
            .cloned()
            .ok_or_else(|| bad_request("missing query parameter q"))?;
        let view: Option<SearchView> = enum_param(&params, "view")?;
        let limits = Limits {
            limit: usize_param(&params, "limit")?,
            label_width: parsed_param::<LabelWidth>(&params, "label_width")?,
            ..Limits::default()
        };
        Ok(Command::Search {
            graph,
            query,
            view: view.unwrap_or_default(),
            limits,
        })
    })();
    match command {
        Ok(command) => run(&state, caller, command).await,
        Err(rejected) => rejected.into_response(),
    }
}

async fn vertex(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path((graph, vertex)): Path<(String, String)>,
    Query(params): Params,
) -> HttpResponse {
    let command: Result<Command, Rejected> = (|| {
        known_params(&params, &["label_width", "span"])?;
        Ok(Command::Vertex {
            graph,
            vertex: vertex_ref(vertex),
            limits: Limits {
                label_width: parsed_param::<LabelWidth>(&params, "label_width")?,
                span: parsed_param::<Span>(&params, "span")?,
                ..Limits::default()
            },
        })
    })();
    match command {
        Ok(command) => run(&state, caller, command).await,
        Err(rejected) => rejected.into_response(),
    }
}

async fn render(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path(graph): Path<String>,
    Query(params): Params,
) -> HttpResponse {
    let command: Result<Command, Rejected> = (|| {
        known_params(
            &params,
            &["format", "root", "depth", "force", "label_width"],
        )?;
        let format: Option<RenderFormat> = enum_param(&params, "format")?;
        Ok(Command::Render {
            graph,
            format: format.unwrap_or_default(),
            root: params.get("root").cloned().map(vertex_ref),
            depth: usize_param(&params, "depth")?,
            gate: Gate {
                force: bool_param(&params, "force")?,
                ..Gate::default()
            },
            limits: Limits {
                label_width: parsed_param::<LabelWidth>(&params, "label_width")?,
                ..Limits::default()
            },
        })
    })();
    let command = match command {
        Ok(command) => command,
        Err(rejected) => return rejected.into_response(),
    };
    let response = state.execute_as(caller, Request::new(command), None).await;
    let content_type = match &response.outcome {
        Outcome::Ok(CommandResult::Render(output)) => match output.format {
            RenderFormat::Json => None,
            RenderFormat::Dot => Some("text/vnd.graphviz; charset=utf-8"),
            RenderFormat::Ascii
            | RenderFormat::AsciiDag
            | RenderFormat::Mermaid => Some("text/plain; charset=utf-8"),
        },
        _ => None,
    };
    match (content_type, response.outcome) {
        (Some(content_type), Outcome::Ok(CommandResult::Render(output))) => (
            [(header::CONTENT_TYPE, content_type)],
            Body::from(output.text.unwrap_or_default()),
        )
            .into_response(),
        (_, outcome) => reply(Response {
            id: response.id,
            outcome,
        }),
    }
}

async fn read(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path(graph): Path<String>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    let request: Result<Request, Rejected> = (|| {
        known_params(&params, &["split", "id", "label", "create", "dry_run"])?;
        // Removed; `false` from older clients is accepted and ignored.
        if bool_param(&params, "dry_run")? {
            return Err(bad_request(DRY_RUN_REMOVED));
        }
        let raw = body(raw)?;
        let text = String::from_utf8(Vec::from(raw)).map_err(|err| {
            bad_request(format!("request body is not valid UTF-8: {err}"))
        })?;
        let split: Option<Split> = enum_param(&params, "split")?;
        let id = u64_param(&params, "id")?;
        let command = Command::Read {
            graph,
            inputs: vec![Input::Text {
                text,
                label: params.get("label").cloned(),
            }],
            split: split.unwrap_or_default(),
            create: bool_param(&params, "create")?,
            save: SavePolicy::Auto,
            steps: false,
        };
        Ok(Request { id, command })
    })();
    match request {
        Ok(request) => reply(state.execute_as(caller, request, None).await),
        Err(rejected) => rejected.into_response(),
    }
}
