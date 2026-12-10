//! One connection path for every front end (plan
//! `20261201_PLAN_CONTEXT_DAEMON.md` §5.7, §5.9): [`connect`] returns a
//! [`Connection`] whose backend depends only on the [`ConnectOptions`] and
//! on whether the store's daemon runs (feature `client`).
//!
//! | mode            | daemon running | no daemon               |
//! |-----------------|----------------|-------------------------|
//! | `connect`       | the daemon     | `DaemonUnavailable`     |
//! | `start` (default) | the daemon   | start it, then use it   |
//!
//! There is no in-process mode: daemon failures are errors with hints,
//! never a fallback.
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
//! probes again, then spawns `<host> daemon run --store <store>` (the host is
//! `context-http` next to the caller, else on `PATH`) in a new session, with stdin and stdout on `/dev/null`, stderr in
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
//! request (the daemon starting) go to
//! [`ConnectOptions::events`]. [`Connection::watch`] subscribes to graph
//! events of the daemon.


mod connection;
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

use crate::{
    ApiError,
    Backend,
    ErrorResponse,
    Event,
    EventSink,
    TenantKind,
    client::{
        EventWatcher,
        RemoteBackend,
    },
    control::DaemonInfo,
};


/// How long a client waits for a daemon to start or to answer.
pub const DEFAULT_START_TIMEOUT: Duration = Duration::from_secs(10);
pub use crate::daemon::START_LOCK_FILE;
/// The daemon host looked up next to the caller and on `PATH`.
pub const HOST_BINARY: &str = "context-http";
/// The only environment variables a spawned daemon gets: the process basics
/// and the telemetry settings. `CONTEXT_TOKEN` and the other `CONTEXT_*`
/// variables of a client are not forwarded.
pub const SPAWN_ENV: [&str; 9] = [
    "PATH",
    "HOME",
    "XDG_RUNTIME_DIR",
    "RUST_LOG",
    "CONTEXT_LOG",
    "CONTEXT_TRACE",
    "CONTEXT_CAPTURE",
    "CONTEXT_PROFILE",
    "CONTEXT_TELEMETRY",
];

/// How a front end uses the store daemon (`--daemon`, `CONTEXT_DAEMON`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DaemonMode {
    /// The daemon; `DaemonUnavailable` if none runs (starts nothing).
    Connect,
    /// The daemon, started if none runs.
    #[default]
    Start,
}

impl DaemonMode {
    pub const NAMES: [&'static str; 2] = ["connect", "start"];

    pub fn as_str(self) -> &'static str {
        match self {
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
            "connect" => Ok(DaemonMode::Connect),
            "start" => Ok(DaemonMode::Start),
            other => Err(format!("invalid daemon mode '{other}': use connect or start")),
        }
    }
}

/// How long the front end lives; decides whether it registers as a
/// tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lifetime {
    /// One command: anonymous requests.
    #[default]
    OneShot,
    /// A shell or an MCP server: the client registers as a tenant (on the
    /// daemon in [`connect`], on a server with its first request) and ends
    /// itself at [`Connection::close`].
    LongLived,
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
    /// Wait up to this long for a busy graph: the writer queue or an
    /// exclusive lease on the daemon (`?wait_ms=`).
    pub wait: Option<Duration>,
    /// How long to wait for a daemon to start or answer.
    pub start_timeout: Duration,
    /// Store-level flags of a daemon this client starts.
    pub daemon_args: Vec<OsString>,
    /// The front end's command name, used in hints.
    pub program: String,
    /// Receives waits that belong to no observed request: the daemon
    /// starting (`wait` with reason `daemon_start`, graph `""`), ended by
    /// `wait_end`.
    pub events: Option<EventSink>,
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
    /// Mode `start`, one-shot, the defaults of `program`.
    pub fn new(
        store: impl Into<PathBuf>,
        program: impl Into<String>,
        kind: TenantKind,
    ) -> Self {
        let program = program.into();
        Self {
            store: store.into(),
            daemon: DaemonMode::default(),
            server: None,
            token: None,
            tenant_name: program.clone(),
            tenant_kind: kind,
            lifetime: Lifetime::OneShot,
            wait: None,
            start_timeout: DEFAULT_START_TIMEOUT,
            daemon_args: Vec::new(),
            program,
            events: None,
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
    remote: RemoteBackend,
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
        return Ok(Connection::new(Route::Server { url }, remote, options, Vec::new()));
    }
    #[cfg(unix)]
    {
        reach::route(options)
    }
    #[cfg(not(unix))]
    {
        Err(response(ApiError::DaemonUnavailable {
            store: options.store.display().to_string(),
            reason: "the store daemon needs Unix sockets, which this platform lacks".into(),
            hints: vec![format!("use a server: {} serve, then --server URL", options.program)],
        }))
    }
}
