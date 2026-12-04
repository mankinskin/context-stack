//! The store daemon (plan `20261201_PLAN_CONTEXT_DAEMON.md` §5.1–§5.3):
//! one process per store directory, serving the routes of
//! [`crate::daemon_router`] on the store's Unix socket with the admin scope.
//!
//! - **Single instance:** an exclusive flock on `<store>/.daemon.lock` (or
//!   the lock outside a store that others can write to) for the whole life
//!   of the daemon; it refuses to start while the other place's lock is
//!   held. Holding it, a leftover socket is stale
//!   and is removed before binding.
//! - **Socket:** [`context_api::daemon::daemon_candidates_with`]: in the
//!   store, under the runtime directory when the store path is long, or in
//!   `/tmp/context-engine-<uid>/` (with the lock and the log) when others
//!   can write to the store; created with mode 0600 under umask 0077, in a
//!   directory that only the daemon's user can write to; connections from
//!   other uids are dropped on accept.
//! - **No file access:** the session has no `allow_fs` and refuses graph
//!   references by path; clients read files and send text.
//! - **Timers:** [`context_api::host::Host::reap`] ends idle tenants and
//!   leases and unloads idle graphs; without loaded graphs and running
//!   requests for `idle_exit`, the daemon exits, unless a public listener
//!   is open (`listen`, `serve`). `shutdown` stops it the same way.
//! - **Public listeners:** `listen` opens TCP listeners with the client
//!   scope and per-client tokens, `unlisten` closes them (see
//!   [`crate::AppState`]).
//! - **Exit:** one sequence: the host stops admitting requests (new ones
//!   get `DaemonUnavailable`), requests admitted before finish and
//!   WebSocket requests send their replies, the WebSockets close, dirty
//!   graphs are saved and unloaded, then the socket is removed and the lock
//!   released. If a graph fails to save, it stays loaded; the idle exit and
//!   an unforced `shutdown` then keep the daemon running (admitting again,
//!   the error in `status`) and retry later, while a forced shutdown exits
//!   and logs the graphs it could not save.
//! - **Log:** `<store>/.daemon.log` or the log outside the store (mode 0600) records requests by kind,
//!   graph, size and tenant public id, never input text, headers or
//!   secrets.

use std::{
    fs::{
        File,
        OpenOptions,
    },
    future::Future,
    io,
    os::unix::fs::{
        FileTypeExt,
        OpenOptionsExt,
        PermissionsExt,
    },
    path::{
        Path,
        PathBuf,
    },
    time::Duration,
};

use context_api::{
    daemon::{
        BinaryIdentity,
        check_private_dir,
        create_store,
        daemon_candidates,
        daemon_candidates_with,
        DaemonPaths,
    },
    host::{
        Caller,
        HostTiming,
    },
    ErrorResponse,
};
use fs2::FileExt;
use tokio::{
    net::{
        unix::SocketAddr as UnixAddr,
        UnixListener,
        UnixStream,
    },
    sync::oneshot,
    time::Instant,
};

use crate::{
    args::{
        parse_duration,
        parse_save,
        parse_size,
        SaveArg,
    },
    joined,
    routes::daemon_router,
    state::{
        AppState,
        DaemonSetup,
        Exit,
    },
    Error,
    ServerConfig,
    DEFAULT_KEEPALIVE,
    DEFAULT_MAX_BODY,
    DEFAULT_RENDER_CAP,
};

/// Default `--idle-exit`.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(15 * 60);
/// Default `--max-queued`.
pub const DEFAULT_MAX_QUEUED: usize = 4;
/// Default `--max-tenants-per-token`.
pub const DEFAULT_MAX_TENANTS_PER_TOKEN: u32 = 64;
/// Longest wait before an exit that failed to save is tried again.
const EXIT_RETRY_MAX: Duration = Duration::from_secs(60);
/// How long the listener may take to finish its connections at the end.
const SERVER_STOP_WAIT: Duration = Duration::from_secs(5);

