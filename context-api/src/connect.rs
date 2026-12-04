//! One connection path for every front end (plan
//! `20261201_PLAN_CONTEXT_DAEMON.md` §5.7, §5.9): [`connect`] returns a
//! [`Connection`] whose backend depends only on the [`ConnectOptions`] and
//! on whether the store's daemon runs (feature `client`).
//!
//! | mode      | daemon running            | no daemon                       |
//! |-----------|---------------------------|---------------------------------|
//! | `off`     | in process (`Locked` with hints on graphs the daemon holds) | in process |
//! | `auto`    | the daemon; its failures are errors, never a run in process | in process |
//! | `connect` | the daemon                | `DaemonUnavailable`             |
//! | `start`   | the daemon                | start it, then use it           |
//!
//! "Running" means that the daemon lock is held (checked before the socket
//! path is derived): `<store>/.daemon.lock` or, when the store is not
//! private, the lock in the private directory outside it; both places are
//! checked ([`crate::daemon::daemon_candidates_with`]). Lock held but the socket does not answer: the
//! daemon is starting or broken, and the client waits up to the start
//! timeout, then fails; a lock that becomes free meanwhile means that the
//! daemon stopped, which is an error too (mode `start` starts a new one).
//! `server` (`--server URL`) bypasses all of this.
//!
//! **Reconnecting:** a [`Connection`] keeps its route. A long-lived front
//! end checks [`Connection::channel_lost`] (or a request's `Io` error) at a
//! request boundary and calls [`Connection::reconnect`], which routes anew,
//! registers again and reopens the event channel; requests are resent only
//! when they cannot have run (see [`crate::client`]).
//!
//! **Starting** (mode `start`): under the start lock (`.daemon.start.lock`, next to the daemon lock) the client
//! probes again, then spawns `<host> daemon run --store <store>` (the caller's
//! own binary if it hosts the daemon, else `context-http` next to it, else on
//! `PATH`) in a new session, with stdin and stdout on `/dev/null`, stderr in
//! `.daemon.log`, the store as working directory and only `PATH`, `HOME`,
//! `XDG_RUNTIME_DIR` and `RUST_LOG` in its environment; then it waits until
//! `/v1/health` answers. Several clients starting at once spawn one daemon.
//!
//! **Version check:** a daemon of another protocol is replaced when the mode
//! is `start` and it is idle, and is `DaemonIncompatible` otherwise; another
//! version or build of the same protocol gives one note
//! ([`Connection::take_notes`]).
//!
//! **Events and waits:** a request's progress and waits reach the caller
//! through [`Backend::execute_observed`]; waits that belong to no observed
//! request (the daemon starting, a file lock in process) go to
//! [`ConnectOptions::events`]. [`Connection::watch`] subscribes to graph
//! events of the daemon.

use std::{
    ffi::OsString,
    fmt,
    path::{
        Path,
        PathBuf,
    },
    str::FromStr,
    sync::{
        Arc,
        Mutex,
    },
    time::Duration,
};

use crate::{
    ApiError,
    Backend,
    Control,
    ControlReply,
    ErrorKind,
    ErrorResponse,
    Event,
    EventSink,
    Outcome,
    Request,
    Response,
    SaveMode,
    Session,
    SessionConfig,
    TenantKind,
    Topic,
    client::{
        EventWatcher,
        RemoteBackend,
    },
    control::DaemonInfo,
    daemon::DaemonPaths,
};

/// How long a client waits for a daemon to start or to answer.
pub const DEFAULT_START_TIMEOUT: Duration = Duration::from_secs(10);
/// In-process loads longer than this print the load-time hint (§6).
pub const LOAD_HINT_AFTER: Duration = Duration::from_secs(1);
pub use crate::daemon::START_LOCK_FILE;
/// The daemon host looked up next to the caller and on `PATH`.
pub const HOST_BINARY: &str = "context-http";
/// The only environment variables a spawned daemon gets.
pub const SPAWN_ENV: [&str; 4] = ["PATH", "HOME", "XDG_RUNTIME_DIR", "RUST_LOG"];

/// How a front end uses the store daemon (`--daemon`, `CONTEXT_DAEMON`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DaemonMode {
    /// In process; graphs the daemon holds are `Locked`.
    Off,
    /// The daemon if it runs, else in process (starts nothing).
    #[default]
    Auto,
    /// The daemon; `DaemonUnavailable` if none runs.
    Connect,
    /// The daemon, started if none runs.
    Start,
}

impl DaemonMode {
    pub const NAMES: [&'static str; 4] = ["off", "auto", "connect", "start"];

    pub fn as_str(self) -> &'static str {
        match self {
            DaemonMode::Off => "off",
            DaemonMode::Auto => "auto",
            DaemonMode::Connect => "connect",
            DaemonMode::Start => "start",
        }
    }
}

impl fmt::Display for DaemonMode {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DaemonMode {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        match text {
            "off" => Ok(DaemonMode::Off),
            "auto" => Ok(DaemonMode::Auto),
            "connect" => Ok(DaemonMode::Connect),
            "start" => Ok(DaemonMode::Start),
            other => Err(format!("invalid daemon mode '{other}': use off, auto, connect or start")),
        }
    }
}

/// How long the front end lives; decides the in-process lock discipline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lifetime {
    /// One command: graphs are locked for the command (shared for queries,
    /// exclusive for mutations) and closed after it.
    #[default]
    OneShot,
    /// A shell or an MCP server: graphs stay in memory without a file lock
    /// (lease mode), locked only while a write runs; on the daemon the
    /// client registers as a tenant.
    LongLived,
}

/// Settings of an in-process session.
#[derive(Debug, Clone, Default)]
pub struct LocalOptions {
    /// `Input::File` paths are allowed below this directory.
    pub allow_fs: Option<PathBuf>,
    /// Graph references may be paths anywhere.
    pub allow_graph_paths: bool,
    /// Hard vertex cap of render/export.
    pub render_cap: Option<usize>,
    /// Long-lived: unload graphs unused for this long.
    pub idle_evict: Option<Duration>,
}

