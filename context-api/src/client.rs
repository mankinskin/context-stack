//! Blocking client of a context server or store daemon (feature `client`).
//!
//! - [`RemoteBackend`]: a [`Backend`] that sends every [`Request`] to
//!   `POST /v1/execute` (ureq, no async runtime), plus the streamed
//!   `POST /v1/graphs/{g}/read` route for large texts, and the daemon's
//!   controls ([`RemoteBackend::control`], tenant registration with a new
//!   `hello` when the daemon no longer knows the tenant). It talks TCP to
//!   `--server URL`, or HTTP over the store daemon's Unix socket
//!   ([`RemoteBackend::unix`], a ureq connector for `UnixStream`);
//! - [`EventStream`] / [`EventWatcher`]: event subscriptions over the
//!   WebSocket route `GET /v1/ws` (tungstenite over TCP or the socket).
//!
//! Every socket connection is checked before anything is sent: the socket
//! must be owned by the expected uid (this process's), and the peer process
//! must run as that uid (`SO_PEERCRED` / `getpeereid`), so a socket planted
//! by another user receives nothing.
//!
//! Transport failures become [`Response`]s with [`ErrorKind::Io`] naming the
//! server URL (or socket), so callers handle remote and local errors alike.

use std::{
    collections::VecDeque,
    io::{
        self,
        Read,
        Write,
    },
    net::{
        TcpStream,
        ToSocketAddrs,
    },
    sync::{
        Arc,
        Mutex,
        MutexGuard,
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
    thread::JoinHandle,
    time::Duration,
};
#[cfg(unix)]
use std::{
    os::unix::net::UnixStream,
    path::{
        Path,
        PathBuf,
    },
};

use serde::Deserialize;
use serde_json::{
    Value,
    json,
};
use tungstenite::{
    Message,
    WebSocket,
    client::IntoClientRequest,
};

use crate::{
    Backend,
    Control,
    ControlReply,
    ControlRequest,
    ControlResponse,
    DaemonInfo,
    ErrorKind,
    ErrorResponse,
    Event,
    EventSink,
    Outcome,
    PROTOCOL_VERSION,
    Request,
    Response,
    Secret,
    TenantKind,
    Topic,
    progress::unique_request_id,
    types::Split,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Poll interval of [`EventWatcher`] threads (how fast they stop).
const WATCH_POLL: Duration = Duration::from_millis(50);
/// Base of request URLs on the daemon socket (the host is not used).
#[cfg(unix)]
const SOCKET_BASE: &str = "http://localhost";

/// `GET /v1/health`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Health {
    pub status: String,
    pub version: String,
    /// The daemon's identity; absent from servers before the daemon.
    #[serde(default)]
    pub build_id: Option<String>,
    #[serde(default)]
    pub protocol: Option<u32>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub started_at: Option<u64>,
    #[serde(default)]
    pub graphs_open: Vec<String>,
}

impl Health {
    /// The identity of the daemon that answered (protocol `0` when it
    /// reports none).
    pub fn daemon(&self) -> DaemonInfo {
        DaemonInfo {
            version: self.version.clone(),
            build_id: self.build_id.clone().unwrap_or_default(),
            protocol: self.protocol.unwrap_or(0),
            pid: self.pid.unwrap_or(0),
            started_at: self.started_at.unwrap_or(0),
        }
    }
}

fn error(
    kind: ErrorKind,
    message: impl Into<String>,
    hint: Option<String>,
) -> ErrorResponse {
    ErrorResponse {
        kind,
        message: message.into(),
        hint,
        hints: Vec::new(),
        holder: None,
        eta_ms: None,
    }
}

fn error_reply(
    id: Option<u64>,
    error: ErrorResponse,
) -> Response {
    Response {
        id,
        outcome: Outcome::Error(error),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Percent-encode a path segment.
fn encode_segment(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~')
        {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Where a [`RemoteBackend`] connects.
#[derive(Debug, Clone)]
enum Endpoint {
    Tcp,
    /// The store daemon's socket, which must belong to `uid` and be served
    /// by a process of `uid`.
    #[cfg(unix)]
    Unix { socket: PathBuf, uid: u32 },
}

/// Builds an agent that returns non-2xx replies as responses and ignores
/// proxy environment variables; on a socket it connects through
/// [`unix::Connector`].
fn build_agent(
    endpoint: &Endpoint,
    config: ureq::config::ConfigBuilder<ureq::typestate::AgentScope>,
) -> ureq::Agent {
    let config = config.http_status_as_error(false).proxy(None);
    match endpoint {
        Endpoint::Tcp => config.build().into(),
        #[cfg(unix)]
        Endpoint::Unix { socket, uid } => ureq::Agent::with_parts(
            config.build(),
            unix::Connector {
                socket: socket.clone(),
                uid: *uid,
            },
            unix::Resolver,
        ),
    }
}

/// The tenant this client registered as (`hello`).
struct Registration {
    name: String,
    kind: TenantKind,
    secret: Secret,
}

/// A [`Backend`] executing requests on a context server over HTTP, or on
/// the store daemon over its socket. Clones share the tenant registration.
#[derive(Clone)]
pub struct RemoteBackend {
    /// Base of request URLs.
    base: String,
    /// The server URL, or `unix:<socket>`, for messages.
    url: String,
    endpoint: Endpoint,
    token: Option<String>,
    agent: ureq::Agent,
    /// `?wait_ms=` of graph commands.
    wait_ms: Option<u64>,
    tenant: Arc<Mutex<Option<Registration>>>,
    /// The daemon's identity, for version hints.
    peer: Option<DaemonInfo>,
    notes: Arc<Mutex<Vec<String>>>,
}

impl std::fmt::Debug for RemoteBackend {
    fn fmt(
        &self,
        f: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        f.debug_struct("RemoteBackend")
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| "***"))
            .finish()
    }
}

impl RemoteBackend {
    /// `url` is the server base URL (`http://127.0.0.1:7878`).
    pub fn new(
        url: impl Into<String>,
        token: Option<String>,
    ) -> Self {
        let url = url.into().trim_end_matches('/').to_string();
        Self::with_endpoint(url.clone(), url, Endpoint::Tcp, token)
    }

    /// The store daemon at `socket`, which must be owned by this process's
    /// user and served by a process of that user.
    #[cfg(unix)]
    pub fn unix(socket: impl Into<PathBuf>) -> Self {
        Self::unix_as(socket, unix::current_uid())
    }

    /// [`Self::unix`], expecting `uid` as the socket's owner and peer.
    #[cfg(unix)]
    pub fn unix_as(
        socket: impl Into<PathBuf>,
        uid: u32,
    ) -> Self {
        let socket = socket.into();
        Self::with_endpoint(
            SOCKET_BASE.into(),
            format!("unix:{}", socket.display()),
            Endpoint::Unix { socket, uid },
            None,
        )
    }

    fn with_endpoint(
        base: String,
        url: String,
        endpoint: Endpoint,
        token: Option<String>,
    ) -> Self {
        let agent = build_agent(
            &endpoint,
            ureq::Agent::config_builder()
                .timeout_connect(Some(CONNECT_TIMEOUT)),
        );
        Self {
            base,
            url,
            endpoint,
            token: token.filter(|token| !token.is_empty()),
            agent,
            wait_ms: None,
            tenant: Arc::new(Mutex::new(None)),
            peer: None,
            notes: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Graph commands wait up to `wait` for a busy graph (`?wait_ms=`).
    pub fn with_wait(
        mut self,
        wait: Option<Duration>,
    ) -> Self {
        self.wait_ms = wait.map(|wait| u64::try_from(wait.as_millis()).unwrap_or(u64::MAX));
        self
    }

    /// The daemon's identity, named in version hints.
    pub fn with_peer(
        mut self,
        daemon: DaemonInfo,
    ) -> Self {
        self.peer = Some(daemon);
        self
    }

    /// The server URL, or `unix:<socket>`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The daemon socket, if this backend uses one.
    #[cfg(unix)]
    pub fn socket(&self) -> Option<&Path> {
        match &self.endpoint {
            Endpoint::Unix { socket, .. } => Some(socket),
            Endpoint::Tcp => None,
        }
    }

    /// Notes for the user since the last call (a renewed registration).
    pub fn take_notes(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.notes))
    }

    /// The bearer credential: the tenant secret once registered, else the
    /// token.
    fn credential(&self) -> Option<String> {
        lock(&self.tenant)
            .as_ref()
            .map(|tenant| tenant.secret.expose().to_string())
            .or_else(|| self.token.clone())
    }

    fn post(
        &self,
        agent: &ureq::Agent,
        path: &str,
    ) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
        self.authorize(agent.post(format!("{}{path}", self.base)))
    }

    fn get(
        &self,
        agent: &ureq::Agent,
        path: &str,
    ) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        self.authorize(agent.get(format!("{}{path}", self.base)))
    }

    fn authorize<B>(
        &self,
        request: ureq::RequestBuilder<B>,
    ) -> ureq::RequestBuilder<B> {
        match self.credential() {
            Some(credential) =>
                request.header("Authorization", format!("Bearer {credential}")),
            None => request,
        }
    }

    fn unreachable(
        &self,
        err: impl std::fmt::Display,
    ) -> ErrorResponse {
        match &self.endpoint {
            Endpoint::Tcp => error(
                ErrorKind::Io,
                format!("cannot reach server {}: {err}", self.url),
                Some(
                    "is `context-cli serve` running? check --server / CONTEXT_SERVER, or pass --daemon off"
                        .into(),
                ),
            ),
            #[cfg(unix)]
            Endpoint::Unix { socket, .. } => error(
                ErrorKind::Io,
                format!("cannot reach the store daemon at {}: {err}", socket.display()),
                Some("check it with `context-cli daemon status`, or run without it: --daemon off".into()),
            ),
        }
    }

    /// Adds a version hint to the rejection of a field or command the
    /// daemon does not know: requests reject unknown fields, so an older
    /// daemon refuses an option it does not have instead of ignoring it.
    fn explain(
        &self,
        error: &mut ErrorResponse,
    ) {
        if error.kind != ErrorKind::InvalidInput
            || !(error.message.contains("unknown field") || error.message.contains("unknown variant"))
        {
            return;
        }
        let peer = match &self.peer {
            Some(peer) => format!("version {}, protocol {}", peer.version, peer.protocol),
            None => "an older version".into(),
        };
        let hints = [
            format!(
                "the daemon ({peer}) does not know a field or command that this client (version {}, protocol {PROTOCOL_VERSION}) sent: it is probably older",
                env!("CARGO_PKG_VERSION")
            ),
            "restart it with this version: `context-cli daemon stop`, then run the command again (or run without it: --daemon off)".into(),
        ];
        error.hint = Some(hints[0].clone());
        error.hints.splice(0..0, hints);
    }

    /// Decode a reply: a `Response` body for any status; transport errors
    /// and foreign bodies become `Io` errors naming the URL.
    fn reply(
        &self,
        id: Option<u64>,
        result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Response {
        let (status, body) = match self.read_reply(result) {
            Ok(reply) => reply,
            Err(err) => return error_reply(id, err),
        };
        match serde_json::from_str::<Response>(&body) {
            Ok(mut response) => {
                if let Outcome::Error(error) = &mut response.outcome {
                    if status == 401 && error.hint.is_none() {
                        error.hint = Some(format!(
                            "the server {} requires a bearer token: pass --token or set CONTEXT_TOKEN",
                            self.url
                        ));
                    }
                    self.explain(error);
                }
                response.id = response.id.or(id);
                response
            },
            Err(err) => error_reply(id, self.foreign(status, &body, err)),
        }
    }

    /// The status and body of a reply.
    fn read_reply(
        &self,
        result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<(u16, String), ErrorResponse> {
        let response = result.map_err(|err| self.unreachable(err))?;
        let status = response.status().as_u16();
        let mut body = String::new();
        response
            .into_body()
            .into_reader()
            .read_to_string(&mut body)
            .map_err(|err| self.unreachable(err))?;
        Ok((status, body))
    }

    fn foreign(
        &self,
        status: u16,
        body: &str,
        err: impl std::fmt::Display,
    ) -> ErrorResponse {
        let excerpt: String = body.chars().take(200).collect();
        error(
            ErrorKind::Io,
            format!(
                "unexpected reply from {} (HTTP {status}, {err}): {}",
                self.url,
                excerpt.trim()
            ),
            Some("is this URL a context server?".into()),
        )
    }

    /// Whether `error` says that the daemon no longer knows this client's
    /// tenant, and a new `hello` succeeded (the request can be sent again:
    /// it was refused before it ran).
    fn renewed(
        &self,
        error: Option<&ErrorResponse>,
    ) -> bool {
        if error.is_none_or(|error| error.kind != ErrorKind::UnknownTenant) {
            return false;
        }
        let Some((name, kind)) = lock(&self.tenant)
            .as_ref()
            .map(|tenant| (tenant.name.clone(), tenant.kind))
        else {
            return false;
        };
        if self.hello(&name, kind).is_err() {
            return false;
        }
        lock(&self.notes).push(
            "the daemon restarted or ended this client's registration; registered again (pinned leases were lost)".into(),
        );
        true
    }

    fn error_of(response: &Response) -> Option<&ErrorResponse> {
        match &response.outcome {
            Outcome::Error(error) => Some(error),
            Outcome::Ok(_) => None,
        }
    }

    /// Register as a tenant (`hello`): requests carry its secret from now
    /// on, and a daemon that no longer knows it gets a new `hello`.
    pub fn register(
        &self,
        name: &str,
        kind: TenantKind,
    ) -> Result<DaemonInfo, ErrorResponse> {
        self.hello(name, kind)
    }

    /// Whether this client registered as a tenant.
    pub fn is_registered(&self) -> bool {
        lock(&self.tenant).is_some()
    }

    fn hello(
        &self,
        name: &str,
        kind: TenantKind,
    ) -> Result<DaemonInfo, ErrorResponse> {
        // `hello` carries the token (or nothing), never an old secret.
        *lock(&self.tenant) = None;
        let reply = self.control_once(Control::Hello {
            name: name.to_string(),
            kind,
            pid: std::process::id(),
            protocol: PROTOCOL_VERSION,
        })?;
        let ControlReply::Hello {
            tenant_secret,
            daemon,
            ..
        } = reply
        else {
            return Err(error(
                ErrorKind::Io,
                format!("unexpected reply to hello from {}: {reply:?}", self.url),
                None,
            ));
        };
        *lock(&self.tenant) = Some(Registration {
            name: name.to_string(),
            kind,
            secret: tenant_secret,
        });
        Ok(daemon)
    }

    /// Run a control of the daemon (as the registered tenant, else
    /// anonymously).
    pub fn control(
        &self,
        control: Control,
    ) -> Result<ControlReply, ErrorResponse> {
        let hello = matches!(control, Control::Hello { .. });
        match self.control_once(control.clone()) {
            Err(err) if !hello && self.renewed(Some(&err)) => self.control_once(control),
            result => result,
        }
    }

    fn control_once(
        &self,
        control: Control,
    ) -> Result<ControlReply, ErrorResponse> {
        let body = serde_json::to_string(&ControlRequest::new(control)).map_err(|err| {
            error(ErrorKind::Internal, format!("cannot encode the control: {err}"), None)
        })?;
        let result = self
            .post(&self.agent, "/v1/execute")
            .header("Content-Type", "application/json")
            .send(&body);
        let (status, body) = self.read_reply(result)?;
        let response = serde_json::from_str::<ControlResponse>(&body)
            .map_err(|err| self.foreign(status, &body, err))?;
        response.into_result().map_err(|mut err| {
            self.explain(&mut err);
            err
        })
    }

    /// Read one text through the streamed `POST /v1/graphs/{g}/read`
    /// route (no JSON encoding of the text; for large inputs). `id` tags
    /// the request (its progress events and the response).
    pub fn read_text(
        &self,
        graph: &str,
        label: Option<&str>,
        text: &str,
        split: Split,
        create: bool,
        id: Option<u64>,
    ) -> Response {
        let response = self.read_text_once(graph, label, text, split, create, id);
        if self.renewed(Self::error_of(&response)) {
            return self.read_text_once(graph, label, text, split, create, id);
        }
        response
    }

    fn read_text_once(
        &self,
        graph: &str,
        label: Option<&str>,
        text: &str,
        split: Split,
        create: bool,
        id: Option<u64>,
    ) -> Response {
        let split = match split {
            Split::None => "none",
            Split::Lines => "lines",
            Split::Paragraphs => "paragraphs",
        };
        let mut request = self
            .post(
                &self.agent,
                &format!("/v1/graphs/{}/read", encode_segment(graph)),
            )
            .header("Content-Type", "text/plain; charset=utf-8")
            .query("split", split)
            .query("create", if create { "true" } else { "false" });
        if let Some(label) = label {
            request = request.query("label", label);
        }
        if let Some(id) = id {
            request = request.query("id", &id.to_string());
        }
        self.reply(id, request.send(text))
    }

    /// `GET /v1/health` with the default timeouts.
    pub fn health(&self) -> Result<Health, ErrorResponse> {
        self.health_within(CONNECT_TIMEOUT)
    }

    /// `GET /v1/health`, failing if the server does not answer in time.
    pub fn health_within(
        &self,
        timeout: Duration,
    ) -> Result<Health, ErrorResponse> {
        let agent = build_agent(
            &self.endpoint,
            ureq::Agent::config_builder().timeout_global(Some(timeout)),
        );
        let response = self
            .get(&agent, "/v1/health")
            .call()
            .map_err(|err| self.unreachable(err))?;
        let mut body = String::new();
        response
            .into_body()
            .into_reader()
            .take(1 << 20)
            .read_to_string(&mut body)
            .map_err(|err| self.unreachable(err))?;
        serde_json::from_str::<Health>(&body).map_err(|err| {
            error(
                ErrorKind::Io,
                format!("unexpected health reply from {}: {err}", self.url),
                Some("is this URL a context server?".into()),
            )
        })
    }

    /// Open a WebSocket and subscribe to `topics` (all if empty) of `graph`.
    /// A registered tenant's WebSocket is also its event channel: it
    /// receives the tenant's request events and the events of the graphs
    /// it leases.
    pub fn subscribe(
        &self,
        graph: &str,
        topics: &[Topic],
    ) -> Result<EventStream, ErrorResponse> {
        let mut stream = self.events()?;
        stream.subscribe(graph, topics)?;
        Ok(stream)
    }

    /// A WebSocket without subscriptions.
    pub fn events(&self) -> Result<EventStream, ErrorResponse> {
        let credential = self.credential();
        let stream = match &self.endpoint {
            Endpoint::Tcp => EventStream::connect(&self.url, credential.as_deref()),
            #[cfg(unix)]
            Endpoint::Unix { socket, uid } =>
                EventStream::connect_unix(socket, *uid, credential.as_deref()),
        };
        match stream {
            Err(err) if self.renewed(Some(&err)) => {
                let credential = self.credential();
                match &self.endpoint {
                    Endpoint::Tcp => EventStream::connect(&self.url, credential.as_deref()),
                    #[cfg(unix)]
                    Endpoint::Unix { socket, uid } =>
                        EventStream::connect_unix(socket, *uid, credential.as_deref()),
                }
            },
            result => result,
        }
    }

    /// Subscribe and call `on_event` for every event on a background
    /// thread until the returned watcher is dropped. The subscription is
    /// active when this returns.
    pub fn watch(
        &self,
        graph: &str,
        topics: &[Topic],
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<EventWatcher, ErrorResponse> {
        Ok(EventWatcher::spawn(self.subscribe(graph, topics)?, on_event))
    }

    /// Open a WebSocket without subscriptions and call `on_event` for its
    /// events until the watcher is dropped: for a registered tenant, its
    /// event channel (its requests' events, events of the graphs it
    /// leases), which also keeps its pinned leases.
    pub fn watch_channel(
        &self,
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<EventWatcher, ErrorResponse> {
        Ok(EventWatcher::spawn(self.events()?, on_event))
    }

    /// Watch the `read_progress`, `wait` and `wait_end` events of `graph`
    /// tagged with request `id` (untagged events and those of other
    /// requests are dropped).
    pub fn watch_request(
        &self,
        graph: &str,
        id: u64,
        mut on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<EventWatcher, ErrorResponse> {
        self.watch(graph, &[Topic::ReadProgress, Topic::Wait], move |event| {
            let request = match &event {
                Event::ReadProgress { request, .. } => *request,
                Event::Wait { request_id, .. } | Event::WaitEnd { request_id, .. } =>
                    *request_id,
                _ => None,
            };
            if request == Some(id) {
                on_event(event);
            }
        })
    }

    fn execute_once(
        &self,
        id: Option<u64>,
        body: &str,
    ) -> Response {
        let path = match self.wait_ms {
            Some(wait_ms) => format!("/v1/execute?wait_ms={wait_ms}"),
            None => "/v1/execute".into(),
        };
        let result = self
            .post(&self.agent, &path)
            .header("Content-Type", "application/json")
            .send(body);
        self.reply(id, result)
    }
}

impl Backend for RemoteBackend {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        let id = request.id;
        let body = match serde_json::to_string(&request) {
            Ok(body) => body,
            Err(err) =>
                return error_reply(
                    id,
                    error(
                        ErrorKind::Internal,
                        format!("cannot encode request: {err}"),
                        None,
                    ),
                ),
        };
        let response = self.execute_once(id, &body);
        if self.renewed(Self::error_of(&response)) {
            return self.execute_once(id, &body);
        }
        response
    }

    /// Runs the request under a fresh wire id (a caller's id may be shared
    /// by concurrent calls) and forwards the progress and wait events of
    /// exactly that id; the response carries the caller's id. Events still
    /// in flight when the response arrives may be dropped.
    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        let Some(graph) = request.command.graph().map(str::to_string) else {
            return self.execute(request);
        };
        let Request { id, command } = request;
        let wire = unique_request_id();
        let watcher = self
            .watch_request(&graph, wire, move |event| on_event(&event))
            .map_err(|err| {
                tracing::warn!(
                    "no read progress from {}: {}",
                    self.url,
                    err.message
                )
            })
            .ok();
        let mut response = self.execute(Request {
            id: Some(wire),
            command,
        });
        drop(watcher);
        response.id = id;
        response
    }
}

/// The connection under a WebSocket.
enum Stream {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(UnixStream),
}

impl Stream {
    fn set_read_timeout(
        &self,
        timeout: Option<Duration>,
    ) -> io::Result<()> {
        match self {
            Stream::Tcp(stream) => stream.set_read_timeout(timeout),
            #[cfg(unix)]
            Stream::Unix(stream) => stream.set_read_timeout(timeout),
        }
    }
}

impl Read for Stream {
    fn read(
        &mut self,
        buf: &mut [u8],
    ) -> io::Result<usize> {
        match self {
            Stream::Tcp(stream) => stream.read(buf),
            #[cfg(unix)]
            Stream::Unix(stream) => stream.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(
        &mut self,
        buf: &[u8],
    ) -> io::Result<usize> {
        match self {
            Stream::Tcp(stream) => stream.write(buf),
            #[cfg(unix)]
            Stream::Unix(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Tcp(stream) => stream.flush(),
            #[cfg(unix)]
            Stream::Unix(stream) => stream.flush(),
        }
    }
}

/// A WebSocket connection receiving events (`GET /v1/ws`).
pub struct EventStream {
    socket: WebSocket<Stream>,
    url: String,
    next_id: u64,
    pending: VecDeque<Event>,
}

impl EventStream {
    /// Connect to the server at `url` (`http://HOST:PORT[/prefix]`).
    pub fn connect(
        url: &str,
        token: Option<&str>,
    ) -> Result<Self, ErrorResponse> {
        let base = url.trim_end_matches('/');
        let unreachable = |err: &dyn std::fmt::Display| {
            error(
                ErrorKind::Io,
                format!("cannot open a WebSocket to {base}: {err}"),
                None,
            )
        };
        let rest = base.strip_prefix("http://").ok_or_else(|| {
            error(
                ErrorKind::Unsupported,
                format!(
                    "unsupported server URL '{base}': only http:// is supported"
                ),
                None,
            )
        })?;
        let (authority, prefix) =
            rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let host_port = if authority
            .rsplit_once(':')
            .is_some_and(|(_, port)| port.parse::<u16>().is_ok())
        {
            authority.to_string()
        } else {
            format!("{authority}:80")
        };
        let addr = host_port
            .to_socket_addrs()
            .map_err(|err| unreachable(&err))?
            .next()
            .ok_or_else(|| unreachable(&"address resolves to nothing"))?;
        let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
            .map_err(|err| unreachable(&err))?;
        Self::handshake(
            Stream::Tcp(stream),
            &format!("ws://{authority}{prefix}/v1/ws"),
            base,
            token,
        )
    }

    /// Connect to the store daemon at `socket` (owner and peer checked
    /// against `uid`), authenticated by `credential` (a tenant secret).
    #[cfg(unix)]
    pub fn connect_unix(
        socket: &Path,
        uid: u32,
        credential: Option<&str>,
    ) -> Result<Self, ErrorResponse> {
        let label = format!("unix:{}", socket.display());
        let stream = unix::connect_checked(socket, uid).map_err(|err| {
            error(
                ErrorKind::Io,
                format!("cannot open a WebSocket to the store daemon at {}: {err}", socket.display()),
                None,
            )
        })?;
        Self::handshake(Stream::Unix(stream), "ws://localhost/v1/ws", &label, credential)
    }

    fn handshake(
        stream: Stream,
        uri: &str,
        base: &str,
        token: Option<&str>,
    ) -> Result<Self, ErrorResponse> {
        let unreachable = |err: &dyn std::fmt::Display| {
            error(
                ErrorKind::Io,
                format!("cannot open a WebSocket to {base}: {err}"),
                None,
            )
        };
        stream
            .set_read_timeout(Some(CONNECT_TIMEOUT))
            .map_err(|err| unreachable(&err))?;
        let mut request = uri
            .into_client_request()
            .map_err(|err| unreachable(&err))?;
        if let Some(token) = token.filter(|token| !token.is_empty()) {
            let value = format!("Bearer {token}").parse().map_err(|_| {
                error(ErrorKind::InvalidInput, "invalid token", None)
            })?;
            request.headers_mut().insert("Authorization", value);
        }
        let (socket, _) =
            tungstenite::client(request, stream).map_err(|err| match err {
                tungstenite::HandshakeError::Failure(
                    tungstenite::Error::Http(response),
                ) if response.status() == 401 => error(
                    ErrorKind::Forbidden,
                    format!("{base}: missing or invalid bearer token"),
                    Some("pass --token or set CONTEXT_TOKEN".into()),
                ),
                tungstenite::HandshakeError::Failure(
                    tungstenite::Error::Http(response),
                ) if response.status() == 404 => error(
                    ErrorKind::UnknownTenant,
                    format!("{base}: unknown tenant"),
                    None,
                ),
                err => unreachable(&err),
            })?;
        Ok(Self {
            socket,
            url: base.to_string(),
            next_id: 1,
            pending: VecDeque::new(),
        })
    }

    fn closed(
        &self,
        err: impl std::fmt::Display,
    ) -> ErrorResponse {
        error(
            ErrorKind::Io,
            format!("WebSocket to {} failed: {err}", self.url),
            None,
        )
    }

    /// Send a control message and wait for its reply; events received in
    /// between are queued.
    fn call(
        &mut self,
        mut message: Value,
    ) -> Result<Value, ErrorResponse> {
        let id = self.next_id;
        self.next_id += 1;
        message["id"] = json!(id);
        self.socket
            .send(Message::text(message.to_string()))
            .map_err(|err| self.closed(err))?;
        self.socket
            .get_ref()
            .set_read_timeout(Some(CONNECT_TIMEOUT))
            .map_err(|err| self.closed(err))?;
        loop {
            let value = match self.read_value()? {
                Some(value) => value,
                None => return Err(self.closed("no reply")),
            };
            if value.get("event").is_some() {
                if let Ok(event) = serde_json::from_value(value) {
                    self.pending.push_back(event);
                }
                continue;
            }
            if value.get("id") != Some(&json!(id)) {
                continue;
            }
            if let Some(error) = value.get("error") {
                return Err(serde_json::from_value(error.clone())
                    .unwrap_or_else(|_| {
                        self.closed(format!("error reply {error}"))
                    }));
            }
            return Ok(value.get("ok").cloned().unwrap_or(Value::Null));
        }
    }

    /// Receive `topics` (all if empty) of `graph` from now on.
    pub fn subscribe(
        &mut self,
        graph: &str,
        topics: &[Topic],
    ) -> Result<(), ErrorResponse> {
        self.call(json!({ "subscribe": { "graph": graph, "topics": topics } }))
            .map(drop)
    }

    /// Stop receiving events of `graph`.
    pub fn unsubscribe(
        &mut self,
        graph: &str,
    ) -> Result<(), ErrorResponse> {
        self.call(json!({ "unsubscribe": { "graph": graph } }))
            .map(drop)
    }

    /// The next JSON message; `Ok(None)` on a read timeout.
    fn read_value(&mut self) -> Result<Option<Value>, ErrorResponse> {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) =>
                    return serde_json::from_str(text.as_str())
                        .map(Some)
                        .map_err(|err| self.closed(err)),
                Ok(Message::Close(_)) =>
                    return Err(self.closed("closed by the server")),
                Ok(_) => {},
                Err(tungstenite::Error::Io(err))
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                    return Ok(None),
                Err(err) => return Err(self.closed(err)),
            }
        }
    }

    /// The next event, waiting at most `timeout` (`None`: forever).
    /// `Ok(None)` on timeout; an error once the connection is closed.
    pub fn recv_timeout(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Option<Event>, ErrorResponse> {
        if let Some(event) = self.pending.pop_front() {
            return Ok(Some(event));
        }
        self.socket
            .get_ref()
            .set_read_timeout(timeout.map(|t| t.max(Duration::from_millis(1))))
            .map_err(|err| self.closed(err))?;
        loop {
            let Some(value) = self.read_value()? else {
                return Ok(None);
            };
            if value.get("event").is_some()
                && let Ok(event) = serde_json::from_value(value)
            {
                return Ok(Some(event));
            }
        }
    }

    /// Close the connection.
    pub fn close(mut self) {
        let _ = self.socket.close(None);
        let _ = self.socket.flush();
    }
}

impl Iterator for EventStream {
    type Item = Event;

    /// Blocks until the next event; ends when the connection closes.
    fn next(&mut self) -> Option<Event> {
        loop {
            match self.recv_timeout(None) {
                Ok(Some(event)) => return Some(event),
                Ok(None) => {},
                Err(_) => return None,
            }
        }
    }
}

/// A background subscription started by [`RemoteBackend::watch`]; stops
/// (and closes its WebSocket) when dropped.
pub struct EventWatcher {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl EventWatcher {
    fn spawn(
        mut stream: EventStream,
        mut on_event: impl FnMut(Event) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                match stream.recv_timeout(Some(WATCH_POLL)) {
                    Ok(Some(event)) => on_event(event),
                    Ok(None) => {},
                    Err(_) => return,
                }
            }
            // Deliver what already arrived (events sent before the reply
            // that ended the watch), for at most one more poll interval.
            let drain = std::time::Instant::now() + WATCH_POLL;
            while std::time::Instant::now() < drain
                && let Ok(Some(event)) = stream.recv_timeout(Some(Duration::from_millis(5)))
            {
                on_event(event);
            }
            stream.close();
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for EventWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// HTTP over the store daemon's Unix socket: a ureq connector whose
/// connections are checked like every socket connection of this module.
#[cfg(unix)]
pub mod unix {
    use std::{
        io::{
            self,
            Read,
            Write,
        },
        net::{
            Shutdown,
            SocketAddr,
        },
        os::unix::{
            fs::{
                FileTypeExt,
                MetadataExt,
            },
            io::AsRawFd,
            net::UnixStream,
        },
        path::{
            Path,
            PathBuf,
        },
        sync::{
            Arc,
            Weak,
        },
    };

    use ureq::{
        Timeout,
        http::Uri,
        unversioned::{
            resolver::{
                ResolvedSocketAddrs,
                Resolver as UreqResolver,
            },
            transport::{
                Buffers,
                ConnectionDetails,
                Connector as UreqConnector,
                LazyBuffers,
                NextTimeout,
                ShutdownHandle,
                Transport as UreqTransport,
            },
        },
    };

    /// The uid of this process.
    pub fn current_uid() -> u32 {
        // SAFETY: getuid has no preconditions and cannot fail.
        unsafe { libc::getuid() }
    }

    /// Refuse a socket that is not a socket or not owned by `uid` (a
    /// socket planted by another user), before connecting to it.
    pub fn check_owner(
        socket: &Path,
        uid: u32,
    ) -> io::Result<()> {
        let meta = std::fs::symlink_metadata(socket)?;
        if !meta.file_type().is_socket() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a socket", socket.display()),
            ));
        }
        if meta.uid() != uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the socket {} is owned by uid {}, not by this user (uid {uid}); refusing to use it",
                    socket.display(),
                    meta.uid()
                ),
            ));
        }
        Ok(())
    }

    /// The uid of the process at the other end of `stream`.
    #[cfg(target_os = "linux")]
    pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `cred` and `len` are valid for writes of the sizes given.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(cred.uid)
    }

    /// The uid of the process at the other end of `stream`.
    #[cfg(not(target_os = "linux"))]
    pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
        let mut uid = 0;
        let mut gid = 0;
        // SAFETY: `uid` and `gid` are valid for writes.
        let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(uid)
    }

    /// Connect to `socket` after checking its owner, and check that the
    /// peer runs as `uid` before anything is sent.
    pub fn connect_checked(
        socket: &Path,
        uid: u32,
    ) -> io::Result<UnixStream> {
        check_owner(socket, uid)?;
        let stream = UnixStream::connect(socket)?;
        let peer = peer_uid(&stream)?;
        if peer != uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the process serving {} runs as uid {peer}, not as this user (uid {uid}); refusing to use it",
                    socket.display()
                ),
            ));
        }
        Ok(stream)
    }

    /// Connects every request to the daemon socket, whatever the URL's
    /// host.
    #[derive(Debug)]
    pub struct Connector {
        pub(super) socket: PathBuf,
        pub(super) uid: u32,
    }

    impl UreqConnector<()> for Connector {
        type Out = Transport;

        fn connect(
            &self,
            details: &ConnectionDetails,
            _chained: Option<()>,
        ) -> Result<Option<Transport>, ureq::Error> {
            let stream = Arc::new(Shared(connect_checked(&self.socket, self.uid)?));
            (details.register_shutdown)(Arc::downgrade(&stream) as Weak<dyn ShutdownHandle>)?;
            Ok(Some(Transport {
                stream,
                buffers: LazyBuffers::new(
                    details.config.input_buffer_size(),
                    details.config.output_buffer_size(),
                ),
            }))
        }
    }

    /// No DNS: the socket is the address.
    #[derive(Debug)]
    pub struct Resolver;

    impl UreqResolver for Resolver {
        fn resolve(
            &self,
            _uri: &Uri,
            _config: &ureq::config::Config,
            _timeout: NextTimeout,
        ) -> Result<ResolvedSocketAddrs, ureq::Error> {
            let mut addrs = self.empty();
            addrs.push(SocketAddr::from(([127, 0, 0, 1], 80)));
            Ok(addrs)
        }
    }

    #[derive(Debug)]
    struct Shared(UnixStream);

    impl ShutdownHandle for Shared {
        fn shutdown(&self) {
            let _ = self.0.shutdown(Shutdown::Both);
        }
    }

    /// An HTTP/1.1 connection over the socket.
    #[derive(Debug)]
    pub struct Transport {
        stream: Arc<Shared>,
        buffers: LazyBuffers,
    }

    fn timed_out(
        err: io::Error,
        reason: Timeout,
    ) -> ureq::Error {
        match err.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => ureq::Error::Timeout(reason),
            _ => ureq::Error::Io(err),
        }
    }

    impl UreqTransport for Transport {
        fn buffers(&mut self) -> &mut dyn Buffers {
            &mut self.buffers
        }

        fn transmit_output(
            &mut self,
            amount: usize,
            timeout: NextTimeout,
        ) -> Result<(), ureq::Error> {
            let timeout = timeout.for_write();
            if timeout.after.is_zero() {
                return Err(ureq::Error::Timeout(timeout.reason));
            }
            self.stream.0.set_write_timeout(timeout.not_zero().map(|t| *t))?;
            let output = &self.buffers.output()[..amount];
            (&self.stream.0)
                .write_all(output)
                .map_err(|err| timed_out(err, timeout.reason))
        }

        fn await_input(
            &mut self,
            timeout: NextTimeout,
        ) -> Result<bool, ureq::Error> {
            let timeout = timeout.for_read();
            if timeout.after.is_zero() {
                return Err(ureq::Error::Timeout(timeout.reason));
            }
            self.stream.0.set_read_timeout(timeout.not_zero().map(|t| *t))?;
            let input = self.buffers.input_append_buf();
            let amount = loop {
                match (&self.stream.0).read(input) {
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    result => break result,
                }
            }
            .map_err(|err| timed_out(err, timeout.reason))?;
            self.buffers.input_appended(amount);
            Ok(amount > 0)
        }

        fn is_open(&mut self) -> bool {
            let stream = &self.stream.0;
            if stream.set_nonblocking(true).is_err() {
                return false;
            }
            let mut buf = [0];
            let open = matches!(
                (&*stream).read(&mut buf),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock
            );
            stream.set_nonblocking(false).is_ok() && open
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_segments() {
        assert_eq!(encode_segment("corpus-1.v2_x"), "corpus-1.v2_x");
        assert_eq!(encode_segment("a/b c"), "a%2Fb%20c");
    }

    /// An older daemon rejects a field it does not know (requests deny
    /// unknown fields); the client explains that as a version mismatch.
    #[test]
    fn an_unknown_field_rejection_gives_a_version_hint() {
        use std::io::{
            BufRead,
            BufReader,
        };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            let body = r#"{"error":{"kind":"invalid_input","message":"invalid request: unknown field `split_mode`, expected one of `graph`, `inputs`"}}"#;
            write!(
                &stream,
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let backend = RemoteBackend::new(url, None).with_peer(DaemonInfo {
            version: "0.0.9".into(),
            build_id: "old".into(),
            protocol: PROTOCOL_VERSION,
            pid: 1,
            started_at: 0,
        });
        let response = backend.execute(Request::new(crate::Command::List));
        server.join().unwrap();
        let Outcome::Error(error) = response.outcome else {
            panic!("expected an error")
        };
        assert_eq!(error.kind, ErrorKind::InvalidInput);
        assert!(error.hints[0].contains("the daemon (version 0.0.9, protocol 1) does not know a field"), "{error:?}");
        assert!(error.hints[1].contains("context-cli daemon stop"), "{error:?}");
        assert_eq!(error.hint.as_deref(), Some(error.hints[0].as_str()));
    }

    #[test]
    fn unreachable_server_is_an_io_error_naming_the_url() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url = format!("http://127.0.0.1:{port}");
        let backend = RemoteBackend::new(format!("{url}/"), None);
        assert_eq!(backend.url(), url);
        let response = backend.execute(Request::new(crate::Command::List));
        let Outcome::Error(error) = response.outcome else {
            panic!("expected an error")
        };
        assert_eq!(error.kind, ErrorKind::Io);
        assert!(error.message.contains(&url), "{}", error.message);
    }
}
