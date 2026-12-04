//! MCP over streamable HTTP at `/v1/mcp` (plan §5.6).
//!
//! The tools are the handlers of `context-mcp` ([`ContextServer`]) running
//! over the daemon's own host, so there is no second graph store. rmcp's
//! streamable-HTTP service does the protocol; [`Sessions`] is its session
//! manager:
//!
//! - every MCP session is a tenant of kind `mcp-http`, registered through
//!   [`AppState::register`] (bound to the request's token). The session id
//!   is a random value of its own, not the tenant's secret (the logs show
//!   session ids, and a secret is a credential); [`Sessions`] maps it to
//!   the tenant. Its name, `mcp-http:<token name>`, gets `:<clientInfo.name>`
//!   when `initialize` is parsed ([`Host::rename_tenant`]);
//! - the `GET` stream is the tenant's event channel, `DELETE` ends the
//!   tenant (its leases are released), and a session whose tenant ended
//!   (idle, revoked token, daemon exit) is unknown: `404`;
//! - a session belongs to the token that created it.
//!
//! Permissions come from the token (the tools' commands go through
//! [`AppState::execute_blocking`]), and the daemon reads no client paths:
//! the tools are served without their `files` parameter.

use std::{
    collections::HashMap,
    pin::Pin,
    sync::{
        Arc,
        Mutex,
        MutexGuard,
        OnceLock,
    },
    task::{
        Context,
        Poll,
    },
};

use axum::{
    body::Body,
    extract::{
        Request as HttpRequest,
        State,
    },
    http::Method,
    response::Response as HttpResponse,
    Extension,
};
use context_api::{
    host::{
        Caller,
        ChannelId,
        ExecOptions,
        Host,
        TenantId,
    },
    Backend,
    Control,
    ControlReply,
    ControlRequest,
    ApiError,
    ErrorKind,
    ErrorResponse,
    Event,
    EventSink,
    Request,
    Response,
    Secret,
    TenantKind,
};
use context_mcp::{
    Controls,
    ContextServer,
    DaemonAction,
    McpConfig,
};
use futures_util::{
    Stream,
    StreamExt,
};
use rmcp::transport::{
    streamable_http_server::{
        session::local::{
            create_local_session,
            EventId,
            LocalSessionManager,
            LocalSessionManagerError,
            SessionConfig,
            SessionError,
        },
        SessionId,
        SessionManager,
    },
    StreamableHttpServerConfig,
    StreamableHttpService,
    WorkerTransport,
};
use serde_json::{
    json,
    Value,
};

use crate::{
    routes::{
        error,
        error_reply,
        status_for,
    },
    state::{
        Access,
        AppState,
        WeakState,
    },
};

/// How long a session may take to send its `initialize` after the session
/// id was issued.
const INIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Longest client name in a session's tenant name (characters).
const MAX_CLIENT_NAME: usize = 64;

/// The client's name as printable ASCII of at most [`MAX_CLIENT_NAME`]
/// characters: control and non-ASCII characters are dropped. The token name
/// before it is never cut, so tokens stay distinguishable.
fn clean_client_name(name: &str) -> String {
    let printable: String = name.chars().filter(|c| c.is_ascii() && !c.is_ascii_control()).collect();
    printable.trim().chars().take(MAX_CLIENT_NAME).collect::<String>().trim_end().to_string()
}

/// What the rmcp service calls into during one HTTP request: the request's
/// state and access, and the session that `get_service` prepared for
/// `create_session` (they run one after the other for an `initialize`).
struct Scope {
    state: AppState,
    access: Access,
    pending: Mutex<Option<Arc<Slot>>>,
    /// Why `create_session` refused to register the session.
    refused: Mutex<Option<ErrorResponse>>,
}

tokio::task_local! {
    static SCOPE: Arc<Scope>;
}

/// The tenant of one MCP session, set once its session exists. Without one
/// (a request that rmcp serves without a session) the tools run as an
/// anonymous caller, with the token's permissions.
struct Slot {
    state: AppState,
    access: Access,
    tenant: OnceLock<TenantId>,
}

impl Slot {
    fn caller(&self) -> Caller {
        self.tenant.get().map_or(Caller::Anonymous, |tenant| Caller::Tenant(*tenant))
    }
}

/// The graph backend of a session's tools.
struct SlotBackend(Arc<Slot>);

impl Backend for SlotBackend {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        self.0
            .state
            .execute_blocking(self.0.caller(), &self.0.access, request, &ExecOptions::default())
    }

    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        let opts = ExecOptions {
            wait_ms: None,
            on_event: Some(on_event),
        };
        self.0
            .state
            .execute_blocking(self.0.caller(), &self.0.access, request, &opts)
    }
}