/// What [`connect`] connects to.
#[derive(Clone)]
pub struct ConnectOptions {
    /// The store directory.
    pub store: PathBuf,
    pub daemon: DaemonMode,
    /// An explicit server (`--server URL`): no daemon, no fallback.
    pub server: Option<String>,
    /// Bearer token of `server`.
    pub token: Option<String>,
    /// Name and kind a long-lived client registers with.
    pub tenant_name: String,
    pub tenant_kind: TenantKind,
    pub lifetime: Lifetime,
    pub local: LocalOptions,
    /// Wait up to this long for a busy graph: a file lock in process
    /// (`SessionConfig::lock_wait`), the writer queue or an exclusive lease
    /// on the daemon (`?wait_ms=`).
    pub wait: Option<Duration>,
    /// How long to wait for a daemon to start or answer.
    pub start_timeout: Duration,
    /// The calling binary can host the daemon (`<exe> daemon run`).
    pub self_hosts: bool,
    /// Store-level flags of a daemon this client starts.
    pub daemon_args: Vec<OsString>,
    /// The front end's command name, used in hints.
    pub program: String,
    /// Receives waits that belong to no observed request: the daemon
    /// starting (`wait` with reason `daemon_start`, graph `""`), and file
    /// locks in process (`file_lock`), each ended by `wait_end`.
    pub events: Option<EventSink>,
    /// In-process loads longer than this give [`Connection::load_hint`].
    pub load_hint_after: Duration,
    /// Use a daemon of another protocol anyway (with a note), for the
    /// controls that manage it: `status`, `shutdown`.
    pub accept_other_protocol: bool,
    /// Test hook: the uid the socket's owner and peer must have (default:
    /// this process's).
    #[doc(hidden)]
    pub expect_uid: Option<u32>,
    /// Test hook: the binary that runs `daemon run` instead of the one
    /// found next to the caller or on `PATH`.
    #[doc(hidden)]
    pub host: Option<PathBuf>,
    /// Test hook: the runtime directory (`$XDG_RUNTIME_DIR`) and the base
    /// of the `context-engine-<uid>` fallback directory (`/tmp`) in which
    /// the daemon's files are looked for, instead of the environment's.
    #[doc(hidden)]
    pub socket_dirs: Option<(Option<PathBuf>, PathBuf)>,
}

impl ConnectOptions {
    /// Mode `auto`, one-shot, the defaults of `program`.
    pub fn new(
        store: impl Into<PathBuf>,
        program: impl Into<String>,
        kind: TenantKind,
    ) -> Self {
        let program = program.into();
        Self {
            store: store.into(),
            daemon: DaemonMode::Auto,
            server: None,
            token: None,
            tenant_name: program.clone(),
            tenant_kind: kind,
            lifetime: Lifetime::OneShot,
            local: LocalOptions::default(),
            wait: None,
            start_timeout: DEFAULT_START_TIMEOUT,
            self_hosts: false,
            daemon_args: Vec::new(),
            program,
            events: None,
            load_hint_after: LOAD_HINT_AFTER,
            accept_other_protocol: false,
            expect_uid: None,
            host: None,
            socket_dirs: None,
        }
    }
}

/// Where a [`Connection`]'s requests run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    InProcess,
    /// The store daemon over its socket.
    Daemon { socket: PathBuf, daemon: DaemonInfo },
    /// An explicit server.
    Server { url: String },
}

/// A backend obtained through [`connect`], with the daemon's controls and
/// events.
pub struct Connection {
    route: Route,
    backend: Arc<dyn Backend>,
    session: Option<Arc<Session>>,
    remote: Option<RemoteBackend>,
    options: ConnectOptions,
    notes: Mutex<Vec<String>>,
    /// The handler of the tenant's event channel ([`Connection::open_channel`]),
    /// kept to reopen the channel after [`Connection::reconnect`].
    channel_handler: Mutex<Option<ChannelHandler>>,
    channel: Mutex<Option<EventWatcher>>,
}

type ChannelHandler = Arc<Mutex<Box<dyn FnMut(Event) + Send>>>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl fmt::Debug for Connection {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        f.debug_struct("Connection").field("route", &self.route).finish()
    }
}

impl Connection {
    fn new(
        route: Route,
        backend: Arc<dyn Backend>,
        session: Option<Arc<Session>>,
        remote: Option<RemoteBackend>,
        options: ConnectOptions,
        notes: Vec<String>,
    ) -> Self {
        Self {
            route,
            backend,
            session,
            remote,
            options,
            notes: Mutex::new(notes),
            channel_handler: Mutex::new(None),
            channel: Mutex::new(None),
        }
    }

    pub fn route(&self) -> &Route {
        &self.route
    }

    /// Whether requests run in this process.
    pub fn is_in_process(&self) -> bool {
        self.route == Route::InProcess
    }

    /// The backend executing graph commands.
    pub fn backend(&self) -> Arc<dyn Backend> {
        self.backend.clone()
    }

    /// The HTTP client of the daemon or server (streamed reads, events).
    pub fn remote(&self) -> Option<&RemoteBackend> {
        self.remote.as_ref()
    }

    /// The store directory.
    pub fn store(&self) -> &Path {
        &self.options.store
    }

    /// Run a control of the daemon; an error in process.
    pub fn control(
        &self,
        control: Control,
    ) -> Result<ControlReply, ErrorResponse> {
        match &self.remote {
            Some(remote) => remote.control(control),
            None => Err(response(ApiError::Unsupported(
                "controls need the store daemon, and this connection runs in process".into(),
            ))),
        }
    }

    /// Register as a tenant if this connection is not registered yet
    /// (long-lived connections register in [`connect`] on the daemon, and
    /// with their first request on a server); needed for pinned and
    /// exclusive leases. Nothing to do in process.
    pub fn register(&self) -> Result<(), ErrorResponse> {
        match &self.remote {
            Some(remote) => remote.ensure_registered(&self.options.tenant_name, self.options.tenant_kind),
            None => Ok(()),
        }
    }

