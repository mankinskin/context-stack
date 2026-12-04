//! Shared server state: the [`Host`] (session, tenants, leases and writer
//! queues), the daemon-wide event channel, and the runtime settings of a
//! store daemon.

use std::{
    collections::{
        HashMap,
        HashSet,
    },
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{
            AtomicBool,
            AtomicU32,
            Ordering,
        },
        Arc,
        Mutex,
        MutexGuard,
        OnceLock,
        Weak,
    },
    time::{
        Duration,
        SystemTime,
        UNIX_EPOCH,
    },
};

use context_api::{
    daemon::BinaryIdentity,
    host::{
        Caller,
        ExecOptions,
        Host,
        HostConfig,
        HostTiming,
        Registration,
        TenantId,
    },
    types::{
        Input,
        Limits,
    },
    ApiError,
    Command,
    Control,
    ControlOutcome,
    ControlReply,
    ControlRequest,
    ControlResponse,
    DaemonInfo,
    DaemonSave,
    DaemonSettings,
    DaemonStatus,
    ErrorKind,
    ErrorResponse,
    Event,
    ListenerInfo,
    Request,
    Response,
    SaveMode,
    Secret,
    Session,
    TenantKind,
    TokenPermission,
    PROTOCOL_VERSION,
};
use tokio::{
    net::TcpListener,
    sync::{
        broadcast,
        mpsc,
        watch,
    },
    task::JoinHandle,
};
use tokio_util::{
    sync::CancellationToken,
    task::TaskTracker,
};

use crate::{
    mcp::Mcp,
    args::{
        parse_addr,
        SaveArg,
    },
    routes::{
        error,
        public_router,
    },
    tokens::{
        self,
        Grant,
        Lookup,
        Tokens,
    },
    Error,
    ServerConfig,
    EVENT_CAPACITY,
};

/// Which operations a listener allows (plan §5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The store socket (same user): every command and control; requests
    /// are identified by the tenant secret in `Authorization`.
    Admin,
    /// A public TCP listener: graph commands, `hello`, `lease`, `release`,
    /// `close` and `status`, limited by the permissions of the client's
    /// token; the daemon-wide controls are refused.
    Client,
}

/// Who a request on a listener is: its scope and, on a public listener, the
/// token that authenticated it.
#[derive(Clone)]
pub struct Access {
    scope: Scope,
    grant: Option<Arc<Grant>>,
    /// Cancelled when the listener that accepted the request stops.
    stop: Option<CancellationToken>,
}

impl Access {
    /// Access through the store socket.
    pub fn admin() -> Self {
        Self {
            scope: Scope::Admin,
            grant: None,
            stop: None,
        }
    }

