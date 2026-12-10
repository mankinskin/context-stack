//! context-http — HTTP and WebSocket server of the context API.
//!
//! The server is the **store daemon**: one process per store directory
//! keeps graphs open in one [`context_daemon::Host`] (a
//! [`context_daemon::Graphs`] with tenants, leases and writer queues) and
//! executes the same [`context_api::Request`]s as the CLI:
//!
//! - `POST /v1/execute` — any request, body and reply are the stage-1
//!   envelope (`{id, command, ...}` → `{id, ok}` / `{id, error}`), or a
//!   control (`{id, control, ...}`);
//! - `GET /v1/ws` — WebSocket: pipelined requests, event subscriptions and
//!   tenant event channels;
//! - REST convenience routes under `/v1/graphs/...`, and the control
//!   routes `/v1/hello`, `/v1/leases`, `/v1/graphs/{g}/close`,
//!   `/v1/status`, `/v1/daemon/{shutdown,configure,listen,unlisten,tokens}`.
//!
//! The same routes serve two kinds of listeners: the store's Unix socket
//! (admin scope, same user) and public TCP listeners (client scope: every
//! request carries a per-client token, see [`Scope`]).
//!
//! [`serve`] is the entry point of `context-http serve` (also the
//! binary's default, via [`ServeArgs`]): it runs the daemon in the
//! foreground with a public listener and never exits when idle, or, when a
//! daemon already runs on the store, attaches to it ([`admin`]) and asks it
//! to listen. [`run_daemon`] runs the daemon without a public listener
//! (`context-http daemon run`, via [`DaemonArgs`]).
//!
//! Plans: `context-api/agents/plans/20261126_PLAN_CONTEXT_TOOLS/03_SERVER.md`,
//! `context-api/agents/plans/20261201_PLAN_CONTEXT_DAEMON.md`.

#[cfg(unix)]
pub mod admin;
mod args;
#[cfg(unix)]
mod attach;
#[cfg(unix)]
mod daemon;
mod mcp;
mod routes;
mod shutdown;
mod state;
mod tokens;
mod ws;

use std::{
    future::Future,
    io::Write,
    net::SocketAddr,
    path::PathBuf,
    time::Duration,
};

use context_api::ErrorResponse;
use context_daemon::{
    SaveMode,
    GraphsConfig,
};

#[cfg(unix)]
pub use self::daemon::{
    daemon_locations,
    daemon_running,
    open_log,
    open_log_with,
    run_daemon,
    Daemon,
    DaemonArgs,
    DaemonConfig,
    DEFAULT_MAX_TENANTS_PER_TOKEN,
};
pub use self::{
    args::{
        SaveArg,
        ServeArgs,
    },
    routes::{
        daemon_router,
        status_for,
    },
    shutdown::shutdown_signal,
    state::{
        Access,
        AppState,
        Scope,
    },
};

/// Default listen address.
pub const DEFAULT_ADDR: &str = "127.0.0.1:7878";
/// Default request body limit (64 MiB).
pub const DEFAULT_MAX_BODY: usize = 64 * 1024 * 1024;
/// Default limit of all inputs of one framed read together (1 GiB).
pub const DEFAULT_MAX_READ_TOTAL: usize = 1 << 30;
/// Default hard vertex cap of render/export.
pub const DEFAULT_RENDER_CAP: usize = 2000;
/// Capacity of the event broadcast channel.
pub const EVENT_CAPACITY: usize = 1024;
/// Interval of WebSocket keep-alive pings.
pub const DEFAULT_KEEPALIVE: Duration = Duration::from_secs(15);
/// Name of the token that `serve --token` (or a generated one) creates.
pub const DEFAULT_TOKEN: &str = "default";