    /// Open this tenant's event channel (registering first) and call
    /// `on_event` for its events on a background thread: its requests'
    /// events, those of the graphs it leases; its pinned leases last while
    /// the channel is open. The connection keeps the channel, and
    /// [`Connection::reconnect`] reopens it. In process there is no
    /// channel, but the handler is kept for a reconnect that reaches a
    /// daemon.
    pub fn open_channel(
        &self,
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<(), ErrorResponse> {
        let handler: ChannelHandler = Arc::new(Mutex::new(Box::new(on_event)));
        *lock(&self.channel_handler) = Some(handler.clone());
        self.reopen_channel(handler)
    }

    fn reopen_channel(
        &self,
        handler: ChannelHandler,
    ) -> Result<(), ErrorResponse> {
        let mut channel = lock(&self.channel);
        *channel = None;
        if let Some(remote) = &self.remote {
            self.register()?;
            *channel = Some(remote.watch_channel(move |event| (lock(&handler))(event))?);
        }
        Ok(())
    }

    /// Why the event channel of [`Connection::open_channel`] broke (the
    /// daemon stopped or restarted); `None` while it is open or when none
    /// was opened. The owner then calls [`Connection::reconnect`].
    pub fn channel_lost(&self) -> Option<ErrorResponse> {
        lock(&self.channel).as_ref().and_then(EventWatcher::disconnected)
    }

    /// Connect again, for a long-lived front end at a request boundary
    /// (an MCP tool call) after the daemon went away (a request failed
    /// with `Io`, or [`Connection::channel_lost`]). Routes anew by the
    /// mode (§5.7): `start` starts the daemon again, `connect` and `auto`
    /// use a running one (`auto` runs in process only if none runs now),
    /// `off` opens a new session (the old one saves first), a server is
    /// reached again. A long-lived client registers again (`hello`; pinned
    /// leases are lost, which a note says) and the event channel is
    /// reopened. On an error the connection stays as it was, apart from a
    /// closed in-process session; the call can be repeated.
    ///
    /// No request is resent here: a request that failed in transport after
    /// it was sent may have run (the error says its outcome is uncertain),
    /// so only the caller can decide to run it again.
    pub fn reconnect(&mut self) -> Result<(), ErrorResponse> {
        *lock(&self.channel) = None;
        if let Some(session) = &self.session {
            session.shutdown().map_err(response)?;
        }
        let fresh = connect(self.options.clone())?;
        let mut notes = self.take_notes();
        notes.extend(fresh.take_notes());
        if let Some(remote) = self.remote.as_ref().filter(|remote| remote.is_registered()) {
            notes.push(match remote.take_pinned_lost() {
                Some(lost) => format!("reconnected; {lost}"),
                None => "reconnected; registered again".into(),
            });
        }
        self.route = fresh.route;
        self.backend = fresh.backend;
        self.session = fresh.session;
        self.remote = fresh.remote;
        *lock(&self.notes) = notes;
        if let Some(handler) = lock(&self.channel_handler).clone() {
            self.reopen_channel(handler)?;
        }
        Ok(())
    }

    /// Receive `topics` of `graph` (none: no subscription) on a background
    /// thread, daemon and server only. For a registered tenant the
    /// WebSocket is also its event channel: its requests' events and those
    /// of the graphs it leases arrive without a subscription, and its
    /// pinned leases last while the channel is open.
    pub fn watch(
        &self,
        graph: Option<&str>,
        topics: &[Topic],
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<EventWatcher, ErrorResponse> {
        match (&self.remote, graph) {
            (Some(remote), Some(graph)) => remote.watch(graph, topics, on_event),
            (Some(remote), None) => remote.watch_channel(on_event),
            (None, _) => Err(response(ApiError::Unsupported(
                "events of other clients exist only on the daemon or a server".into(),
            ))),
        }
    }

    /// Notes for the user since the last call: another version of the
    /// daemon (once), a renewed registration.
    pub fn take_notes(&self) -> Vec<String> {
        let mut notes = std::mem::take(&mut *self.notes.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(remote) = &self.remote {
            notes.extend(remote.take_notes());
        }
        notes
    }

    /// The load-time hint (§6), once per slow in-process load: `graph test
    /// loaded in 2.2 s; `--daemon start` keeps it loaded`.
    pub fn load_hint(&self) -> Option<String> {
        let (graph, took) = self.session.as_ref()?.take_load_time()?;
        (took > self.options.load_hint_after).then(|| {
            format!(
                "graph {graph} loaded in {:.1} s; `--daemon start` keeps it loaded",
                took.as_secs_f64()
            )
        })
    }

    /// Release the connection: an in-process session saves its graphs, and
    /// a registered long-lived tenant ends itself on the daemon or server
    /// (an error, e.g. from an older daemon, is only logged).
    pub fn close(&self) -> Result<(), ErrorResponse> {
        if self.options.lifetime == Lifetime::LongLived
            && let Some(remote) = self.remote.as_ref().filter(|remote| remote.is_registered())
            && let Err(err) = remote.control(Control::End {})
        {
            tracing::debug!("ending the tenant at exit: {}", err.message);
        }
        match &self.session {
            Some(session) => session.shutdown().map_err(response),
            None => Ok(()),
        }
    }
}

fn response(err: ApiError) -> ErrorResponse {
    ErrorResponse::from(&err)
}

/// A duration: `500ms`, `10s` (or `10`), `2m`, `1h`.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: u64 = number
        .parse()
        .map_err(|_| format!("invalid duration '{text}'"))?;
    match unit {
        "ms" => Ok(Duration::from_millis(number)),
        "" | "s" => Ok(Duration::from_secs(number)),
        "m" => Ok(Duration::from_secs(number * 60)),
        "h" => Ok(Duration::from_secs(number * 3600)),
        _ => Err(format!("invalid duration '{text}': use ms, s, m or h")),
    }
}

/// Connect as `options` say (see the module docs).
pub fn connect(options: ConnectOptions) -> Result<Connection, ErrorResponse> {
    if let Some(url) = options.server.clone().filter(|url| !url.is_empty()) {
        let remote = RemoteBackend::new(url.clone(), options.token.clone()).with_wait(options.wait);
        if options.lifetime == Lifetime::LongLived {
            // `hello` with the first request: starting stays without a
            // round trip.
            remote.register_lazily(&options.tenant_name, options.tenant_kind);
        }
        return Ok(Connection::new(Route::Server { url }, Arc::new(remote.clone()), None, Some(remote), options, Vec::new()));
    }
    match options.daemon {
        DaemonMode::Off => Ok(in_process(options)),
        #[cfg(unix)]
        _ => daemon::route(options),
        #[cfg(not(unix))]
        DaemonMode::Auto => Ok(in_process(options)),
        #[cfg(not(unix))]
        _ => Err(response(ApiError::DaemonUnavailable {
            store: options.store.display().to_string(),
            reason: "the store daemon needs Unix sockets, which this platform lacks".into(),
            hints: vec![
                "run without a daemon: --daemon off".into(),
                format!("or use a server: {} serve, then --server URL", options.program),
            ],
        })),
    }
}

/// Whether the store's daemon runs: its lock is held, in the store or in
/// the directory outside it. A missing lock file (or store) means no
/// daemon.
pub fn daemon_running(store: &Path) -> std::io::Result<bool> {
    any_locked(crate::daemon::daemon_candidates(store))
}

/// Open a lock file for reading, never through a symlink (someone planted
/// it: `ELOOP`).
fn open_lock(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn any_locked(candidates: Result<Vec<DaemonPaths>, ApiError>) -> std::io::Result<bool> {
    use fs2::FileExt;
    let candidates = match candidates {
        Ok(candidates) => candidates,
        // No store, or a socket that cannot exist: no daemon.
        Err(ApiError::DaemonUnavailable { .. }) => return Ok(false),
        Err(ApiError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(std::io::Error::other(err.to_string())),
    };
    for paths in candidates {
        let file = match open_lock(&paths.lock) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            #[cfg(unix)]
            Err(err) if err.raw_os_error() == Some(libc::ELOOP) => continue,
            Err(err) => return Err(err),
        };
        match FileExt::try_lock_shared(&file) {
            Ok(()) => {
                let _ = FileExt::unlock(&file);
            },
            Err(err) if err.kind() == fs2::lock_contended_error().kind() => return Ok(true),
            Err(err) => return Err(err),
        }
    }
    Ok(false)
}

/// The in-process session of `options`, configured by the lifetime.
fn in_process(options: ConnectOptions) -> Connection {
    let mut config = SessionConfig::new(&options.store);
    config.allow_fs = options.local.allow_fs.clone();
    config.allow_graph_paths = options.local.allow_graph_paths;
    config.render_cap = options.local.render_cap;
    config.lock_wait = options.wait;
    match options.lifetime {
        Lifetime::OneShot => {
            config.keep_open = false;
            config.save = SaveMode::OnWrite;
        },
        Lifetime::LongLived => {
            config.keep_open = true;
            config.lease = true;
            config.idle_evict = options.local.idle_evict;
        },
    }
    let mut session = Session::new(config);
    if let Some(sink) = options.events.clone() {
        // Only waits: progress reaches callers through `execute_observed`.
        session.set_event_sink(Arc::new(move |event: &Event| {
            if matches!(event, Event::Wait { .. } | Event::WaitEnd { .. }) {
                sink(event);
            }
        }));
    }
    let session = Arc::new(session);
    let backend = Arc::new(InProcess {
        session: session.clone(),
        store: options.store.clone(),
        program: options.program.clone(),
    });
    Connection::new(Route::InProcess, backend, Some(session), None, options, Vec::new())
}

/// The in-process backend: the session, with instructions on graphs the
/// store daemon holds.
struct InProcess {
    session: Arc<Session>,
    store: PathBuf,
    program: String,
}

impl InProcess {
    fn explain(
        &self,
        graph: Option<String>,
        mut response: Response,
    ) -> Response {
        if let Outcome::Error(error) = &mut response.outcome
            && error.kind == ErrorKind::Locked
            && error.message.contains("locked by another process")
            && let Some(graph) = graph
            && daemon_running(&self.store).unwrap_or(false)
        {
            let pid = error.holder.as_ref().and_then(|holder| holder.pid);
            error.message = format!(
                "graph {graph} is locked by the store daemon{}",
                pid.map(|pid| format!(" (pid {pid})")).unwrap_or_default()
            );
            error.hints = vec![
                "to use the daemon: run the command without `--daemon off` (default --daemon auto)".into(),
                format!("to release the graph: {} close {graph}", self.program),
            ];
            error.hint = error.hints.first().cloned();
        }
        response
    }
}

impl Backend for InProcess {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        let graph = request.command.graph().map(str::to_string);
        self.explain(graph, self.session.execute(request))
    }

    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        let graph = request.command.graph().map(str::to_string);
        self.explain(graph, self.session.execute_observed(request, on_event))
    }
}

/// Reaching, starting and checking the store daemon.
#[cfg(unix)]
mod daemon {
    use std::{
        fs::{
            File,
            OpenOptions,
        },
        io::{
            self,
            BufRead,
        },
        os::unix::{
            fs::{
                OpenOptionsExt,
                PermissionsExt,
            },
            process::CommandExt,
        },
        path::{
            Path,
            PathBuf,
        },
        process::{
            Child,
            Stdio,
        },
        sync::Arc,
        time::{
            Duration,
            Instant,
            SystemTime,
            UNIX_EPOCH,
        },
    };