/// Configuration of a store daemon.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    /// Directory of `<name>.ctx` graphs; created if missing.
    pub store_dir: PathBuf,
    pub save: SaveArg,
    /// `lease-idle`, `exclusive-idle`, `graph-idle` and the host's wait
    /// intervals.
    pub timing: HostTiming,
    /// Exit after this long without loaded graphs and running requests.
    pub idle_exit: Duration,
    /// WebSocket ping interval (15 s; shortened by tests).
    pub keepalive: Duration,
    /// Writes one tenant may have queued; the next one gets `Busy`.
    pub max_queued_per_tenant: usize,
    /// Live tenants one token may have (the socket is not limited).
    pub max_tenants_per_token: u32,
    /// Request body limit in bytes.
    pub max_body: usize,
    /// Hard vertex cap of render/export.
    pub render_cap: Option<usize>,
    /// Frontend served by public listeners for paths outside `/v1`.
    pub static_dir: Option<PathBuf>,
    /// `$XDG_RUNTIME_DIR`: the socket directory when `<store>/.daemon.sock`
    /// is too long for a socket address.
    pub runtime_dir: Option<PathBuf>,
    /// Test hook: treat every connection as coming from this uid instead
    /// of the peer's (`SO_PEERCRED`).
    #[doc(hidden)]
    pub forge_peer_uid: Option<u32>,
    /// Test hook: report this protocol version (`hello`, `/v1/health`,
    /// `status`) and accept only it in `hello`, so clients meet a daemon of
    /// another protocol while the protocol stays at 1.
    #[doc(hidden)]
    pub report_protocol: Option<u32>,
    /// Test hook: watch this file for replacement instead of the daemon's
    /// executable.
    #[doc(hidden)]
    pub binary: Option<BinaryIdentity>,
    /// Test hook: the base of the `context-engine-<uid>` fallback socket
    /// directory (default `/tmp`).
    #[doc(hidden)]
    pub fallback_dir: Option<PathBuf>,
}

impl DaemonConfig {
    /// Defaults, with the runtime directory from `$XDG_RUNTIME_DIR`.
    pub fn new(store_dir: impl Into<PathBuf>) -> Self {
        Self {
            store_dir: store_dir.into(),
            save: SaveArg::OnRead,
            timing: HostTiming::default(),
            idle_exit: DEFAULT_IDLE_EXIT,
            keepalive: DEFAULT_KEEPALIVE,
            max_queued_per_tenant: DEFAULT_MAX_QUEUED,
            max_tenants_per_token: DEFAULT_MAX_TENANTS_PER_TOKEN,
            max_body: DEFAULT_MAX_BODY,
            render_cap: Some(DEFAULT_RENDER_CAP),
            static_dir: None,
            runtime_dir: std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
            forge_peer_uid: None,
            report_protocol: None,
            binary: None,
            fallback_dir: None,
        }
    }

    /// The daemon of `serve`: its limits, save policy and frontend.
    pub(crate) fn from_server(server: &ServerConfig) -> Self {
        let mut config = Self::new(&server.store_dir);
        config.save = server.save.unwrap_or(SaveArg::OnRead);
        config.max_body = server.max_body;
        config.render_cap = server.render_cap;
        config.keepalive = server.keepalive;
        config.max_tenants_per_token = server.max_tenants_per_token.unwrap_or(DEFAULT_MAX_TENANTS_PER_TOKEN);
        config.static_dir = server.static_dir.clone();
        if let Some((runtime, tmp)) = &server.socket_dirs {
            config.runtime_dir = runtime.clone();
            config.fallback_dir = Some(tmp.clone());
        }
        config
    }

    fn server_config(&self) -> ServerConfig {
        let mut config = ServerConfig::new(&self.store_dir);
        config.save = Some(self.save);
        config.static_dir = self.static_dir.clone();
        config.max_body = self.max_body;
        config.render_cap = self.render_cap;
        config.keepalive = self.keepalive;
        config
    }
}