/// Configuration of `serve`: the daemon and its public listener.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Directory of `<name>.ctx` graphs.
    pub store_dir: PathBuf,
    /// Address of the public listener; port 0 binds an ephemeral port.
    pub addr: SocketAddr,
    /// Graphs opened at start.
    pub preload: Vec<String>,
    /// The save policy to set; absent: `on-read` for a new daemon, and a
    /// running daemon keeps its own.
    pub save: Option<SaveArg>,
    /// Value of the token `default` (absent: one is generated).
    pub token: Option<String>,
    /// Request body limit in bytes (also the WebSocket message limit).
    pub max_body: usize,
    /// Limit of all inputs of one framed read together, in bytes.
    pub max_read_total: usize,
    /// Hard vertex cap of render/export that `force` cannot lift.
    pub render_cap: Option<usize>,
    /// Live tenants one token may have; absent: 64 for a new daemon, and a
    /// running daemon keeps its own.
    pub max_tenants_per_token: Option<u32>,
    /// Allowed CORS origins of the public listener (none: no CORS
    /// headers).
    pub cors_origins: Vec<String>,
    /// Frontend served for paths outside `/v1` (SPA fallback to
    /// `index.html`).
    pub static_dir: Option<PathBuf>,
    /// WebSocket ping interval; a peer silent for two intervals is dropped.
    pub keepalive: Duration,
    /// Test hook: the runtime directory and the base of the fallback
    /// directory of the daemon's files instead of `$XDG_RUNTIME_DIR` and
    /// `/tmp`.
    #[doc(hidden)]
    pub socket_dirs: Option<(Option<PathBuf>, PathBuf)>,
}

impl ServerConfig {
    pub fn new(store_dir: impl Into<PathBuf>) -> Self {
        Self {
            store_dir: store_dir.into(),
            addr: DEFAULT_ADDR.parse().expect("valid default address"),
            preload: Vec::new(),
            save: None,
            token: None,
            max_body: DEFAULT_MAX_BODY,
            max_read_total: DEFAULT_MAX_READ_TOTAL,
            render_cap: Some(DEFAULT_RENDER_CAP),
            max_tenants_per_token: None,
            cors_origins: Vec::new(),
            static_dir: None,
            keepalive: DEFAULT_KEEPALIVE,
            socket_dirs: None,
        }
    }

    /// Refuse configurations that cannot work.
    pub fn validate(&self) -> Result<(), Error> {
        if self.token.as_deref() == Some("") {
            return Err(Error::Config("the token must not be empty".into()));
        }
        if self.keepalive.is_zero() {
            return Err(Error::Config("the keep-alive interval must be positive".into()));
        }
        for origin in &self.cors_origins {
            axum::http::HeaderValue::from_str(origin).map_err(|_| {
                Error::Config(format!("invalid CORS origin '{origin}'"))
            })?;
        }
        Ok(())
    }

    /// The session configuration of the daemon: graphs stay open, and
    /// there is no `allow_fs` (clients send text).
    pub fn graphs_config(&self) -> GraphsConfig {
        let mut config = GraphsConfig::new(&self.store_dir);
        config.keep_open = true;
        config.save = match self.save {
            None | Some(SaveArg::OnRead) => SaveMode::OnWrite,
            Some(SaveArg::Interval(_) | SaveArg::Manual) => SaveMode::Manual,
        };
        config.render_cap = self.render_cap;
        config
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self::new(".context-engine")
    }
}

/// Errors of starting or stopping a server.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid configuration: {0}")]
    Config(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("cannot open graph '{graph}': {error}")]
    Preload { graph: String, error: ErrorResponse },
    #[error("saving graphs on shutdown failed: {0}")]
    Shutdown(ErrorResponse),
    #[error("a daemon already runs for store {0} (it holds {1})")]
    AlreadyRunning(PathBuf, PathBuf),
    #[error("{0}")]
    Daemon(ErrorResponse),
}

/// The result of a server task.
pub(crate) fn joined(result: Result<std::io::Result<()>, tokio::task::JoinError>) -> Result<(), Error> {
    result.map_err(|err| std::io::Error::other(err.to_string()))??;
    Ok(())
}