    use fs2::FileExt;

    use super::{
        ConnectOptions,
        Connection,
        DaemonMode,
        HOST_BINARY,
        Lifetime,
        Route,
        SPAWN_ENV,
        any_locked,
        in_process,
        response,
    };
    use crate::{
        ApiError,
        Control,
        ControlReply,
        ErrorResponse,
        Event,
        EventSink,
        PROTOCOL_VERSION,
        WaitReason,
        client::{
            Health,
            RemoteBackend,
            unix,
        },
        control::DaemonInfo,
        daemon::{
            DaemonPaths,
            EXIT_ALREADY_RUNNING,
            LOCK_FILE,
            create_store,
            daemon_candidates,
            daemon_candidates_with,
            newest_log,
            sockets,
        },
    };

    const POLL: Duration = Duration::from_millis(50);
    /// How long one health check may take.
    const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
    /// Lines of `.daemon.log` in errors.
    const LOG_TAIL: usize = 8;

    /// The daemon of the store, or what to do without one.
    enum Probe {
        Absent,
        Running(PathBuf, Health),
        /// The lock was held, then became free before the socket answered:
        /// a daemon existed and stopped. Never a reason to run in process.
        Stopped(Option<String>),
    }

    /// Reports a wait for the daemon (starting, or not answering yet) as
    /// `wait` events at most once per second, ended by `wait_end`.
    struct StartWait {
        sink: Option<EventSink>,
        deadline: Instant,
        since: u64,
        last: Option<Instant>,
    }