/// Flags of `daemon run`.
#[derive(Debug, Clone, clap::Args)]
pub struct DaemonArgs {
    /// Graph store directory.
    #[arg(
        long,
        value_name = "DIR",
        env = "CONTEXT_STORE",
        default_value = ".context-engine"
    )]
    pub store: PathBuf,

    /// on-read | interval=30s | manual. Graphs are also saved before they
    /// are unloaded and when the daemon exits.
    #[arg(long, value_name = "POLICY", default_value = "on-read", value_parser = parse_save)]
    pub save: SaveArg,

    /// Implicit leases, and tenants without an event channel, end after
    /// this long without a request.
    #[arg(long, value_name = "DURATION", default_value = "10m", value_parser = parse_duration)]
    pub lease_idle: Duration,

    /// An exclusive lease ends after this long without a request from its
    /// holder.
    #[arg(long, value_name = "DURATION", default_value = "5m", value_parser = parse_duration)]
    pub exclusive_idle: Duration,

    /// A graph without leases is saved and unloaded after this long unused.
    #[arg(long, value_name = "DURATION", default_value = "10m", value_parser = parse_duration)]
    pub graph_idle: Duration,

    /// Exit after this long without loaded graphs and running requests.
    #[arg(long, value_name = "DURATION", default_value = "15m", value_parser = parse_duration)]
    pub idle_exit: Duration,

    /// Writes one tenant may have queued.
    #[arg(long, value_name = "N", default_value_t = DEFAULT_MAX_QUEUED)]
    pub max_queued: usize,

    /// Live tenants one token may have; over it, `hello` and `/v1/mcp`
    /// `initialize` fail with 429.
    #[arg(
        long,
        value_name = "N",
        default_value_t = DEFAULT_MAX_TENANTS_PER_TOKEN,
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub max_tenants_per_token: u32,

    /// Request body limit, e.g. 64MiB, 512KB, 1048576.
    #[arg(long, value_name = "SIZE", default_value = "64MiB", value_parser = parse_size)]
    pub max_body: usize,

    /// Hard vertex cap of render/export, not liftable by `force`.
    #[arg(long, value_name = "N", default_value_t = DEFAULT_RENDER_CAP)]
    pub render_cap: usize,

    /// Log to stderr instead of `<store>/.daemon.log`.
    #[arg(long)]
    pub foreground: bool,

    /// WebSocket keep-alive interval (tests shorten it).
    #[arg(long, value_name = "DURATION", default_value = "15s", value_parser = parse_duration, hide = true)]
    pub keepalive: Duration,

    /// Test hook: report this protocol version (see
    /// `DaemonConfig::report_protocol`).
    #[arg(long, value_name = "N", hide = true)]
    pub report_protocol: Option<u32>,
}

impl DaemonArgs {
    pub fn into_config(self) -> DaemonConfig {
        let mut config = DaemonConfig::new(self.store);
        config.save = self.save;
        config.timing.lease_idle = self.lease_idle;
        config.timing.exclusive_idle = self.exclusive_idle;
        config.timing.graph_idle = self.graph_idle;
        config.idle_exit = self.idle_exit;
        config.max_queued_per_tenant = self.max_queued;
        config.max_tenants_per_token = self.max_tenants_per_token;
        config.max_body = self.max_body;
        config.render_cap = Some(self.render_cap);
        config.keepalive = self.keepalive;
        config.report_protocol = self.report_protocol;
        config
    }
}

/// Open the daemon log of `store` (see [`daemon_candidates_with`]) for
/// appending (mode 0600), creating the store and, when the log is outside
/// it, its private directory if needed.
pub fn open_log(store: &Path) -> io::Result<File> {
    create_store(store)?;
    open_paths_log(daemon_candidates(store))
}

/// [`open_log`] with an explicit `runtime` directory and base `tmp` of the
/// fallback directory.
pub fn open_log_with(
    store: &Path,
    runtime: Option<&Path>,
    tmp: &Path,
) -> io::Result<File> {
    create_store(store)?;
    open_paths_log(daemon_candidates_with(store, runtime, tmp))
}