/// `context_daemon`, `context_open_graph` and `context_close_graph` of a
/// session: its own tenant's controls, within the token's permissions.
struct SlotControls(Arc<Slot>);

impl Controls for SlotControls {
    fn daemon(
        &self,
        action: DaemonAction,
    ) -> Result<Value, ErrorResponse> {
        match action {
            DaemonAction::Status | DaemonAction::Start => {
                let reply = self.control(Control::Status {})?;
                let ControlReply::Status { status } = reply else {
                    return Err(error(ErrorKind::Internal, "unexpected reply to status"));
                };
                Ok(json!({ "ok": { "daemon": {
                    "running": true,
                    "mode": "http",
                    "connected": true,
                    "status": status,
                } } }))
            },
            DaemonAction::Stop => Err(error(
                ErrorKind::Forbidden,
                "the daemon is stopped from its store socket (`context-cli daemon stop`), not over /v1/mcp",
            )),
        }
    }

    fn control(
        &self,
        control: Control,
    ) -> Result<ControlReply, ErrorResponse> {
        // Runs on a blocking thread of the runtime (the tools' control path).
        let slot = &self.0;
        tokio::runtime::Handle::current()
            .block_on(slot.state.control(slot.caller(), &slot.access, ControlRequest::new(control)))
            .into_result()
    }
}

/// One MCP session of the daemon.
struct Entry {
    handle: rmcp::transport::streamable_http_server::session::local::LocalSessionHandle,
    tenant: TenantId,
    public_id: String,
    secret: Secret,
    /// Sessions belong to the token that created them.
    grant: Option<Arc<crate::tokens::Grant>>,
}

/// The session manager of `/v1/mcp`: rmcp's local session workers, with the
/// lifetime of each decided by the host's tenant rule.
pub(crate) struct Sessions {
    state: WeakState,
    local: LocalSessionManager,
    entries: Mutex<HashMap<SessionId, Entry>>,
}

fn io_error(message: impl Into<String>) -> LocalSessionManagerError {
    LocalSessionManagerError::SessionError(SessionError::Io(std::io::Error::other(message.into())))
}

impl Sessions {
    fn host(&self) -> Option<Host> {
        self.state.upgrade().map(|state| state.host().clone())
    }

    /// Whether `id` is a live session of the request's token: its tenant
    /// has not ended. Counts as activity of the tenant.
    async fn alive(
        &self,
        id: &SessionId,
        access: &Access,
    ) -> bool {
        let (tenant, secret, owned) = {
            let entries = lock(&self.entries);
            match entries.get(id) {
                Some(entry) => (
                    entry.tenant,
                    entry.secret.clone(),
                    match (&entry.grant, access.grant()) {
                        (None, None) => true,
                        (Some(own), Some(other)) => Arc::ptr_eq(own, other),
                        _ => false,
                    },
                ),
                None => return false,
            }
        };
        let Some(host) = self.host() else { return false };
        match host.authenticate(secret.expose()) {
            Ok(current) if current == tenant => {
                owned && host.touch(tenant).is_ok()
            },
            _ => {
                self.end(id).await;
                false
            },
        }
    }

    /// Name the session's tenant after its client (`initialize` is parsed).
    fn rename(
        &self,
        id: &SessionId,
        client: &str,
    ) {
        let Some(host) = self.host() else { return };
        let (tenant, base) = {
            let entries = lock(&self.entries);
            let Some(entry) = entries.get(id) else { return };
            let base = match &entry.grant {
                Some(grant) => format!("mcp-http:{}", grant.name),
                None => "mcp-http".to_string(),
            };
            (entry.tenant, base)
        };
        let _ = host.rename_tenant(tenant, &format!("{base}:{client}"));
    }

    /// Remove a session and end its tenant: its leases are released.
    async fn end(
        &self,
        id: &SessionId,
    ) {
        let Some(entry) = lock(&self.entries).remove(id) else { return };
        let _ = self.local.sessions.write().await.remove(id);
        let _ = entry.handle.close().await;
        if let Some(state) = self.state.upgrade() {
            let host = state.host().clone();
            let tenant = entry.tenant;
            let _ = tokio::task::spawn_blocking(move || host.end_tenant(tenant)).await;
            state.forget_tenants(&[entry.public_id]);
        }
    }

    /// End the sessions whose tenant ended (idle, revoked token).
    pub(crate) async fn sweep(&self) {
        let Some(host) = self.host() else { return };
        let sessions: Vec<(SessionId, Secret)> = lock(&self.entries)
            .iter()
            .map(|(id, entry)| (id.clone(), entry.secret.clone()))
            .collect();
        for (id, secret) in sessions {
            if host.authenticate(secret.expose()).is_err() {
                self.end(&id).await;
            }
        }
    }

