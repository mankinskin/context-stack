//! Shared server state: the [`Host`] (session, tenants, leases and writer
//! queues), the daemon-wide event channel, and the runtime settings of a
//! store daemon.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{
            AtomicBool,
            Ordering,
        },
        Arc,
        Mutex,
        MutexGuard,
    },
    time::{
        Duration,
        SystemTime,
        UNIX_EPOCH,
    },
};

use context_api::{
    host::{
        Caller,
        ExecOptions,
        Host,
        HostConfig,
        HostTiming,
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
    Request,
    Response,
    Session,
    PROTOCOL_VERSION,
};
use tokio::{
    sync::{
        broadcast,
        mpsc,
        watch,
    },
    task::JoinHandle,
};
use tokio_util::task::TaskTracker;

use crate::{
    routes::error,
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
    /// A TCP listener: graph commands under its bearer token; controls are
    /// refused until public listeners get per-client tokens.
    Client,
}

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
    pub save: DaemonSave,
    pub timing: HostTiming,
    pub idle_exit: Duration,
    pub max_queued_per_tenant: usize,
}

struct DaemonRuntime {
    socket: PathBuf,
    save: DaemonSave,
    idle_exit: Mutex<Duration>,
    /// Public ids of registered tenants, for `shutdown` and the log.
    public_ids: Mutex<HashMap<TenantId, String>>,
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
    events: broadcast::Sender<Event>,
    /// Raised to close all WebSockets open at that moment.
    closing: watch::Sender<u64>,
    /// Open WebSockets.
    connections: TaskTracker,
    /// Commands and controls received on WebSockets, until replied.
    requests: TaskTracker,
    daemon: Option<DaemonRuntime>,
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

/// The version plus the size and modification time of the running binary,
/// so two builds of one version differ.
fn build_id() -> String {
    let version = env!("CARGO_PKG_VERSION");
    std::env::current_exe()
        .and_then(std::fs::metadata)
        .map(|meta| {
            let modified = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            format!("{version}-{:x}-{modified:x}", meta.len())
        })
        .unwrap_or_else(|_| version.to_string())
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
    /// or by [`crate::Server::bind`]'s preload).
    pub fn new(config: ServerConfig) -> Result<Self, Error> {
        Self::build(config, None)
    }

    pub(crate) fn build(
        config: ServerConfig,
        daemon: Option<DaemonSetup>,
    ) -> Result<Self, Error> {
        config.validate()?;
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let info = DaemonInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            build_id: build_id(),
            protocol: PROTOCOL_VERSION,
            pid: std::process::id(),
            started_at: unix_ms(),
        };
        let mut host_config = HostConfig::new(info.clone());
        let sender = events.clone();
        // A host sink must not block: a broadcast send never does.
        host_config.events = Some(Arc::new(move |event: &Event| {
            let _ = sender.send(event.clone());
        }));
        let runtime = daemon.map(|setup| {
            host_config.timing = setup.timing;
            host_config.max_queued_per_tenant = setup.max_queued_per_tenant;
            let (exits, exits_rx) = mpsc::unbounded_channel();
            DaemonRuntime {
                socket: setup.socket,
                save: setup.save,
                idle_exit: Mutex::new(setup.idle_exit),
                public_ids: Mutex::new(HashMap::new()),
                exit_error: Mutex::new(None),
                exits,
                exits_rx: Mutex::new(Some(exits_rx)),
                forced: AtomicBool::new(false),
            }
        });
        let host = Host::new(config.session_config(), host_config);
        let (closing, _) = watch::channel(0);
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                host,
                info,
                events,
                closing,
                connections: TaskTracker::new(),
                requests: TaskTracker::new(),
                daemon: runtime,
            }),
        })
    }

    pub fn config(&self) -> &ServerConfig {
        &self.inner.config
    }

    pub fn host(&self) -> &Host {
        &self.inner.host
    }

    pub fn session(&self) -> &Session {
        self.inner.host.session()
    }

    /// Identity reported by `/v1/health` and `hello`.
    pub fn info(&self) -> &DaemonInfo {
        &self.inner.info
    }

    /// Whether this is a store daemon (it logs requests and serves
    /// controls).
    pub fn is_daemon(&self) -> bool {
        self.inner.daemon.is_some()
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
        self.inner.daemon.as_ref().and_then(|daemon| lock(&daemon.exits_rx).take())
    }

    /// Ask the run loop to exit; the host already stopped admitting
    /// requests.
    pub(crate) fn request_exit(
        &self,
        exit: Exit,
    ) {
        if let Some(daemon) = &self.inner.daemon {
            let _ = daemon.exits.send(exit);
        }
    }

    /// Whether a forced `shutdown` arrived during another one (cleared).
    pub(crate) fn take_forced(&self) -> bool {
        self.inner.daemon.as_ref().is_some_and(|daemon| daemon.forced.swap(false, Ordering::SeqCst))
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
        if let Some(daemon) = &self.inner.daemon {
            *lock(&daemon.exit_error) = Some(error.clone());
        }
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
        let host = self.inner.host.clone();
        tokio::task::spawn_blocking(move || host.unload_all())
            .await
            .unwrap_or_else(|err| vec![("*".into(), ApiError::Internal(format!("unloading failed: {err}")))])
    }

    /// The idle time after which a daemon without loaded graphs and running
    /// requests exits.
    pub(crate) fn idle_exit(&self) -> Option<Duration> {
        self.inner.daemon.as_ref().map(|daemon| *lock(&daemon.idle_exit))
    }

    /// Public id of a tenant, `anonymous` without one (for logs).
    pub(crate) fn caller_label(
        &self,
        caller: Caller,
    ) -> String {
        match caller {
            Caller::Anonymous => "anonymous".into(),
            Caller::Tenant(tenant) => self
                .inner
                .daemon
                .as_ref()
                .and_then(|daemon| lock(&daemon.public_ids).get(&tenant).cloned())
                .unwrap_or_else(|| "unknown".into()),
        }
    }

    /// Forget the public ids of ended tenants.
    pub(crate) fn forget_tenants(
        &self,
        ended: &[String],
    ) {
        if let Some(daemon) = &self.inner.daemon {
            lock(&daemon.public_ids).retain(|_, public_id| !ended.contains(public_id));
        }
    }

    /// Execute a request anonymously (an implicit lease for the request).
    pub async fn execute(
        &self,
        request: Request,
    ) -> Response {
        self.execute_as(Caller::Anonymous, request, None).await
    }

    /// Execute a request of `caller` on the blocking pool; `wait_ms` bounds
    /// its waits for locks held by others.
    pub async fn execute_as(
        &self,
        caller: Caller,
        request: Request,
        wait_ms: Option<u64>,
    ) -> Response {
        let id = request.id;
        let logged = self.is_daemon().then(|| {
            let label = self.caller_label(caller);
            let command = request.command.name();
            tracing::info!(
                tenant = %label,
                command,
                graph = request.command.graph().unwrap_or("-"),
                bytes = input_bytes(&request.command),
                "request"
            );
            (label, command)
        });
        let host = self.inner.host.clone();
        let opts = ExecOptions {
            wait_ms,
            on_event: None,
        };
        let response = tokio::task::spawn_blocking(move || host.execute(caller, request, &opts))
            .await
            .unwrap_or_else(|err| {
                Response::from_result(
                    id,
                    Err(ApiError::Internal(format!(
                        "execution task failed: {err}"
                    ))),
                )
            });
        if let (Some((label, command)), context_api::Outcome::Error(error)) = (logged, &response.outcome) {
            tracing::info!(tenant = %label, command, kind = ?error.kind, "request failed");
        }
        response
    }

    /// Run a control of `caller` arriving on a listener of `scope`.
    pub async fn control(
        &self,
        caller: Caller,
        scope: Scope,
        request: ControlRequest,
    ) -> ControlResponse {
        let id = request.id;
        let outcome = match self.run_control(caller, scope, request.control).await {
            Ok(reply) => ControlOutcome::Ok(reply),
            Err(error) => ControlOutcome::Error(error),
        };
        ControlResponse { id, outcome }
    }

    async fn run_control(
        &self,
        caller: Caller,
        scope: Scope,
        control: Control,
    ) -> Result<ControlReply, ErrorResponse> {
        let Some(daemon) = self.inner.daemon.as_ref().filter(|_| scope == Scope::Admin) else {
            return Err(error(
                ErrorKind::Forbidden,
                "controls are served on the store daemon's socket (`context-http daemon run`)",
            ));
        };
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
                let registration = host.hello(&name, kind, pid, protocol).map_err(api)?;
                lock(&daemon.public_ids).insert(registration.tenant, registration.public_id.clone());
                tracing::info!(tenant = %registration.public_id, %name, ?kind, pid, "tenant registered");
                Ok(ControlReply::Hello {
                    tenant_secret: registration.secret,
                    public_id: registration.public_id,
                    daemon: self.inner.info.clone(),
                })
            },
            Control::Status {} => {
                self.touch(caller)?;
                let status = self.status().await;
                Ok(ControlReply::Status { status })
            },
            Control::Shutdown { force } => {
                self.touch(caller)?;
                self.shutdown_control(caller, force).await
            },
            Control::Configure {
                graph_idle_ms,
                idle_exit_ms,
                save,
            } => {
                self.touch(caller)?;
                if save.is_some_and(|save| save != daemon.save) {
                    return Err(error(
                        ErrorKind::Unsupported,
                        "the save policy cannot be changed while the daemon runs; restart it with --save",
                    ));
                }
                if let Some(ms) = graph_idle_ms {
                    host.set_graph_idle(Duration::from_millis(ms));
                }
                if let Some(ms) = idle_exit_ms {
                    *lock(&daemon.idle_exit) = Duration::from_millis(ms);
                }
                Ok(ControlReply::Configured {
                    settings: self.settings(),
                })
            },
            Control::Listen { .. }
            | Control::Unlisten { .. }
            | Control::TokenIssue { .. }
            | Control::TokenRevoke { .. }
            | Control::TokenList {} => Err(error(
                ErrorKind::Unsupported,
                "public listeners and client tokens are not available in this daemon",
            )),
            control => {
                let request = ControlRequest::new(control);
                tokio::task::spawn_blocking(move || host.control(caller, request, &ExecOptions::default()))
                    .await
                    .map_err(|err| api(ApiError::Internal(format!("control task failed: {err}"))))?
                    .into_result()
            },
        }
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

    fn settings(&self) -> DaemonSettings {
        DaemonSettings {
            graph_idle_ms: into_millis(self.inner.host.timing().graph_idle),
            idle_exit_ms: self.idle_exit().map_or(0, into_millis),
            save: self.inner.daemon.as_ref().map_or(DaemonSave::OnRead, |daemon| daemon.save),
        }
    }

    /// `status`: the daemon, its tenants and its graphs.
    pub async fn status(&self) -> DaemonStatus {
        let host = self.inner.host.clone();
        let (tenants, graphs) = tokio::task::spawn_blocking(move || (host.tenants(), host.graph_status()))
            .await
            .unwrap_or_default();
        DaemonStatus {
            daemon: self.inner.info.clone(),
            uptime_ms: unix_ms().saturating_sub(self.inner.info.started_at),
            socket: self
                .inner
                .daemon
                .as_ref()
                .map(|daemon| daemon.socket.display().to_string())
                .unwrap_or_default(),
            settings: self.settings(),
            listeners: Vec::new(),
            tenants,
            tokens: Vec::new(),
            graphs,
            exit_error: self.inner.daemon.as_ref().and_then(|daemon| lock(&daemon.exit_error).clone()),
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
                if let (true, Some(daemon)) = (force, &self.inner.daemon) {
                    daemon.forced.store(true, Ordering::SeqCst);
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
    pub(crate) async fn preload(&self) -> Result<(), Error> {
        for graph in self.inner.config.preload.clone() {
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

    /// Start the periodic save task of `save_interval`. It saves dirty
    /// graphs without counting as their use, so they still unload when
    /// idle.
    pub(crate) fn spawn_autosave(&self) -> Option<JoinHandle<()>> {
        let period = self.inner.config.save_interval?;
        let host = self.inner.host.clone();
        Some(tokio::spawn(async move {
            let mut interval = tokio::time::interval(period);
            interval.set_missed_tick_behavior(
                tokio::time::MissedTickBehavior::Delay,
            );
            interval.tick().await;
            loop {
                interval.tick().await;
                let host = host.clone();
                let saved = tokio::task::spawn_blocking(move || host.save_dirty())
                    .await
                    .unwrap_or_default();
                for (graph, result) in saved {
                    if let Err(err) = result {
                        tracing::warn!(%graph, %err, "periodic save failed");
                    }
                }
            }
        }))
    }

    /// Stop admitting requests, finish those admitted, close the
    /// WebSockets, save dirty graphs and release them (a forced shutdown:
    /// `serve`, a signal, a failed start). Graphs that fail to save stay
    /// loaded; the error names them.
    pub(crate) async fn shutdown(&self) -> Result<(), Error> {
        let host = self.inner.host.clone();
        let _ = tokio::task::spawn_blocking(move || host.begin_shutdown(Caller::Anonymous, true)).await;
        let failed = self.drain_and_unload().await;
        if failed.is_empty() {
            return Ok(());
        }
        let graphs: Vec<&str> = failed.iter().map(|(graph, _)| graph.as_str()).collect();
        tracing::error!(?graphs, "exiting without saving these graphs");
        Err(Error::Shutdown(self.exit_failed(&failed)))
    }
}

fn control_name(control: &Control) -> &'static str {
    match control {
        Control::Hello { .. } => "hello",
        Control::Lease { .. } => "lease",
        Control::Release { .. } => "release",
        Control::Load { .. } => "load",
        Control::Close { .. } => "close",
        Control::Status {} => "status",
        Control::Shutdown { .. } => "shutdown",
        Control::Configure { .. } => "configure",
        Control::Listen { .. } => "listen",
        Control::Unlisten { .. } => "unlisten",
        Control::TokenIssue { .. } => "token_issue",
        Control::TokenRevoke { .. } => "token_revoke",
        Control::TokenList {} => "token_list",
    }
}