fn open_paths_log(candidates: Result<Vec<DaemonPaths>, context_api::ApiError>) -> io::Result<File> {
    let paths = candidates
        .map_err(|err| io::Error::other(err.to_string()))?
        .swap_remove(0);
    paths.prepare()?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&paths.log)
}

fn current_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// Whether another daemon holds the lock at `path`, which is never created
/// and never followed (a symlink there counts as no lock).
fn other_lock_held(path: &Path) -> Result<bool, Error> {
    let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        // A symlink is no lock of ours: someone planted it.
        Err(err) if err.raw_os_error() == Some(libc::ELOOP) => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    match FileExt::try_lock_shared(&file) {
        Ok(()) => Ok(false),
        Err(err) if err.kind() == fs2::lock_contended_error().kind() => Ok(true),
        Err(err) => Err(err.into()),
    }
}

/// Bind `socket` with mode 0600: umask 0077 during `bind`, so the socket is
/// never briefly accessible to others.
fn bind_private(socket: &Path) -> io::Result<UnixListener> {
    // SAFETY: umask only swaps the process file mode mask.
    let previous = unsafe { libc::umask(0o077) };
    let bound = UnixListener::bind(socket);
    // SAFETY: as above, restoring the previous mask.
    unsafe { libc::umask(previous) };
    let listener = bound?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// The store socket, accepting only connections of the daemon's user.
struct PeerChecked {
    listener: UnixListener,
    uid: u32,
    forge: Option<u32>,
}

impl axum::serve::Listener for PeerChecked {
    type Io = UnixStream;
    type Addr = UnixAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, addr) = match self.listener.accept().await {
                Ok(accepted) => accepted,
                Err(err) => {
                    tracing::warn!(%err, "accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                },
            };
            let peer = match self.forge {
                Some(uid) => Ok(uid),
                None => stream.peer_cred().map(|cred| cred.uid()),
            };
            match peer {
                Ok(uid) if uid == self.uid => return (stream, addr),
                Ok(uid) => tracing::warn!(uid, "refused a connection of another user"),
                Err(err) => tracing::warn!(%err, "refused a connection without peer credentials"),
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

/// A store daemon holding its lock and socket, not yet serving.
pub struct Daemon {
    state: AppState,
    listener: PeerChecked,
    socket: PathBuf,
    lock: File,
}

impl Daemon {
    /// Take the store's daemon lock (and check that no daemon holds the
    /// lock of the other place), check the daemon directory, remove a stale
    /// socket and bind a new one.
    pub async fn bind(config: DaemonConfig) -> Result<Self, Error> {
        create_store(&config.store_dir)?;
        let store = config.store_dir.canonicalize()?;
        // Before the lock file: a store whose socket path cannot work
        // leaves no lock file behind.
        let tmp = config.fallback_dir.as_deref().unwrap_or(Path::new("/tmp"));
        let mut candidates = daemon_candidates_with(&store, config.runtime_dir.as_deref(), tmp)
            .map_err(|err| Error::Daemon(ErrorResponse::from(&err)))?;
        let paths = candidates.remove(0);
        paths.prepare().map_err(|err| Error::Config(err.to_string()))?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&paths.lock)?;
        if lock.try_lock_exclusive().is_err() {
            return Err(Error::AlreadyRunning(store, paths.lock));
        }
        // A `chmod` of the store since another daemon started moved the
        // primary place: that daemon holds the lock of the other one.
        for other in &candidates {
            if other_lock_held(&other.lock)? {
                return Err(Error::AlreadyRunning(store, other.lock.clone()));
            }
        }
        let socket = paths.socket.clone();
        if let Some(dir) = socket.parent().filter(|dir| *dir != store) {
            create_store(dir)?;
            check_private_dir(dir).map_err(|err| Error::Config(err.to_string()))?;
        }
        match std::fs::symlink_metadata(&socket) {
            Ok(meta) if meta.file_type().is_socket() => {
                // Its daemon is gone: we hold the lock.
                tracing::info!(socket = %socket.display(), "removing a stale socket");
                std::fs::remove_file(&socket)?;
            },
            Ok(_) => {
                return Err(Error::Config(format!(
                    "{} exists and is not a socket; remove it",
                    socket.display()
                )));
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => {},
            Err(err) => return Err(err.into()),
        }
        let mut server = config.server_config();
        server.store_dir = store;
        let state = AppState::build(server, DaemonSetup {
            socket: socket.clone(),
            log: paths.log,
            timing: config.timing.clone(),
            idle_exit: config.idle_exit,
            max_queued_per_tenant: config.max_queued_per_tenant,
            max_tenants_per_token: config.max_tenants_per_token,
            report_protocol: config.report_protocol,
            binary: config.binary.clone().or_else(|| BinaryIdentity::current().ok()),
        })?;
        let listener = PeerChecked {
            listener: bind_private(&socket)?,
            uid: current_uid(),
            forge: config.forge_peer_uid,
        };
        tracing::info!(
            socket = %socket.display(),
            pid = std::process::id(),
            version = %state.info().version,
            "daemon listening"
        );
        Ok(Self {
            state,
            listener,
            socket,
            lock,
        })
    }

    /// The socket clients connect to.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn state(&self) -> &AppState {
        &self.state
    }

    /// Serve until `shutdown` completes (a forced exit), a `shutdown`
    /// control or the idle exit; then finish the admitted requests, close
    /// the WebSockets, save and release the graphs, remove the socket and
    /// release the lock. When saving fails, the idle exit and an unforced
    /// `shutdown` keep serving and retry later.
    pub async fn run(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), Error> {
        let Self {
            state,
            listener,
            socket,
            lock,
        } = self;
        let mut exits = state.take_exits().expect("a daemon runs once");
        let (stop_serving, serving) = oneshot::channel::<()>();
        let router = daemon_router(state.clone());
        let mut server = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = serving.await;
                })
                .await
        });
        let reaper = tokio::spawn(reap(state.clone()));
        let autosave = state.spawn_autosave();
        let mut shutdown = std::pin::pin!(shutdown);
        let mut signalled = false;
        let mut served = None;
        let mut retry: Option<(Exit, Instant)> = None;
        let mut delay = tick(&state);
        let closed = loop {
            let retry_at = retry.map_or_else(Instant::now, |(_, at)| at);
            let exit = tokio::select! {
                _ = &mut shutdown, if !signalled => {
                    signalled = true;
                    forced_exit(&state).await
                },
                result = &mut server, if served.is_none() => {
                    tracing::error!("the listener stopped");
                    served = Some(result);
                    forced_exit(&state).await
                },
                Some(exit) = exits.recv() => exit,
                _ = tokio::time::sleep_until(retry_at), if retry.is_some() => {
                    let Some((exit, _)) = retry.take() else { continue };
                    let host = state.host().clone();
                    let begun = tokio::task::spawn_blocking(move || match exit {
                        Exit::Idle => host.begin_idle_exit(),
                        Exit::Shutdown { caller, force } => host.begin_shutdown(caller, force) == Ok(true),
                    })
                    .await
                    .unwrap_or(false);
                    if !begun {
                        tracing::info!(?exit, "exit not retried: the daemon is in use");
                        continue;
                    }
                    tracing::info!(?exit, "retrying the exit");
                    exit
                },
            };
            let force = exit.force() || state.take_forced();
            let failed = state.drain_and_unload().await;
            if failed.is_empty() {
                break Ok(());
            }
            let graphs: Vec<&str> = failed.iter().map(|(graph, _)| graph.as_str()).collect();
            let error = state.exit_failed(&failed);
            if force {
                tracing::error!(?graphs, kind = ?error.kind, "exiting without saving these graphs");
                break Err(Error::Shutdown(error));
            }
            tracing::error!(
                ?graphs,
                kind = ?error.kind,
                retry_in_ms = delay.as_millis() as u64,
                "saving failed: the graphs stay loaded and the daemon keeps running"
            );
            state.host().end_shutdown();
            retry = Some((exit, Instant::now() + delay));
            delay = (delay * 2).min(EXIT_RETRY_MAX);
        };
        let _ = stop_serving.send(());
        state.stop_listeners().await;
        let served = match served {
            Some(result) => result,
            None => match tokio::time::timeout(SERVER_STOP_WAIT, &mut server).await {
                Ok(result) => result,
                Err(_) => {
                    server.abort();
                    let _ = (&mut server).await;
                    Ok(Ok(()))
                },
            },
        };
        // Wait for the aborted tasks to drop their handles on the host:
        // while one lives, graphs that failed to save keep their locks. The
        // wait does not cover a `spawn_blocking` closure that is already
        // running: it keeps its handle until it returns.
        reaper.abort();
        autosave.abort();
        let _ = reaper.await;
        let _ = autosave.await;
        if let Err(err) = std::fs::remove_file(&socket) {
            tracing::warn!(%err, "cannot remove the socket");
        }
        let _ = FileExt::unlock(&lock);
        drop(lock);
        tracing::info!("daemon stopped");
        joined(served)?;
        closed
    }
}