    pub(crate) async fn end_all(&self) {
        let ids: Vec<SessionId> = lock(&self.entries).keys().cloned().collect();
        for id in ids {
            self.end(&id).await;
        }
    }
}

/// A stream that closes the tenant's event channel when dropped (the client
/// closed its `GET`, or the session ended). Without a channel it is the
/// stream of a request, which the tenant's lifetime does not depend on.
struct Channel<S> {
    inner: S,
    open: Option<(Host, TenantId, ChannelId)>,
}

impl<S: Stream + Unpin> Stream for Channel<S> {
    type Item = S::Item;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

impl<S> Drop for Channel<S> {
    fn drop(&mut self) {
        if let Some((host, tenant, id)) = self.open.take() {
            host.close_channel(tenant, id);
        }
    }
}

impl SessionManager for Sessions {
    type Error = LocalSessionManagerError;
    type Transport = WorkerTransport<rmcp::transport::streamable_http_server::session::local::LocalSessionWorker>;

    async fn create_session(&self) -> Result<(SessionId, Self::Transport), Self::Error> {
        let scope = SCOPE
            .try_with(Arc::clone)
            .map_err(|_| io_error("a session is created outside a request"))?;
        let slot = lock(&scope.pending)
            .take()
            .ok_or_else(|| io_error("no session was prepared for this request"))?;
        let name = match scope.access.grant() {
            Some(grant) => format!("mcp-http:{}", grant.name),
            None => "mcp-http".to_string(),
        };
        let registration = scope
            .state
            .register(&name, TenantKind::McpHttp, 0, scope.state.info().protocol, &scope.access)
            .map_err(|err| {
                let message = err.message.clone();
                *lock(&scope.refused) = Some(err);
                io_error(message)
            })?;
        let id = SessionId::from(crate::tokens::generate());
        let mut config = SessionConfig::default();
        // The host's tenant rule decides when a session ends.
        config.keep_alive = None;
        config.init_timeout = Some(INIT_TIMEOUT);
        let (handle, worker) = create_local_session(id.clone(), config);
        self.local.sessions.write().await.insert(id.clone(), handle.clone());
        lock(&self.entries).insert(id.clone(), Entry {
            handle,
            tenant: registration.tenant,
            public_id: registration.public_id,
            secret: registration.secret,
            grant: scope.access.grant().cloned(),
        });
        let _ = slot.tenant.set(registration.tenant);
        Ok((id, WorkerTransport::spawn(worker)))
    }

    async fn initialize_session(
        &self,
        id: &SessionId,
        message: rmcp::model::ClientJsonRpcMessage,
    ) -> Result<rmcp::model::ServerJsonRpcMessage, Self::Error> {
        let client = serde_json::to_value(&message)
            .ok()
            .and_then(|message| message["params"]["clientInfo"]["name"].as_str().map(clean_client_name))
            .filter(|name| !name.is_empty());
        let reply = self.local.initialize_session(id, message).await;
        if let Some(client) = client {
            self.rename(id, &client);
        }
        reply
    }

    async fn has_session(
        &self,
        id: &SessionId,
    ) -> Result<bool, Self::Error> {
        let Ok(scope) = SCOPE.try_with(Arc::clone) else { return Ok(false) };
        Ok(self.alive(id, &scope.access).await)
    }

    async fn close_session(
        &self,
        id: &SessionId,
    ) -> Result<(), Self::Error> {
        self.end(id).await;
        Ok(())
    }

    async fn create_stream(
        &self,
        id: &SessionId,
        message: rmcp::model::ClientJsonRpcMessage,
    ) -> Result<
        impl Stream<Item = rmcp::transport::streamable_http_server::session::ServerSseMessage> + Send + Sync + 'static,
        Self::Error,
    > {
        self.local.create_stream(id, message).await
    }

    async fn accept_message(
        &self,
        id: &SessionId,
        message: rmcp::model::ClientJsonRpcMessage,
    ) -> Result<(), Self::Error> {
        self.local.accept_message(id, message).await
    }

    async fn create_standalone_stream(
        &self,
        id: &SessionId,
    ) -> Result<
        impl Stream<Item = rmcp::transport::streamable_http_server::session::ServerSseMessage> + Send + Sync + 'static,
        Self::Error,
    > {
        let stream = self.local.create_standalone_stream(id).await?;
        self.channel(id, stream)
    }