    impl StartWait {
        fn new(
            sink: Option<EventSink>,
            deadline: Instant,
        ) -> Self {
            Self {
                sink,
                deadline,
                since: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64),
                last: None,
            }
        }

        fn tick(&mut self) {
            let Some(sink) = &self.sink else {
                return;
            };
            let now = Instant::now();
            if self.last.is_some_and(|last| now.duration_since(last) < Duration::from_secs(1)) {
                return;
            }
            self.last = Some(now);
            sink(&Event::Wait {
                request_id: None,
                graph: String::new(),
                reason: WaitReason::DaemonStart,
                holder: None,
                position: 0,
                eta_ms: Some(self.deadline.saturating_duration_since(now).as_millis() as u64),
                since: self.since,
            });
        }

        fn end(&self) {
            if let (Some(sink), Some(_)) = (&self.sink, self.last) {
                sink(&Event::WaitEnd {
                    request_id: None,
                    graph: String::new(),
                });
            }
        }
    }

    impl Drop for StartWait {
        fn drop(&mut self) {
            self.end();
        }
    }

    fn uid(options: &ConnectOptions) -> u32 {
        options.expect_uid.unwrap_or_else(unix::current_uid)
    }

    /// Both places of the store's daemon files, the primary first.
    fn candidates(options: &ConnectOptions) -> Result<Vec<DaemonPaths>, ApiError> {
        match &options.socket_dirs {
            Some((runtime, tmp)) => daemon_candidates_with(&options.store, runtime.as_deref(), tmp),
            None => daemon_candidates(&options.store),
        }
    }

    /// Whether a daemon's lock is held in either place.
    fn running(options: &ConnectOptions) -> io::Result<bool> {
        any_locked(candidates(options))
    }

    /// The daemon lock of the store, for messages.
    fn lock_text(options: &ConnectOptions) -> String {
        match candidates(options) {
            Ok(paths) => paths[0].lock.display().to_string(),
            Err(_) => options.store.join(LOCK_FILE).display().to_string(),
        }
    }

    fn store_text(options: &ConnectOptions) -> String {
        options
            .store
            .canonicalize()
            .unwrap_or_else(|_| options.store.clone())
            .display()
            .to_string()
    }

    /// The last lines of the daemon log (in either place, the one that was
    /// written last), indented, if there are any.
    fn log_tail(options: &ConnectOptions) -> Option<String> {
        let path = newest_log(candidates(options).ok()?)?;
        let file = File::open(&path).ok()?;
        let lines: Vec<String> = io::BufReader::new(file).lines().map_while(Result::ok).collect();
        let tail = &lines[lines.len().saturating_sub(LOG_TAIL)..];
        (!tail.is_empty()).then(|| {
            let mut text = format!("last lines of {}:", path.display());
            for line in tail {
                text.push_str("\n    ");
                text.push_str(line);
            }
            text
        })
    }

    /// `DaemonUnavailable` with `details`, the log tail (if `log`) and the
    /// instructions.
    fn unavailable(
        options: &ConnectOptions,
        reason: impl Into<String>,
        details: Vec<String>,
        log: bool,
    ) -> ErrorResponse {
        let store = store_text(options);
        let program = &options.program;
        let mut hints = details;
        if log && let Some(tail) = log_tail(options) {
            hints.push(tail);
        }
        hints.push(format!("to run without a daemon: {program} --daemon off …"));
        hints.push(format!(
            "to troubleshoot: {program} daemon run --store {store} --foreground; {program} daemon status"
        ));
        response(ApiError::DaemonUnavailable {
            store,
            reason: reason.into(),
            hints,
        })
    }

    pub(super) fn route(options: ConnectOptions) -> Result<Connection, ErrorResponse> {
        let deadline = Instant::now() + options.start_timeout;
        let mut wait = StartWait::new(options.events.clone(), deadline);
        match probe(&options, deadline, &mut wait)? {
            Probe::Running(socket, health) => {
                drop(wait);
                attach(options, socket, health, false)
            },
            Probe::Stopped(last) if options.daemon != DaemonMode::Start => Err(stopped(&options, last)),
            Probe::Absent | Probe::Stopped(_) => match options.daemon {
                DaemonMode::Auto | DaemonMode::Off => Ok(in_process(options)),
                DaemonMode::Connect => Err(unavailable(
                    &options,
                    "no daemon runs for this store",
                    vec![format!(
                        "to start one: {} daemon start, or use --daemon start",
                        options.program
                    )],
                    false,
                )),
                DaemonMode::Start => {
                    let (socket, health) = start(&options, deadline, &mut wait)?;
                    drop(wait);
                    attach(options, socket, health, false)
                },
            },
        }
    }

    /// `DaemonUnavailable`: a daemon held the lock and stopped while this
    /// client connected (§5.7: a connection error, not a fallback).
    fn stopped(
        options: &ConnectOptions,
        last: Option<String>,
    ) -> ErrorResponse {
        unavailable(
            options,
            format!(
                "the daemon held {} and stopped before it answered",
                lock_text(options)
            ),
            last.into_iter()
                .chain([format!("to start it again: {} daemon start, or use --daemon start", options.program)])
                .collect(),
            true,
        )
    }