/// Stop admitting requests for an exit without conditions (a signal, or
/// the listener failed).
async fn forced_exit(state: &AppState) -> Exit {
    tracing::info!("stopping");
    let host = state.host().clone();
    let _ = tokio::task::spawn_blocking(move || host.begin_shutdown(Caller::Anonymous, true)).await;
    Exit::Shutdown {
        caller: Caller::Anonymous,
        force: true,
    }
}

/// Run a store daemon until `shutdown` completes, a `shutdown` control or
/// its idle exit (the library entry point of every daemon host).
pub async fn run_daemon(
    config: DaemonConfig,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Error> {
    Daemon::bind(config).await?.run(shutdown).await
}

/// How often the timers run: a quarter of the shortest expiry, between
/// 10 ms and 1 s.
fn tick(state: &AppState) -> Duration {
    let timing = state.host().timing();
    [
        timing.lease_idle,
        timing.exclusive_idle,
        timing.graph_idle,
        state.idle_exit(),
    ]
    .into_iter()
    .min()
    .unwrap_or(DEFAULT_IDLE_EXIT)
    .div_f64(4.0)
    .clamp(Duration::from_millis(10), Duration::from_secs(1))
}

/// End expired tenants and leases, unload idle graphs, and start the exit
/// once the daemon was idle for `idle_exit`.
async fn reap(state: AppState) {
    let mut idle_since: Option<Instant> = None;
    loop {
        tokio::time::sleep(tick(&state)).await;
        let host = state.host().clone();
        let Ok((reaped, idle)) = tokio::task::spawn_blocking(move || {
            let reaped = host.reap();
            (reaped, host.is_idle())
        })
        .await
        else {
            continue;
        };
        if !reaped.tenants.is_empty() {
            tracing::info!(tenants = ?reaped.tenants, "tenants ended");
            state.forget_tenants(&reaped.tenants);
        }
        state.sweep_mcp_sessions().await;
        if !reaped.unloaded.is_empty() {
            tracing::info!(graphs = ?reaped.unloaded, "idle graphs unloaded");
        }
        for (graph, error) in &reaped.failed {
            tracing::warn!(%graph, kind = ?error.kind, "unloading an idle graph failed");
        }
        // A daemon with a public listener (`serve`) stays up until it is
        // closed; after `unlisten` the normal idle exit applies again.
        if !idle || state.has_listeners() {
            idle_since = None;
            continue;
        }
        let since = *idle_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= state.idle_exit() {
            idle_since = None;
            let host = state.host().clone();
            // Checked again with admissions stopped: a request may have come.
            if tokio::task::spawn_blocking(move || host.begin_idle_exit()).await.unwrap_or(false) {
                if state.has_listeners() {
                    // A listener opened meanwhile.
                    state.host().end_shutdown();
                    continue;
                }
                tracing::info!("idle: exiting");
                state.request_exit(Exit::Idle);
            }
        }
    }
}