    pub(crate) fn client(
        grant: Arc<Grant>,
        stop: CancellationToken,
    ) -> Self {
        Self {
            scope: Scope::Client,
            grant: Some(grant),
            stop: Some(stop),
        }
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// The token behind the request (none on the socket).
    pub(crate) fn grant(&self) -> Option<&Arc<Grant>> {
        self.grant.as_ref()
    }

    /// Resolves when the request's token is revoked or its listener stops
    /// (never on the socket).
    pub(crate) async fn ended(&self) {
        let stopped = async {
            match &self.stop {
                Some(stop) => stop.cancelled().await,
                None => std::future::pending().await,
            }
        };
        let revoked = async {
            match &self.grant {
                Some(grant) => grant.revoked().cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = stopped => {},
            _ = revoked => {},
        }
    }

    /// Whether the token (if any) allows `needed`; `None` needs only a
    /// valid token.
    fn check(
        &self,
        needed: Option<TokenPermission>,
    ) -> Result<(), ErrorResponse> {
        match &self.grant {
            Some(grant) => grant.require(needed),
            None => Ok(()),
        }
    }
}

/// Whether `command` is one of the trace-log commands, which read and
/// delete files in the daemon's store and are admin-scope only.
fn is_log_command(command: &Command) -> bool {
    matches!(
        command.name(),
        "list_logs" | "get_log" | "query_log" | "analyze_log" | "search_logs" | "delete_log" | "delete_logs"
    )
}

/// The permission a client token needs for a graph command.
fn command_permission(command: &Command) -> TokenPermission {
    match command {
        Command::Delete { .. }
        | Command::New { overwrite: true, .. }
        | Command::Create { overwrite: true, .. }
        | Command::Import { overwrite: true, .. } => TokenPermission::Delete,
        Command::New { .. }
        | Command::Create { .. }
        | Command::Import { .. }
        | Command::Read { .. }
        | Command::Save { .. }
        | Command::Close { .. } => TokenPermission::Write,
        Command::List
        | Command::Info { .. }
        | Command::Search { .. }
        | Command::Vertex { .. }
        | Command::Inputs { .. }
        | Command::Validate { .. }
        | Command::Render { .. }
        | Command::Export { .. } => TokenPermission::Query,
        // The trace-log commands: only their deletions change anything.
        other => match other.name() {
            "delete_log" | "delete_logs" => TokenPermission::Delete,
            _ => TokenPermission::Query,
        },
    }
}

/// What a client of a public listener needs for a control; `None` (outer):
/// the control is admin-only.
fn control_permission(control: &Control) -> Option<Option<TokenPermission>> {
    match control {
        Control::Hello { .. } | Control::Release { .. } | Control::End {} => Some(None),
        Control::Lease { .. } | Control::Load { .. } | Control::Status {} => Some(Some(TokenPermission::Query)),
        Control::Close { .. } => Some(Some(TokenPermission::Write)),
        Control::Shutdown { .. }
        | Control::Configure { .. }
        | Control::Listen { .. }
        | Control::Unlisten { .. }
        | Control::TokenIssue { .. }
        | Control::TokenRevoke { .. }
        | Control::TokenList {} => None,
    }
}

/// The period of `save: interval` when none is given.
const DEFAULT_SAVE_INTERVAL: Duration = Duration::from_secs(30);

/// How long a stopping public listener may take to finish its
/// connections.
const LISTENER_STOP_WAIT: Duration = Duration::from_secs(5);

/// Lines of the daemon log shown to socket clients in error hints.
const LOG_TAIL_LINES: usize = 8;

/// How long a shutdown waits for WebSockets to send their last replies
/// and close.
const WEBSOCKET_CLOSE_WAIT: Duration = Duration::from_secs(5);

/// Why the daemon exits; sent once the host stopped admitting requests.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Exit {
    /// `--idle-exit`: no loaded graphs and no requests.
    Idle,
    /// The `shutdown` control of `caller` (or a signal, forced).
    Shutdown { caller: Caller, force: bool },
}

impl Exit {
    pub(crate) fn force(self) -> bool {
        matches!(self, Exit::Shutdown { force: true, .. })
    }
}

/// Settings of a store daemon, beyond those of every server.
pub(crate) struct DaemonSetup {
    pub socket: PathBuf,
    pub log: PathBuf,
    pub timing: HostTiming,
    pub idle_exit: Duration,
    pub max_queued_per_tenant: usize,
    pub max_tenants_per_token: u32,
    /// Test hook (`DaemonConfig::report_protocol`).
    pub report_protocol: Option<u32>,
    /// The executable to watch for replacement (`binary_replaced`);
    /// `None` when it cannot be read.
    pub binary: Option<BinaryIdentity>,
}

/// The save policy of the daemon (`configure`).
struct SaveState {
    policy: DaemonSave,
    /// Period of the `Interval` policy.
    interval: Duration,
}

/// A registered tenant: its public id (for `shutdown` and the log) and,
/// on a public listener, the token it registered with.
struct TenantMeta {
    public_id: String,
    grant: Option<Arc<Grant>>,
}

/// A public TCP listener.
struct Listener {
    addr: SocketAddr,
    cors: Vec<String>,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

struct DaemonRuntime {
    socket: PathBuf,
    log: PathBuf,
    save: Mutex<SaveState>,
    /// The period the autosave task runs with; `None`: it sleeps.
    autosave: watch::Sender<Option<Duration>>,
    idle_exit: Mutex<Duration>,
    /// Live tenants one token may have (`configure`); at least 1.
    max_tenants_per_token: AtomicU32,
    tenants: Mutex<HashMap<TenantId, TenantMeta>>,
    tokens: Mutex<Tokens>,
    listeners: Mutex<Vec<Listener>>,
    /// The graphs the last failed exit could not save (`status`).
    exit_error: Mutex<Option<ErrorResponse>>,
    /// Exits requested by `shutdown` and the idle timer.
    exits: mpsc::UnboundedSender<Exit>,
    exits_rx: Mutex<Option<mpsc::UnboundedReceiver<Exit>>>,
    /// A forced `shutdown` arrived while another one drained.
    forced: AtomicBool,
}

/// State shared by all handlers (cheap to clone).
#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    config: ServerConfig,
    host: Host,
    info: DaemonInfo,
    binary: Option<BinaryIdentity>,
    events: broadcast::Sender<Event>,
    /// Raised to close all WebSockets open at that moment.
    closing: watch::Sender<u64>,
    /// Open WebSockets.
    connections: TaskTracker,
    /// Commands and controls received on WebSockets, until replied.
    requests: TaskTracker,
    daemon: DaemonRuntime,
    mcp: OnceLock<Mcp>,
}

/// An [`AppState`] that does not keep the daemon's state alive.
#[derive(Clone)]
pub(crate) struct WeakState(Weak<Inner>);

impl WeakState {
    pub(crate) fn upgrade(&self) -> Option<AppState> {
        self.0.upgrade().map(|inner| AppState { inner })
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

fn into_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Bytes of the texts a command carries, the size the daemon log records
/// instead of the text.
fn input_bytes(command: &Command) -> usize {
    match command {
        Command::Read { inputs, .. } | Command::Create { inputs, .. } => inputs
            .iter()
            .map(|input| match input {
                Input::Text { text, .. } => text.len(),
                Input::File { .. } => 0,
            })
            .sum(),
        _ => 0,
    }
}

impl AppState {
    /// Validate the configuration and create the host (graphs open lazily
    /// or by the preload of [`crate::Serving::bind`]).
    pub(crate) fn build(
        config: ServerConfig,
        setup: DaemonSetup,
    ) -> Result<Self, Error> {
        config.validate()?;
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let info = DaemonInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol: setup.report_protocol.unwrap_or(PROTOCOL_VERSION),
            pid: std::process::id(),
            started_at: unix_ms(),
            binary_replaced: false,
        };
        let mut host_config = HostConfig::new(info.clone());
        let sender = events.clone();
        // A host sink must not block: a broadcast send never does.
        host_config.events = Some(Arc::new(move |event: &Event| {
            let _ = sender.send(event.clone());
        }));
        host_config.timing = setup.timing;
        host_config.max_queued_per_tenant = setup.max_queued_per_tenant;
        let (exits, exits_rx) = mpsc::unbounded_channel();
        let (policy, interval) = match config.save.unwrap_or(SaveArg::OnRead) {
            SaveArg::OnRead => (DaemonSave::OnRead, DEFAULT_SAVE_INTERVAL),
            SaveArg::Interval(period) => (DaemonSave::Interval, period),
            SaveArg::Manual => (DaemonSave::Manual, DEFAULT_SAVE_INTERVAL),
        };
        let (autosave, _) = watch::channel((policy == DaemonSave::Interval).then_some(interval));
        let daemon = DaemonRuntime {
            socket: setup.socket,
            log: setup.log,
            save: Mutex::new(SaveState { policy, interval }),
            autosave,
            idle_exit: Mutex::new(setup.idle_exit),
            max_tenants_per_token: AtomicU32::new(setup.max_tenants_per_token.max(1)),
            tenants: Mutex::new(HashMap::new()),
            tokens: Mutex::new(Tokens::default()),
            listeners: Mutex::new(Vec::new()),
            exit_error: Mutex::new(None),
            exits,
            exits_rx: Mutex::new(Some(exits_rx)),
            forced: AtomicBool::new(false),
        };
        let host = Host::new(config.session_config(), host_config);
        let (closing, _) = watch::channel(0);
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                host,
                info,
                binary: setup.binary,
                events,
                closing,
                connections: TaskTracker::new(),
                requests: TaskTracker::new(),
                daemon,
                mcp: OnceLock::new(),
            }),
        })
    }

    pub fn config(&self) -> &ServerConfig {
        &self.inner.config
    }

    pub(crate) fn downgrade(&self) -> WeakState {
        WeakState(Arc::downgrade(&self.inner))
    }

    /// The MCP endpoint `/v1/mcp` (built at its first request).
    pub(crate) fn mcp(&self) -> &Mcp {
        self.inner.mcp.get_or_init(|| Mcp::new(self))
    }

    /// Forget the MCP sessions whose tenant ended.
    pub(crate) async fn sweep_mcp_sessions(&self) {
        if let Some(mcp) = self.inner.mcp.get() {
            mcp.sweep().await;
        }
    }

    pub fn host(&self) -> &Host {
        &self.inner.host
    }

    pub fn session(&self) -> &Session {
        self.inner.host.session()
    }

    /// Identity reported by `/v1/health`, `hello` and `status`;
    /// `binary_replaced` is checked on every call.
    pub fn info(&self) -> DaemonInfo {
        DaemonInfo {
            binary_replaced: self.inner.binary.as_ref().is_some_and(BinaryIdentity::replaced),
            ..self.inner.info.clone()
        }
    }

    /// Receive all session events and `graph_busy` broadcasts.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    /// Changes when the WebSockets open at that moment are to close.
    pub(crate) fn closing_receiver(&self) -> watch::Receiver<u64> {
        self.inner.closing.subscribe()
    }

    /// Open WebSockets (a shutdown waits for them to close).
    pub(crate) fn connections(&self) -> &TaskTracker {
        &self.inner.connections
    }

    /// Requests received on WebSockets (a shutdown waits for their
    /// replies).
    pub(crate) fn requests(&self) -> &TaskTracker {
        &self.inner.requests
    }

    /// The exits the daemon's run loop handles (taken once).
    pub(crate) fn take_exits(&self) -> Option<mpsc::UnboundedReceiver<Exit>> {
        lock(&self.inner.daemon.exits_rx).take()
    }

    /// Ask the run loop to exit; the host already stopped admitting
    /// requests.
    pub(crate) fn request_exit(
        &self,
        exit: Exit,
    ) {
        let _ = self.inner.daemon.exits.send(exit);
    }

    /// Whether a forced `shutdown` arrived during another one (cleared).
    pub(crate) fn take_forced(&self) -> bool {
        self.inner.daemon.forced.swap(false, Ordering::SeqCst)
    }

    /// Record (and return) the error of an exit that could not save
    /// `failed`; `status` reports it.
    pub(crate) fn exit_failed(
        &self,
        failed: &[(String, ApiError)],
    ) -> ErrorResponse {
        let mut error = failed.first().map(|(_, err)| ErrorResponse::from(err)).unwrap_or_else(|| {
            ErrorResponse::from(&ApiError::Internal("no graph failed".into()))
        });
        let causes: Vec<String> = failed.iter().map(|(graph, err)| format!("{graph}: {err}")).collect();
        error.message = format!("saving failed, the graphs stay loaded: {}", causes.join("; "));
        error.hints = vec![
            "fix the cause (for example the permissions of the store directory); the daemon retries its exit".into(),
            "`shutdown` with force exits without saving them".into(),
        ];
        *lock(&self.inner.daemon.exit_error) = Some(error.clone());
        error
    }

    /// Close every open WebSocket once its requests have replied, waiting
    /// for them (at most [`WEBSOCKET_CLOSE_WAIT`]). WebSockets opened while
    /// the host drains close at once.
    async fn close_websockets(&self) {
        self.inner.closing.send_modify(|generation| *generation += 1);
        let connections = &self.inner.connections;
        connections.close();
        if tokio::time::timeout(WEBSOCKET_CLOSE_WAIT, connections.wait()).await.is_err() {
            tracing::warn!("websockets did not close in time");
        }
        connections.reopen();
    }

    /// The shutdown sequence once the host stopped admitting requests:
    /// wait for the requests admitted before (running and queued) and for
    /// the replies of WebSocket requests, close the WebSockets, then save
    /// and unload all graphs. Returns the graphs that failed to save; they
    /// stay loaded.
    pub(crate) async fn drain_and_unload(&self) -> Vec<(String, ApiError)> {
        let requests = &self.inner.requests;
        requests.close();
        requests.wait().await;
        requests.reopen();
        let host = self.inner.host.clone();
        let _ = tokio::task::spawn_blocking(move || host.wait_drained()).await;
        self.close_websockets().await;
        if let Some(mcp) = self.inner.mcp.get() {
            mcp.end_all().await;
        }
        let host = self.inner.host.clone();
        tokio::task::spawn_blocking(move || host.unload_all())
            .await
            .unwrap_or_else(|err| vec![("*".into(), ApiError::Internal(format!("unloading failed: {err}")))])
    }

    /// The idle time after which a daemon without loaded graphs and running
    /// requests exits.
    pub(crate) fn idle_exit(&self) -> Duration {
        *lock(&self.inner.daemon.idle_exit)
    }

    /// Public id of a tenant, `anonymous` without one (for logs).
    pub(crate) fn caller_label(
        &self,
        caller: Caller,
    ) -> String {
        match caller {
            Caller::Anonymous => "anonymous".into(),
            Caller::Tenant(tenant) => lock(&self.inner.daemon.tenants)
                .get(&tenant)
                .map_or_else(|| "unknown".into(), |meta| meta.public_id.clone()),
        }
    }

    /// Forget the public ids of ended tenants.
    pub(crate) fn forget_tenants(
        &self,
        ended: &[String],
    ) {
        lock(&self.inner.daemon.tenants).retain(|_, meta| !ended.contains(&meta.public_id));
    }

    /// Execute a request anonymously on the socket (an implicit lease for
    /// the request).
    pub async fn execute(
        &self,
        request: Request,
    ) -> Response {
        self.execute_as(Caller::Anonymous, &Access::admin(), request, None).await
    }

    /// Execute a request of `caller` on the blocking pool; `wait_ms` bounds
    /// its waits for locks held by others. A client token needs the
    /// permission of the command.
    pub async fn execute_as(
        &self,
        caller: Caller,
        access: &Access,
        request: Request,
        wait_ms: Option<u64>,
    ) -> Response {
        let id = request.id;
        let state = self.clone();
        let access = access.clone();
        let opts = ExecOptions {
            wait_ms,
            on_event: None,
        };
        tokio::task::spawn_blocking(move || state.execute_blocking(caller, &access, request, &opts))
            .await
            .unwrap_or_else(|err| {
                Response::from_result(id, Err(ApiError::Internal(format!("execution task failed: {err}"))))
            })
    }

    /// [`Self::execute_as`] on the calling thread, which may block: the
    /// permission checks, the log line and the host call, shared with the
    /// tools of `/v1/mcp`.
    pub(crate) fn execute_blocking(
        &self,
        caller: Caller,
        access: &Access,
        request: Request,
        opts: &ExecOptions,
    ) -> Response {
        let id = request.id;
        if access.scope == Scope::Client && is_log_command(&request.command) {
            tracing::info!(
                tenant = %self.caller_label(caller),
                command = request.command.name(),
                "request refused: trace-log commands are served on the store socket only"
            );
            return Response {
                id,
                outcome: context_api::Outcome::Error(error(
                    ErrorKind::Forbidden,
                    "trace-log commands are served on the store socket only (not on public listeners)",
                )),
            };
        }
        if let Err(error) = access.check(Some(command_permission(&request.command))) {
            tracing::info!(
                tenant = %self.caller_label(caller),
                command = request.command.name(),
                "request refused: the token lacks the permission"
            );
            return Response {
                id,
                outcome: context_api::Outcome::Error(error),
            };
        }
        let label = self.caller_label(caller);
        let command = request.command.name();
        tracing::info!(
            tenant = %label,
            command,
            graph = request.command.graph().unwrap_or("-"),
            bytes = input_bytes(&request.command),
            "request"
        );
        let mut response = self.inner.host.execute(caller, request, opts);
        if let context_api::Outcome::Error(error) = &mut response.outcome {
            tracing::info!(tenant = %label, command, kind = ?error.kind, "request failed");
            self.add_log_tail(access, error);
        }
        response
    }

    /// Run a control of `caller` arriving with `access`.
    pub async fn control(
        &self,
        caller: Caller,
        access: &Access,
        request: ControlRequest,
    ) -> ControlResponse {
        let id = request.id;
        let outcome = match self.run_control(caller, access, request.control).await {
            Ok(reply) => ControlOutcome::Ok(reply),
            Err(mut error) => {
                self.add_log_tail(access, &mut error);
                ControlOutcome::Error(error)
            },
        };
        ControlResponse { id, outcome }
    }

    /// For failures of the daemon itself, a socket client gets the end of
    /// the daemon log in the hints; a public client does not (it may be
    /// anyone with a token). The log holds no input text, token or secret.
    fn add_log_tail(
        &self,
        access: &Access,
        error: &mut ErrorResponse,
    ) {
        if access.scope != Scope::Admin || !matches!(error.kind, ErrorKind::Internal | ErrorKind::Io | ErrorKind::Corrupt)
        {
            return;
        }
        let path = self.inner.daemon.log.clone();
        let Some(tail) = read_tail(&path, LOG_TAIL_LINES) else { return };
        error.hints.push(format!("the end of the daemon log {}:\n{tail}", path.display()));
    }

    async fn run_control(
        &self,
        caller: Caller,
        access: &Access,
        control: Control,
    ) -> Result<ControlReply, ErrorResponse> {
        let daemon = &self.inner.daemon;
        if access.scope == Scope::Client {
            let Some(needed) = control_permission(&control) else {
                return Err(error(
                    ErrorKind::Forbidden,
                    "this control is served on the store socket only (not on public listeners)",
                ));
            };
            access.check(needed)?;
        }
        let label = self.caller_label(caller);
        tracing::info!(tenant = %label, control = control_name(&control), "control");
        let host = self.inner.host.clone();
        let api = |err: ApiError| ErrorResponse::from(&err);
        match control {
            Control::Hello {
                name,
                kind,
                pid,
                protocol,
            } => {
                let registration = self.register(&name, kind, pid, protocol, access)?;
                tracing::info!(tenant = %registration.public_id, %name, ?kind, pid, "tenant registered");
                Ok(ControlReply::Hello {
                    tenant_secret: registration.secret,
                    public_id: registration.public_id,
                    daemon: self.info(),
                })
            },
            Control::Status {} => {
                self.touch(caller)?;
                let mut status = self.status().await;
                if access.scope == Scope::Client {
                    self.redact(caller, &mut status);
                }
                Ok(ControlReply::Status { status })
            },
            Control::End {} => {
                let Caller::Tenant(tenant) = caller else {
                    return Err(error(ErrorKind::InvalidInput, "ending a tenant needs a registered tenant (hello)"));
                };
                self.end_tenants(vec![tenant]).await;
                self.forget_tenants(&[label]);
                Ok(ControlReply::Ended)
            },
            Control::Shutdown { force } => {
                self.touch(caller)?;
                self.shutdown_control(caller, force).await
            },
            Control::Configure {
                graph_idle_ms,
                idle_exit_ms,
                save,
                save_interval_ms,
                max_tenants_per_token,
            } => {
                self.touch(caller)?;
                if max_tenants_per_token == Some(0) {
                    return Err(error(ErrorKind::InvalidInput, "max_tenants_per_token must be at least 1"));
                }
                self.set_save(save, save_interval_ms)?;
                if let Some(ms) = graph_idle_ms {
                    host.set_graph_idle(Duration::from_millis(ms));
                }
                if let Some(ms) = idle_exit_ms {
                    *lock(&daemon.idle_exit) = Duration::from_millis(ms);
                }
                if let Some(limit) = max_tenants_per_token {
                    daemon.max_tenants_per_token.store(limit, Ordering::Relaxed);
                }
                Ok(ControlReply::Configured {
                    settings: self.settings(),
                })
            },
            Control::Listen { addr, cors } => {
                self.touch(caller)?;
                let local = self.listen(&addr, cors).await?;
                Ok(ControlReply::Listening {
                    addr: local.to_string(),
                })
            },
            Control::Unlisten { addr } => {
                self.touch(caller)?;
                let local = self.unlisten(&addr).await?;
                Ok(ControlReply::Unlistened {
                    addr: local.to_string(),
                })
            },
            Control::TokenIssue {
                name,
                permissions,
                token,
            } => {
                self.touch(caller)?;
                let value = token.map_or_else(tokens::generate, |token| token.expose().to_string());
                lock(&daemon.tokens).issue(&name, &permissions, &value)?;
                tracing::info!(client = %name, "token issued");
                Ok(ControlReply::TokenIssued {
                    name,
                    token: Secret::new(value),
                })
            },
            Control::TokenRevoke { name } => {
                self.touch(caller)?;
                let Some(grant) = lock(&daemon.tokens).revoke(&name) else {
                    return Err(error(ErrorKind::NotFound, format!("no token named '{name}'")));
                };
                let ended: Vec<TenantId> = {
                    let mut tenants = lock(&daemon.tenants);
                    let ended: Vec<TenantId> = tenants
                        .iter()
                        .filter(|(_, meta)| meta.grant.as_ref().is_some_and(|g| Arc::ptr_eq(g, &grant)))
                        .map(|(tenant, _)| *tenant)
                        .collect();
                    tenants.retain(|tenant, _| !ended.contains(tenant));
                    ended
                };
                tracing::info!(client = %name, tenants = ended.len(), "token revoked");
                self.end_tenants(ended).await;
                Ok(ControlReply::TokenRevoked { name })
            },
            Control::TokenList {} => {
                self.touch(caller)?;
                Ok(ControlReply::Tokens {
                    tokens: lock(&daemon.tokens).entries(),
                })
            },
            control => {
                let request = ControlRequest::new(control);
                tokio::task::spawn_blocking(move || host.control(caller, request, &ExecOptions::default()))
                    .await
                    .map_err(|err| api(ApiError::Internal(format!("control task failed: {err}"))))?
                    .into_result()
            },
        }
    }

    /// Register a tenant that holds the token of `access` (`hello`, and the
    /// sessions of `/v1/mcp`): revoking the token ends it.
    pub(crate) fn register(
        &self,
        name: &str,
        kind: TenantKind,
        pid: u32,
        protocol: u32,
        access: &Access,
    ) -> Result<Registration, ErrorResponse> {
        // The tenant map stays locked from the count to the insert, so
        // concurrent registrations cannot overshoot the limit.
        let mut tenants = lock(&self.inner.daemon.tenants);
        if let Some(grant) = &access.grant {
            let limit = self.inner.daemon.max_tenants_per_token.load(Ordering::Relaxed) as usize;
            let holds = |tenants: &HashMap<TenantId, TenantMeta>| {
                tenants
                    .values()
                    .filter(|meta| meta.grant.as_ref().is_some_and(|g| Arc::ptr_eq(g, grant)))
                    .count()
            };
            if holds(&tenants) >= limit {
                // Tenants that ended idle may not be reaped yet.
                let live: HashSet<String> =
                    self.inner.host.tenants().into_iter().map(|tenant| tenant.public_id).collect();
                tenants.retain(|_, meta| live.contains(&meta.public_id));
                if holds(&tenants) >= limit {
                    let mut err = error(
                        ErrorKind::TooManyTenants,
                        format!("token '{}' already has {limit} live tenants", grant.name),
                    );
                    err.hints = vec![
                        "end idle sessions (`DELETE /v1/mcp`, or let them expire)".into(),
                        "or raise the limit (`--max-tenants-per-token`, or `configure`)".into(),
                    ];
                    err.hint = err.hints.first().cloned();
                    return Err(err);
                }
            }
        }
        let registration = self
            .inner
            .host
            .hello(name, kind, pid, protocol)
            .map_err(|err| ErrorResponse::from(&err))?;
        tenants.insert(registration.tenant, TenantMeta {
            public_id: registration.public_id.clone(),
            grant: access.grant.clone(),
        });
        drop(tenants);
        if access.check(None).is_err() {
            // The token was revoked while the tenant registered.
            self.inner.host.end_tenant(registration.tenant);
            lock(&self.inner.daemon.tenants).remove(&registration.tenant);
            return Err(error(ErrorKind::Forbidden, "the token was revoked"));
        }
        Ok(registration)
    }

    /// End tenants (and their leases) now.
    async fn end_tenants(
        &self,
        tenants: Vec<TenantId>,
    ) {
        let host = self.inner.host.clone();
        let _ = tokio::task::spawn_blocking(move || {
            for tenant in tenants {
                host.end_tenant(tenant);
            }
        })
        .await;
    }

    /// What a public client may see of `status`: the graphs it leases, and
    /// neither the socket, the listeners, the tokens nor a failed exit.
    fn redact(
        &self,
        caller: Caller,
        status: &mut DaemonStatus,
    ) {
        let own = match caller {
            Caller::Anonymous => None,
            Caller::Tenant(_) => Some(self.caller_label(caller)),
        };
        status
            .graphs
            .retain(|graph| own.as_ref().is_some_and(|own| graph.leases.iter().any(|lease| &lease.public_id == own)));
        status.socket.clear();
        status.listeners.clear();
        status.tokens.clear();
        status.exit_error = None;
    }

    fn touch(
        &self,
        caller: Caller,
    ) -> Result<(), ErrorResponse> {
        match caller {
            Caller::Anonymous => Ok(()),
            Caller::Tenant(tenant) => self.inner.host.touch(tenant).map_err(|err| ErrorResponse::from(&err)),
        }
    }

    /// The identity behind a credential of a public listener: a client
    /// token (an anonymous caller), or the secret of a tenant that
    /// registered with one.
    pub(crate) fn identify(
        &self,
        credential: &str,
    ) -> Identity {
        match lock(&self.inner.daemon.tokens).find(credential) {
            Lookup::Token(grant) => return Identity::Granted(Caller::Anonymous, grant),
            Lookup::Revoked => return Identity::Revoked,
            Lookup::Unknown => {},
        }
        let Ok(tenant) = self.inner.host.authenticate(credential) else {
            return Identity::Unknown;
        };
        let grant = lock(&self.inner.daemon.tenants).get(&tenant).and_then(|meta| meta.grant.clone());
        match grant {
            Some(grant) => Identity::Granted(Caller::Tenant(tenant), grant),
            None => Identity::Unknown,
        }
    }

    // ── save policy ─────────────────────────────────────────────────

    /// Change the save policy of the whole daemon: the session's mode and
    /// the autosave task. Nothing changes if the request is invalid.
    fn set_save(
        &self,
        save: Option<DaemonSave>,
        interval_ms: Option<u64>,
    ) -> Result<(), ErrorResponse> {
        if save.is_none() && interval_ms.is_none() {
            return Ok(());
        }
        let daemon = &self.inner.daemon;
        let mut state = lock(&daemon.save);
        let policy = save.unwrap_or(state.policy);
        if interval_ms == Some(0) {
            return Err(error(ErrorKind::InvalidInput, "the save interval must be positive"));
        }
        if interval_ms.is_some() && policy != DaemonSave::Interval {
            return Err(error(ErrorKind::InvalidInput, "save_interval_ms needs the save policy interval"));
        }
        let interval = interval_ms.map_or(state.interval, Duration::from_millis);
        state.policy = policy;
        state.interval = interval;
        self.inner.host.session().set_save_mode(match policy {
            DaemonSave::OnRead => SaveMode::OnWrite,
            DaemonSave::Interval | DaemonSave::Manual => SaveMode::Manual,
        });
        daemon.autosave.send_replace((policy == DaemonSave::Interval).then_some(interval));
        tracing::info!(?policy, interval_ms = into_millis(interval), "save policy set");
        Ok(())
    }

    fn settings(&self) -> DaemonSettings {
        let save = lock(&self.inner.daemon.save);
        DaemonSettings {
            graph_idle_ms: into_millis(self.inner.host.timing().graph_idle),
            idle_exit_ms: into_millis(self.idle_exit()),
            save: save.policy,
            save_interval_ms: (save.policy == DaemonSave::Interval).then(|| into_millis(save.interval)),
            max_tenants_per_token: Some(self.inner.daemon.max_tenants_per_token.load(Ordering::Relaxed)),
        }
    }

    /// `status`: the daemon, its tenants and its graphs.
    pub async fn status(&self) -> DaemonStatus {
        let host = self.inner.host.clone();
        let (tenants, graphs) = tokio::task::spawn_blocking(move || (host.tenants(), host.graph_status()))
            .await
            .unwrap_or_default();
        let daemon = &self.inner.daemon;
        DaemonStatus {
            daemon: self.info(),
            uptime_ms: unix_ms().saturating_sub(self.inner.info.started_at),
            socket: daemon.socket.display().to_string(),
            settings: self.settings(),
            listeners: lock(&daemon.listeners)
                .iter()
                .map(|listener| ListenerInfo {
                    addr: listener.addr.to_string(),
                    cors: listener.cors.clone(),
                })
                .collect(),
            tenants,
            tokens: lock(&daemon.tokens).entries(),
            graphs,
            exit_error: lock(&daemon.exit_error).clone(),
        }
    }

    // ── public listeners ────────────────────────────────────────────

    /// Open a public listener on `addr` (client scope, every request needs
    /// a token); returns the bound address.
    pub(crate) async fn listen(
        &self,
        addr: &str,
        cors: Vec<String>,
    ) -> Result<SocketAddr, ErrorResponse> {
        let wanted = parse_addr(addr).map_err(|message| error(ErrorKind::InvalidInput, message))?;
        for origin in &cors {
            axum::http::HeaderValue::from_str(origin)
                .map_err(|_| error(ErrorKind::InvalidInput, format!("invalid CORS origin '{origin}'")))?;
        }
        if self.inner.host.is_draining() {
            return Err(error(ErrorKind::DaemonUnavailable, "the daemon is shutting down"));
        }
        let listener = TcpListener::bind(wanted)
            .await
            .map_err(|err| error(ErrorKind::Io, format!("cannot listen on {wanted}: {err}")))?;
        let local = listener
            .local_addr()
            .map_err(|err| error(ErrorKind::Io, format!("cannot read the address of {wanted}: {err}")))?;
        let stop = CancellationToken::new();
        let router = public_router(self.clone(), local, &cors, stop.clone());
        let signal = stop.clone();
        let task = tokio::spawn(async move {
            let served = axum::serve(listener, router)
                .with_graceful_shutdown(async move { signal.cancelled().await })
                .await;
            if let Err(err) = served {
                tracing::warn!(%err, "a public listener failed");
            }
        });
        lock(&self.inner.daemon.listeners).push(Listener {
            addr: local,
            cors,
            stop,
            task,
        });
        tracing::info!(addr = %local, "public listener opened");
        Ok(local)
    }

    /// Close the public listener on `addr`: it stops accepting and its
    /// WebSockets close.
    pub(crate) async fn unlisten(
        &self,
        addr: &str,
    ) -> Result<SocketAddr, ErrorResponse> {
        let wanted = parse_addr(addr).map_err(|message| error(ErrorKind::InvalidInput, message))?;
        let listener = {
            let mut listeners = lock(&self.inner.daemon.listeners);
            let index = listeners.iter().position(|listener| listener.addr == wanted);
            index.map(|index| listeners.remove(index))
        };
        let Some(listener) = listener else {
            return Err(error(ErrorKind::NotFound, format!("no public listener on {wanted}")));
        };
        stop_listener(listener).await;
        tracing::info!(addr = %wanted, "public listener closed");
        Ok(wanted)
    }

    /// Whether any public listener is open (the daemon then does not exit
    /// when idle).
    pub(crate) fn has_listeners(&self) -> bool {
        !lock(&self.inner.daemon.listeners).is_empty()
    }

    /// Stop every public listener (the daemon exits).
    pub(crate) async fn stop_listeners(&self) {
        let listeners = std::mem::take(&mut *lock(&self.inner.daemon.listeners));
        for listener in listeners {
            stop_listener(listener).await;
        }
    }

    /// `shutdown`: refused while other tenants hold leases or have requests
    /// in progress, unless `force`. Checking them and stopping admissions
    /// is one step of the host, so no lease is taken in between.
    async fn shutdown_control(
        &self,
        caller: Caller,
        force: bool,
    ) -> Result<ControlReply, ErrorResponse> {
        let host = self.inner.host.clone();
        let begun = tokio::task::spawn_blocking(move || host.begin_shutdown(caller, force))
            .await
            .map_err(|err| ErrorResponse::from(&ApiError::Internal(format!("shutdown task failed: {err}"))))?;
        match begun {
            Ok(true) => {
                tracing::info!(force, "shutdown requested");
                self.request_exit(Exit::Shutdown { caller, force });
                Ok(ControlReply::ShuttingDown)
            },
            Ok(false) => {
                if force {
                    self.inner.daemon.forced.store(true, Ordering::SeqCst);
                }
                Ok(ControlReply::ShuttingDown)
            },
            Err(holders) => {
                let names: Vec<String> = holders
                    .iter()
                    .map(|holder| {
                        format!(
                            "{} ({})",
                            holder.tenant.as_deref().unwrap_or("?"),
                            holder.public_id.as_deref().unwrap_or("?")
                        )
                    })
                    .collect();
                Err(ErrorResponse {
                    kind: ErrorKind::Locked,
                    message: format!("other tenants hold leases or run requests: {}", names.join(", ")),
                    hint: None,
                    hints: vec![
                        "wait until they release their leases (`status` shows them)".into(),
                        "or shut down with force, which ends their leases".into(),
                    ],
                    holder: holders.into_iter().next(),
                    eta_ms: None,
                })
            },
        }
    }

    /// Names of the open graphs.
    pub async fn open_graphs(&self) -> Vec<String> {
        let host = self.inner.host.clone();
        tokio::task::spawn_blocking(move || host.session().open_graphs())
            .await
            .unwrap_or_default()
    }

    /// Open the configured preload graphs (any query opens a graph when
    /// graphs are kept open).
    pub(crate) async fn preload(
        &self,
        graphs: &[String],
    ) -> Result<(), Error> {
        for graph in graphs.iter().cloned() {
            let request = Request::new(Command::Inputs {
                graph: graph.clone(),
                limits: Limits {
                    limit: Some(0),
                    ..Limits::default()
                },
            });
            if let Err(error) = self.execute(request).await.into_result() {
                return Err(Error::Preload { graph, error });
            }
        }
        Ok(())
    }

    /// Start the task of the periodic save policy. It follows `configure`:
    /// it saves dirty graphs every period while the policy is `interval`
    /// and sleeps otherwise. It saves without counting as use, so graphs
    /// still unload when idle.
    pub(crate) fn spawn_autosave(&self) -> JoinHandle<()> {
        let host = self.inner.host.clone();
        let mut policy = self.inner.daemon.autosave.subscribe();
        tokio::spawn(async move {
            loop {
                let period = *policy.borrow_and_update();
                let Some(period) = period else {
                    if policy.changed().await.is_err() {
                        return;
                    }
                    continue;
                };
                let mut interval = tokio::time::interval(period);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                interval.tick().await;
                loop {
                    tokio::select! {
                        changed = policy.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            break;
                        },
                        _ = interval.tick() => {
                            let host = host.clone();
                            let saved = tokio::task::spawn_blocking(move || host.save_dirty())
                                .await
                                .unwrap_or_default();
                            for (graph, result) in saved {
                                if let Err(err) = result {
                                    tracing::warn!(%graph, %err, "periodic save failed");
                                }
                            }
                        },
                    }
                }
            }
        })
    }
}