    /// Whether the daemon answers on `socket`: `Ok(None)` if it does not
    /// (yet), an error if the socket is not safe to use (another owner or
    /// peer uid: nothing is sent then).
    fn answer(
        options: &ConnectOptions,
        socket: &Path,
        last: &mut Option<String>,
    ) -> Result<Option<Health>, ErrorResponse> {
        if std::fs::symlink_metadata(socket).is_err() {
            *last = Some(format!("socket {}: missing", socket.display()));
            return Ok(None);
        }
        match unix::connect_checked(socket, uid(options)) {
            Ok(_) => {},
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied =>
                return Err(unavailable(options, err.to_string(), Vec::new(), false)),
            Err(err) => {
                *last = Some(format!("socket {}: {err}", socket.display()));
                return Ok(None);
            },
        }
        match RemoteBackend::unix_as(socket, uid(options)).health_within(HEALTH_TIMEOUT) {
            Ok(health) => Ok(Some(health)),
            Err(err) => {
                *last = Some(err.message);
                Ok(None)
            },
        }
    }

    /// Find a running daemon; wait (up to `deadline`) while its lock is held
    /// but its socket does not answer. The lock is checked first: the
    /// socket path is derived (and may fail) only for a held lock.
    fn probe(
        options: &ConnectOptions,
        deadline: Instant,
        wait: &mut StartWait,
    ) -> Result<Probe, ErrorResponse> {
        let running = |options: &ConnectOptions| {
            running(options).map_err(|err| {
                unavailable(options, format!("cannot check {}: {err}", lock_text(options)), Vec::new(), false)
            })
        };
        // Lock free: no daemon, and a socket left there is stale.
        if !running(options)? {
            return Ok(Probe::Absent);
        }
        let sockets = sockets(candidates(options).map_err(response)?);
        let mut last = None;
        loop {
            // The lock was held: if it is free now, that daemon stopped.
            if !running(options)? {
                return Ok(Probe::Stopped(last));
            }
            // A daemon started before a `chmod` of the store sits at the
            // other candidate.
            for socket in &sockets {
                if let Some(health) = answer(options, socket, &mut last)? {
                    return Ok(Probe::Running(socket.clone(), health));
                }
            }
            if Instant::now() >= deadline {
                return Err(unavailable(
                    options,
                    format!(
                        "the daemon holds {} but does not answer within {} s",
                        lock_text(options),
                        options.start_timeout.as_secs_f64()
                    ),
                    last.into_iter().collect(),
                    true,
                ));
            }
            wait.tick();
            std::thread::sleep(POLL);
        }
    }

