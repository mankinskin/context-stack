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


mod connection;
mod in_process;
mod lock;
#[cfg(unix)]
mod reach;
#[cfg(test)]
mod tests;

pub use self::lock::daemon_running;

use std::{
    ffi::OsString,
    fmt,
    path::PathBuf,
    str::FromStr,
    sync::{
        Arc,
        Mutex,
    },
    time::Duration,
};

use self::in_process::in_process;
use crate::{
    ApiError,
    Backend,
    ErrorResponse,
    Event,
    EventSink,
    Session,
    TenantKind,
    client::{
        EventWatcher,
        RemoteBackend,
    },
    control::DaemonInfo,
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

impl fmt::Debug for Connection {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        f.debug_struct("Connection").field("route", &self.route).finish()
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
        _ => reach::route(options),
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