/// What a credential of a public listener identifies.
pub(crate) enum Identity {
    /// A caller with the token that grants its permissions.
    Granted(Caller, Arc<Grant>),
    /// The value of a revoked token.
    Revoked,
    Unknown,
}

/// Stop a public listener: no new connections, its WebSockets close.
async fn stop_listener(listener: Listener) {
    listener.stop.cancel();
    let mut task = listener.task;
    if tokio::time::timeout(LISTENER_STOP_WAIT, &mut task).await.is_err() {
        tracing::warn!(addr = %listener.addr, "a public listener did not stop in time");
        task.abort();
    }
}

/// The last `lines` lines of a file (its last 4 KiB at most).
fn read_tail(
    path: &std::path::Path,
    lines: usize,
) -> Option<String> {
    use std::io::{
        Read,
        Seek,
        SeekFrom,
    };
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(4096))).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let tail: Vec<&str> = text.lines().rev().take(lines).collect();
    (!tail.is_empty()).then(|| tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
}

fn control_name(control: &Control) -> &'static str {
    match control {
        Control::Hello { .. } => "hello",
        Control::Lease { .. } => "lease",
        Control::Release { .. } => "release",
        Control::Load { .. } => "load",
        Control::Close { .. } => "close",
        Control::Status {} => "status",
        Control::End {} => "end",
        Control::Shutdown { .. } => "shutdown",
        Control::Configure { .. } => "configure",
        Control::Listen { .. } => "listen",
        Control::Unlisten { .. } => "unlisten",
        Control::TokenIssue { .. } => "token_issue",
        Control::TokenRevoke { .. } => "token_revoke",
        Control::TokenList {} => "token_list",
    }
}