    /// The binary that runs `daemon run`: the caller if it hosts the
    /// daemon, else `context-http` next to it, else on `PATH`.
    fn host(options: &ConnectOptions) -> Result<PathBuf, ErrorResponse> {
        if let Some(host) = &options.host {
            return Ok(host.clone());
        }
        let exe = std::env::current_exe().ok();
        if options.self_hosts && let Some(exe) = &exe {
            return Ok(exe.clone());
        }
        let executable = |path: &Path| {
            std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        };
        if let Some(dir) = exe.as_deref().and_then(Path::parent) {
            let candidate = dir.join(HOST_BINARY);
            if executable(&candidate) {
                return Ok(candidate);
            }
        }
        if let Some(path) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path) {
                let candidate = dir.join(HOST_BINARY);
                if executable(&candidate) {
                    // Absolute: the daemon runs in the store directory.
                    return Ok(candidate.canonicalize().unwrap_or(candidate));
                }
            }
        }
        Err(unavailable(
            options,
            format!("no daemon host found: {} hosts no daemon, and no {HOST_BINARY} is next to it or on PATH", options.program),
            vec![format!(
                "install {HOST_BINARY} (cargo install --path tools/http/context-http) next to {} or on PATH",
                exe.as_deref().map_or_else(|| options.program.clone(), |exe| exe.display().to_string())
            )],
            false,
        ))
    }

    /// `<host> daemon run --store <store>`: a new session, stdin and stdout
    /// on `/dev/null`, stderr appended to the daemon log, working directory
    /// the store, and only [`SPAWN_ENV`] in its environment.
    fn spawn(
        host: &Path,
        store: &Path,
        paths: &DaemonPaths,
        options: &ConnectOptions,
    ) -> io::Result<Child> {
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&paths.log)?;
        let mut command = std::process::Command::new(host);
        command
            .args(["daemon", "run", "--store"])
            .arg(store)
            .args(&options.daemon_args)
            .env_clear()
            .current_dir(store)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        for key in SPAWN_ENV {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        // SAFETY: setsid is async-signal-safe and touches no memory of the
        // parent.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command.spawn()
    }

    /// Take the start lock (other clients may start the daemon meanwhile).
    fn start_lock(
        options: &ConnectOptions,
        path: &Path,
        deadline: Instant,
        wait: &mut StartWait,
    ) -> Result<File, ErrorResponse> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|err| unavailable(options, format!("cannot open {}: {err}", path.display()), Vec::new(), false))?;
        loop {
            match file.try_lock_exclusive() {
                Ok(()) => return Ok(file),
                Err(err) if err.kind() == fs2::lock_contended_error().kind() => {},
                Err(err) =>
                    return Err(unavailable(options, format!("cannot lock {}: {err}", path.display()), Vec::new(), false)),
            }
            if Instant::now() >= deadline {
                return Err(unavailable(
                    options,
                    format!("another client is starting the daemon and did not finish within {} s", options.start_timeout.as_secs_f64()),
                    Vec::new(),
                    true,
                ));
            }
            wait.tick();
            std::thread::sleep(POLL);
        }
    }

    /// Start the daemon (unless another client did) and wait until it
    /// answers.
    fn start(
        options: &ConnectOptions,
        deadline: Instant,
        wait: &mut StartWait,
    ) -> Result<(PathBuf, Health), ErrorResponse> {
        create_store(&options.store)
            .map_err(|err| unavailable(options, format!("cannot create the store: {err}"), Vec::new(), false))?;
        let store = options
            .store
            .canonicalize()
            .map_err(|err| unavailable(options, format!("cannot resolve the store: {err}"), Vec::new(), false))?;
        let paths = candidates(options).map_err(response)?.swap_remove(0);
        paths
            .prepare()
            .map_err(|err| unavailable(options, format!("cannot use the daemon directory: {err}"), Vec::new(), false))?;
        let _start_lock = start_lock(options, &paths.start_lock, deadline, wait)?;
        if let Probe::Running(socket, health) = probe(options, deadline, wait)? {
            return Ok((socket, health));
        }
        let socket = paths.socket.clone();
        let host = host(options)?;
        let started = format!("`{} daemon run`", host.display());
        // A daemon exits at once when its lock is taken; the lock is only
        // probed for an instant, so one retry covers that race. Any other
        // failure is a configuration error that a second start repeats.
        for attempt in 0..2 {
            let mut child = spawn(&host, &store, &paths, options).map_err(|err| {
                unavailable(options, format!("cannot start {started}: {err}"), Vec::new(), false)
            })?;
            let pid = child.id();
            let mut last = None;
            let exited = loop {
                if let Ok(Some(status)) = child.try_wait() {
                    break status;
                }
                if let Some(health) = answer(options, &socket, &mut last)? {
                    // Reap the daemon when it exits while this client lives.
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    return Ok((socket, health));
                }
                if Instant::now() >= deadline {
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    return Err(unavailable(
                        options,
                        format!("no answer from the daemon within {} s", options.start_timeout.as_secs_f64()),
                        last.into_iter()
                            .chain([format!("started {started} (pid {pid})")])
                            .collect(),
                        true,
                    ));
                }
                wait.tick();
                std::thread::sleep(POLL);
            };
            if let Probe::Running(socket, health) = probe(options, deadline, wait)? {
                return Ok((socket, health));
            }
            if attempt == 1 || exited.code() != Some(EXIT_ALREADY_RUNNING) || Instant::now() >= deadline {
                return Err(unavailable(
                    options,
                    format!("the daemon could not start: {started} (pid {pid}) exited ({exited})"),
                    Vec::new(),
                    true,
                ));
            }
        }
        unreachable!("the loop returns")
    }

    /// Why a daemon is busy, `None` when it is idle (no loaded graphs, no
    /// running or queued requests).
    fn busy(remote: &RemoteBackend) -> Option<String> {
        match remote.control(Control::Status {}) {
            Ok(ControlReply::Status { status }) => {
                let loaded: Vec<&str> =
                    status.graphs.iter().filter(|graph| graph.loaded).map(|graph| graph.graph.as_str()).collect();
                let active = status
                    .graphs
                    .iter()
                    .filter(|graph| graph.running.is_some() || !graph.queue.is_empty())
                    .count();
                (!loaded.is_empty() || active > 0).then(|| {
                    format!(
                        "the daemon is busy: {} tenants, loaded graphs: {}, {active} graphs with running requests",
                        status.tenants.len(),
                        if loaded.is_empty() { "none".into() } else { loaded.join(", ") }
                    )
                })
            },
            Ok(_) | Err(_) => Some("the daemon's status could not be read".into()),
        }
    }

    fn incompatible(
        options: &ConnectOptions,
        daemon: &DaemonInfo,
        busy: Option<String>,
    ) -> ErrorResponse {
        let program = &options.program;
        let mut hints: Vec<String> = busy.into_iter().collect();
        hints.extend([
            format!(
                "to wait: rerun when `{program} daemon status` shows it idle (with --daemon start it is then replaced automatically)"
            ),
            format!("to replace it now: {program} daemon stop --force   (drops the other tenants' leases)"),
            "to run without a daemon: --daemon off (queries only while the daemon holds the graph)".into(),
        ]);
        response(ApiError::DaemonIncompatible {
            daemon: format!("{} (protocol {}, pid {})", daemon.version, daemon.protocol, daemon.pid),
            client: format!("{} (protocol {PROTOCOL_VERSION})", env!("CARGO_PKG_VERSION")),
            hints,
        })
    }

    /// Stop an idle daemon of another protocol and wait until it is gone.
    fn replace(
        options: &ConnectOptions,
        remote: &RemoteBackend,
        daemon: &DaemonInfo,
    ) -> Result<(), ErrorResponse> {
        if let Err(err) = remote.control(Control::Shutdown { force: false }) {
            let mut error = incompatible(options, daemon, Some(format!("it refused to stop: {}", err.message)));
            error.hints.retain(|hint| !hint.starts_with("to wait"));
            return Err(error);
        }
        let deadline = Instant::now() + options.start_timeout;
        while running(options).unwrap_or(false) {
            if Instant::now() >= deadline {
                return Err(unavailable(
                    options,
                    format!("the daemon of protocol {} did not exit within {} s", daemon.protocol, options.start_timeout.as_secs_f64()),
                    Vec::new(),
                    true,
                ));
            }
            std::thread::sleep(POLL);
        }
        Ok(())
    }

    /// Notes on a daemon of this protocol: another version, or a binary
    /// replaced since it started.
    pub(super) fn attach_notes(
        options: &ConnectOptions,
        daemon: &DaemonInfo,
    ) -> Vec<String> {
        let mut notes = Vec::new();
        if daemon.protocol != PROTOCOL_VERSION {
            return notes;
        }
        if daemon.version != env!("CARGO_PKG_VERSION") {
            notes.push(format!(
                "the daemon (pid {}) runs version {}; this client is version {}",
                daemon.pid,
                daemon.version,
                env!("CARGO_PKG_VERSION"),
            ));
        }
        if daemon.binary_replaced {
            notes.push(format!(
                "the daemon (pid {}) runs a binary that was replaced since it started; restart it with `{} daemon stop`",
                daemon.pid, options.program
            ));
        }
        notes
    }

    fn attach(
        options: ConnectOptions,
        socket: PathBuf,
        health: Health,
        replaced: bool,
    ) -> Result<Connection, ErrorResponse> {
        let daemon = health.daemon();
        let remote = RemoteBackend::unix_as(&socket, uid(&options))
            .with_wait(options.wait)
            .with_peer(daemon.clone());
        let mut notes = Vec::new();
        if daemon.protocol != PROTOCOL_VERSION && options.accept_other_protocol {
            notes.push(format!(
                "the daemon (pid {}) speaks protocol {}, this client {PROTOCOL_VERSION}; only its controls are used",
                daemon.pid, daemon.protocol
            ));
        } else if daemon.protocol != PROTOCOL_VERSION {
            let busy = busy(&remote);
            if options.daemon == DaemonMode::Start && !replaced && busy.is_none() {
                replace(&options, &remote, &daemon)?;
                let deadline = Instant::now() + options.start_timeout;
                let mut wait = StartWait::new(options.events.clone(), deadline);
                let (socket, health) = start(&options, deadline, &mut wait)?;
                drop(wait);
                return attach(options, socket, health, true);
            }
            return Err(incompatible(&options, &daemon, busy));
        }
        notes.extend(attach_notes(&options, &daemon));
        if options.lifetime == Lifetime::LongLived && daemon.protocol == PROTOCOL_VERSION {
            remote.register(&options.tenant_name, options.tenant_kind)?;
        }
        Ok(Connection::new(
            Route::Daemon { socket, daemon },
            Arc::new(remote.clone()),
            None,
            Some(remote),
            options,
            notes,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Command,
        client::tests::{
            Reply,
            error_body,
            hello_reply,
            mock_server,
        },
    };

    /// A long-lived connection to an explicit server registers lazily:
    /// nothing at `connect`, `hello` before its first request, which then
    /// carries the tenant secret.
    #[test]
    fn a_long_lived_server_connection_registers_with_its_first_request() {
        let (url, seen) = mock_server(|request| {
            Reply::Json(if request.is_hello() { hello_reply("s") } else { error_body("not_found") })
        });
        let mut options = ConnectOptions::new("unused-store", "test", TenantKind::Shell);
        options.server = Some(url);
        options.lifetime = Lifetime::LongLived;
        let connection = connect(options).unwrap();
        assert!(lock(&seen).is_empty(), "connect sends nothing");
        connection.backend().execute(Request::new(Command::List));
        let seen = lock(&seen).clone();
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(seen[0].is_hello() && seen[0].auth.is_none(), "{seen:?}");
        assert_eq!(seen[1].auth.as_deref(), Some("Bearer s"), "{seen:?}");
        assert!(connection.remote().unwrap().is_registered());
    }

    fn ends(seen: &Mutex<Vec<crate::client::tests::Seen>>) -> usize {
        lock(seen).iter().filter(|request| request.body.contains(r#""control":"end""#)).count()
    }

    /// Closing a registered long-lived connection ends its tenant; an older
    /// daemon rejecting the control changes nothing, and a one-shot
    /// connection sends nothing.
    #[test]
    fn close_ends_the_tenant_of_a_long_lived_connection_and_ignores_a_rejection() {
        let (url, seen) = mock_server(|request| {
            Reply::Json(if request.is_hello() { hello_reply("s") } else { error_body("invalid_input") })
        });
        let connect_to = |lifetime| {
            let mut options = ConnectOptions::new("unused-store", "test", TenantKind::Shell);
            options.server = Some(url.clone());
            options.lifetime = lifetime;
            let connection = connect(options).unwrap();
            connection.register().unwrap();
            connection
        };
        connect_to(Lifetime::OneShot).close().unwrap();
        assert_eq!(ends(&seen), 0);
        connect_to(Lifetime::LongLived).close().unwrap();
        assert_eq!(ends(&seen), 1);
    }

    /// The note about a daemon of this protocol: its version, and a binary
    /// replaced since it started.
    #[cfg(unix)]
    #[test]
    fn notes_name_a_replaced_binary_and_another_version() {
        use crate::PROTOCOL_VERSION;
        let options = ConnectOptions::new("unused-store", "context-cli", TenantKind::Cli);
        let info = |version: &str, binary_replaced| DaemonInfo {
            version: version.into(),
            protocol: PROTOCOL_VERSION,
            pid: 42,
            started_at: 0,
            binary_replaced,
        };
        let version = env!("CARGO_PKG_VERSION");
        assert!(daemon::attach_notes(&options, &info(version, false)).is_empty());
        assert_eq!(
            daemon::attach_notes(&options, &info(version, true)),
            ["the daemon (pid 42) runs a binary that was replaced since it started; restart it with `context-cli daemon stop`"]
        );
        let notes = daemon::attach_notes(&options, &info("0.0.1", false));
        assert_eq!(notes, [format!("the daemon (pid 42) runs version 0.0.1; this client is version {version}")]);
    }

    /// A reconnect says pinned leases were lost only when there were some.
    #[test]
    fn a_reconnect_note_names_pinned_leases_only_when_there_were_some() {
        let (url, _) = mock_server(|request| {
            Reply::Json(if request.is_hello() {
                hello_reply("s")
            } else if request.body.contains(r#""control":"lease""#) {
                r#"{"ok":{"reply":"lease","graph":"g","mode":"shared","pinned":true,"capped":false}}"#.into()
            } else {
                error_body("not_found")
            })
        });
        let mut options = ConnectOptions::new("unused-store", "test", TenantKind::Shell);
        options.server = Some(url);
        options.lifetime = Lifetime::LongLived;
        let mut connection = connect(options).unwrap();
        connection.register().unwrap();
        connection.reconnect().unwrap();
        assert_eq!(connection.take_notes(), ["reconnected; registered again"]);

        let remote = connection.remote().unwrap().clone();
        remote
            .control(Control::Lease { graph: "g".into(), mode: crate::control::LeaseMode::Shared, wait_ms: None, ttl_ms: None })
            .unwrap();
        connection.reconnect().unwrap();
        assert_eq!(connection.take_notes(), ["reconnected; pinned leases on g were lost; lease them again"]);
    }
}