    async fn resume(
        &self,
        id: &SessionId,
        last_event_id: String,
    ) -> Result<
        impl Stream<Item = rmcp::transport::streamable_http_server::session::ServerSseMessage> + Send + Sync + 'static,
        Self::Error,
    > {
        last_event_id.parse::<EventId>()?;
        // An id with a request part (`<index>/<request>`) belongs to a
        // request's stream; the standalone stream is the tenant's channel.
        let standalone = !last_event_id.contains('/');
        let stream = self.local.resume(id, last_event_id).await?;
        if standalone {
            self.channel(id, stream)
        } else {
            Ok(Channel {
                inner: Box::pin(stream),
                open: None,
            })
        }
    }
}

impl Sessions {
    /// `stream` as the tenant's event channel. Channels of a tenant are
    /// counted one by one, so the previous stream of a reconnected client
    /// closing later does not close this one.
    fn channel<S: Stream + Send + Sync + 'static>(
        &self,
        id: &SessionId,
        stream: S,
    ) -> Result<Channel<Pin<Box<S>>>, LocalSessionManagerError> {
        let tenant = lock(&self.entries)
            .get(id)
            .map(|entry| entry.tenant)
            .ok_or_else(|| LocalSessionManagerError::SessionNotFound(id.clone()))?;
        let host = self.host().ok_or_else(|| io_error("the daemon is shutting down"))?;
        // The tools send their progress to their own requests; what the
        // channel carries is the tenant's liveness (§5.2).
        let sink: EventSink = Arc::new(|_: &Event| {});
        let channel = host
            .open_channel(tenant, sink)
            .map_err(|err: ApiError| io_error(err.to_string()))?;
        Ok(Channel {
            inner: Box::pin(stream),
            open: Some((host, tenant, channel)),
        })
    }
}

type Service = StreamableHttpService<ContextServer, Sessions>;

/// The `/v1/mcp` endpoint of a daemon.
pub(crate) struct Mcp {
    service: Service,
    sessions: Arc<Sessions>,
}

impl Mcp {
    pub(crate) fn new(state: &AppState) -> Self {
        let config = state.config();
        // Policies of the daemon: no client paths, deletes by the token's
        // `delete` permission (checked with every command).
        let mut mcp = McpConfig::new(&config.store_dir);
        mcp.allow_delete = true;
        mcp.render_cap = config.render_cap;
        let template = ContextServer::with_backend(Arc::new(Unbound), mcp).without_files();
        let factory = move || {
            let scope = SCOPE
                .try_with(Arc::clone)
                .map_err(|_| std::io::Error::other("a session is prepared outside a request"))?;
            let slot = Arc::new(Slot {
                state: scope.state.clone(),
                access: scope.access.clone(),
                tenant: OnceLock::new(),
            });
            *lock(&scope.pending) = Some(slot.clone());
            Ok(template
                .for_backend(Arc::new(SlotBackend(slot.clone())))
                .with_controls(Arc::new(SlotControls(slot))))
        };
        let sessions = Arc::new(Sessions {
            state: state.downgrade(),
            local: LocalSessionManager::default(),
            entries: Mutex::new(HashMap::new()),
        });
        let mut service_config = StreamableHttpServerConfig::default().disable_allowed_hosts();
        // The origin and host guard of the listener runs before.
        service_config.sse_keep_alive = Some(config.keepalive);
        service_config.max_request_body_bytes = config.max_body;
        Self {
            service: StreamableHttpService::new(factory, sessions.clone(), service_config),
            sessions,
        }
    }

    pub(crate) async fn sweep(&self) {
        self.sessions.sweep().await;
    }

    pub(crate) async fn end_all(&self) {
        self.sessions.end_all().await;
    }
}

/// The backend of the template: never used, every session has its own.
struct Unbound;

impl Backend for Unbound {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        Response::from_result(request.id, Err(ApiError::Internal("no session".into())))
    }
}

/// `/v1/mcp`: the rmcp service, within the request's access.
pub(crate) async fn route(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    request: HttpRequest,
) -> HttpResponse {
    let mcp = state.mcp();
    if request.method() == Method::DELETE {
        let id = request
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .map(|id| SessionId::from(id.to_string()));
        if let Some(id) = id {
            if !mcp.sessions.alive(&id, &access).await {
                return unknown_session();
            }
        }
    }
    let scope = Arc::new(Scope {
        state: state.clone(),
        access: access.clone(),
        pending: Mutex::new(None),
        refused: Mutex::new(None),
    });
    let response = SCOPE.scope(scope.clone(), mcp.service.handle(request)).await;
    if let Some(err) = lock(&scope.refused).take() {
        return error_reply(status_for(err.kind), err);
    }
    let (parts, body) = response.into_parts();
    // Streams end with the token or the listener.
    let ended = async move { access.ended().await };
    let body = Body::from_stream(Body::new(body).into_data_stream().take_until(ended));
    HttpResponse::from_parts(parts, body)
}

fn unknown_session() -> HttpResponse {
    let mut error = error(ErrorKind::UnknownTenant, "unknown or ended MCP session; send initialize again");
    error.hint = Some("the session ended (DELETE, idle or revoked token): start a new one with initialize".into());
    error_reply(status_for(ErrorKind::UnknownTenant), error)
}