/// The first line `serve` prints: where it listens, which process serves
/// it, and the token `default` when it was generated (shown only here).
pub(crate) fn announce(
    url: &str,
    pid: u32,
    generated_token: Option<&str>,
) -> std::io::Result<()> {
    let mut line = serde_json::json!({
        "listening": url,
        "pid": pid,
    });
    if let Some(token) = generated_token {
        line["token"] = token.into();
    }
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{line}")?;
    stdout.flush()
}

/// A foreground daemon with its public listener, bound but not yet
/// serving: the store daemon (lock, socket, host) plus the TCP listener of
/// `serve` and the token `default`.
#[cfg(unix)]
pub struct Serving {
    daemon: Daemon,
    addr: SocketAddr,
    token: String,
    generated: bool,
}

#[cfg(unix)]
impl Serving {
    /// Start the daemon of the store, open the public listener, issue the
    /// token `default` and preload graphs. `Error::AlreadyRunning` if a
    /// daemon runs on the store (see [`serve`], which attaches then).
    pub async fn bind(config: ServerConfig) -> Result<Self, Error> {
        config.validate()?;
        let daemon = Daemon::bind(DaemonConfig::from_server(&config)).await?;
        match Self::open(&daemon, &config).await {
            Ok((addr, token, generated)) => Ok(Self {
                daemon,
                addr,
                token,
                generated,
            }),
            Err(err) => {
                let _ = daemon.run(async {}).await;
                Err(err)
            },
        }
    }

    async fn open(
        daemon: &Daemon,
        config: &ServerConfig,
    ) -> Result<(SocketAddr, String, bool), Error> {
        let state = daemon.state();
        let addr = state
            .listen(&config.addr.to_string(), config.cors_origins.clone())
            .await
            .map_err(Error::Daemon)?;
        let (token, generated) = match &config.token {
            Some(token) => (token.clone(), false),
            None => (tokens::generate(), true),
        };
        let issued = state
            .control(
                context_daemon::Caller::Anonymous,
                &Access::admin(),
                context_api::ControlRequest::new(attach::default_token(&token)),
            )
            .await;
        if let context_api::ControlOutcome::Error(error) = issued.outcome {
            return Err(Error::Daemon(error));
        }
        state.preload(&config.preload).await?;
        Ok((addr, token, generated))
    }

    /// The address of the public listener.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://ADDR` of the public listener.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The value of the token `default`.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The socket of the daemon.
    pub fn socket(&self) -> &std::path::Path {
        self.daemon.socket()
    }

    pub fn state(&self) -> &AppState {
        self.daemon.state()
    }

    /// Serve until `shutdown` completes, then save dirty graphs and
    /// release them.
    pub async fn run(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), Error> {
        self.daemon.run(shutdown).await
    }
}

/// Run `serve`: the store's daemon in the foreground with a public
/// listener, or, if a daemon already runs on the store, attached to it
/// (no second process). Prints `{"listening":"http://ADDR","pid":PID}`
/// (and `"token"` when the token `default` was generated) on stdout once
/// listening; runs until `shutdown`, then saves and releases the graphs
/// (attached: closes its listener and token).
#[cfg(unix)]
pub async fn serve(
    config: ServerConfig,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Error> {
    match Serving::bind(config.clone()).await {
        Ok(serving) => {
            let generated = serving.generated.then_some(serving.token.as_str());
            announce(&serving.url(), std::process::id(), generated)?;
            tracing::info!(url = %serving.url(), "listening");
            serving.run(shutdown).await
        },
        Err(Error::AlreadyRunning(..)) => attach::attach(config, shutdown).await,
        Err(err) => Err(err),
    }
}

/// `serve` needs the store daemon, which needs Unix sockets.
#[cfg(not(unix))]
pub async fn serve(
    _config: ServerConfig,
    _shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Error> {
    Err(Error::Config("serve needs a Unix platform (the store daemon uses a Unix socket)".into()))
}
