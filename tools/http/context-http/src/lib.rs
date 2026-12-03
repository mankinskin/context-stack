//! context-http — HTTP and WebSocket server of the context API.
//!
//! The server keeps graphs open in one [`context_api::host::Host`] (a
//! [`context_api::Session`] with tenants, leases and writer queues) and
//! executes the same [`context_api::Request`]s as the CLI:
//!
//! - `POST /v1/execute` — any request, body and reply are the stage-1
//!   envelope (`{id, command, ...}` → `{id, ok}` / `{id, error}`), or a
//!   control (`{id, control, ...}`);
//! - `GET /v1/ws` — WebSocket: pipelined requests, event subscriptions and
//!   tenant event channels;
//! - REST convenience routes under `/v1/graphs/...`, and the control
//!   routes `/v1/hello`, `/v1/leases`, `/v1/graphs/{g}/close`,
//!   `/v1/status`, `/v1/daemon/{shutdown,configure}`.
//!
//! [`serve`] is the entry point of the `context-http` binary and of
//! `context-cli serve` (via [`ServeArgs`]); [`run_daemon`] runs the store
//! daemon on its Unix socket (`context-http daemon run`, via
//! [`DaemonArgs`]).
//!
//! Plans: `context-api/agents/plans/20261126_PLAN_CONTEXT_TOOLS/03_SERVER.md`,
//! `context-api/agents/plans/20261201_PLAN_CONTEXT_DAEMON.md`.

mod args;
#[cfg(unix)]
mod daemon;
mod routes;
mod state;
mod ws;

use std::{
    future::Future,
    io::Write,
    net::SocketAddr,
    path::PathBuf,
    time::Duration,
};

use context_api::{
    ErrorResponse,
    SaveMode,
    SessionConfig,
};
use tokio::net::TcpListener;

#[cfg(unix)]
pub use self::daemon::{
    open_log,
    run_daemon,
    Daemon,
    DaemonArgs,
    DaemonConfig,
};
pub use self::{
    args::{
        SaveArg,
        ServeArgs,
    },
    routes::{
        daemon_router,
        router,
        status_for,
    },
    state::{
        AppState,
        Scope,
    },
};

/// Default listen address.
pub const DEFAULT_ADDR: &str = "127.0.0.1:7878";
/// Default request body limit (64 MiB).
pub const DEFAULT_MAX_BODY: usize = 64 * 1024 * 1024;
/// Default hard vertex cap of render/export.
pub const DEFAULT_RENDER_CAP: usize = 2000;
/// Capacity of the event broadcast channel.
pub const EVENT_CAPACITY: usize = 1024;
/// Interval of WebSocket keep-alive pings.
pub const DEFAULT_KEEPALIVE: Duration = Duration::from_secs(15);

/// Configuration of a server.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Directory of `<name>.ctx` graphs.
    pub store_dir: PathBuf,
    /// Listen address; port 0 binds an ephemeral port.
    pub addr: SocketAddr,
    /// Graphs opened at start.
    pub preload: Vec<String>,
    /// When mutating commands save (`Manual` with `save_interval` for
    /// periodic saving).
    pub save: SaveMode,
    /// Save dirty open graphs periodically.
    pub save_interval: Option<Duration>,
    /// Bearer token; required when `addr` is not loopback.
    pub token: Option<String>,
    /// `Input::File` paths are allowed below this directory.
    pub allow_fs: Option<PathBuf>,
    /// Request body limit in bytes (also the WebSocket message limit).
    pub max_body: usize,
    /// Hard vertex cap of render/export that `force` cannot lift.
    pub render_cap: Option<usize>,
    /// Allowed CORS origins (none: no CORS headers).
    pub cors_origins: Vec<String>,
    /// Frontend served for paths outside `/v1` (SPA fallback to
    /// `index.html`).
    pub static_dir: Option<PathBuf>,
    /// WebSocket ping interval; a peer silent for two intervals is dropped.
    pub keepalive: Duration,
}

impl ServerConfig {
    pub fn new(store_dir: impl Into<PathBuf>) -> Self {
        Self {
            store_dir: store_dir.into(),
            addr: DEFAULT_ADDR.parse().expect("valid default address"),
            preload: Vec::new(),
            save: SaveMode::OnWrite,
            save_interval: None,
            token: None,
            allow_fs: None,
            max_body: DEFAULT_MAX_BODY,
            render_cap: Some(DEFAULT_RENDER_CAP),
            cors_origins: Vec::new(),
            static_dir: None,
            keepalive: DEFAULT_KEEPALIVE,
        }
    }

    /// Refuse configurations that would expose graphs without a token.
    pub fn validate(&self) -> Result<(), Error> {
        if !self.addr.ip().is_loopback() && self.token.is_none() {
            return Err(Error::Config(format!(
                "refusing to listen on non-loopback address {} without a token; pass --token or set CONTEXT_TOKEN",
                self.addr
            )));
        }
        if self.token.as_deref() == Some("") {
            return Err(Error::Config("the token must not be empty".into()));
        }
        if self.keepalive.is_zero() {
            return Err(Error::Config("the keep-alive interval must be positive".into()));
        }
        if self
            .save_interval
            .is_some_and(|interval| interval.is_zero())
        {
            return Err(Error::Config(
                "the save interval must be positive".into(),
            ));
        }
        for origin in &self.cors_origins {
            axum::http::HeaderValue::from_str(origin).map_err(|_| {
                Error::Config(format!("invalid CORS origin '{origin}'"))
            })?;
        }
        Ok(())
    }

    /// The session configuration of the server: graphs stay open.
    pub fn session_config(&self) -> SessionConfig {
        let mut config = SessionConfig::new(&self.store_dir);
        config.keep_open = true;
        config.save = self.save;
        config.allow_fs = self.allow_fs.clone();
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

/// A bound server, not yet serving.
pub struct Server {
    listener: TcpListener,
    state: AppState,
}

impl Server {
    /// Validate the configuration, bind the address and preload graphs.
    pub async fn bind(config: ServerConfig) -> Result<Self, Error> {
        let state = AppState::new(config)?;
        let listener = TcpListener::bind(state.config().addr).await?;
        if let Err(err) = state.preload().await {
            let _ = state.shutdown().await;
            return Err(err);
        }
        Ok(Self { listener, state })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("bound listener has an address")
    }

    /// `http://ADDR` of the bound listener.
    pub fn url(&self) -> String {
        format!("http://{}", self.local_addr())
    }

    pub fn state(&self) -> &AppState {
        &self.state
    }

    /// Serve until `shutdown` completes, then save dirty graphs and release
    /// them.
    pub async fn run(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), Error> {
        let Self { listener, state } = self;
        let autosave = state.spawn_autosave();
        let (stop_serving, serving) = tokio::sync::oneshot::channel::<()>();
        let app = router(state.clone());
        let mut server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = serving.await;
                })
                .await
        });
        let served = tokio::select! {
            _ = shutdown => None,
            result = &mut server => Some(result),
        };
        let closed = state.shutdown().await;
        let _ = stop_serving.send(());
        let served = match served {
            Some(result) => result,
            None => server.await,
        };
        if let Some(task) = autosave {
            task.abort();
        }
        joined(served)?;
        closed
    }
}

/// Run a server: bind, print `{"listening":"http://ADDR","pid":PID}` on
/// stdout, serve until `shutdown`, save and release all graphs.
pub async fn serve(
    config: ServerConfig,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Error> {
    let server = Server::bind(config).await?;
    let line = serde_json::json!({
        "listening": server.url(),
        "pid": std::process::id(),
    });
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{line}")?;
    stdout.flush()?;
    drop(stdout);
    tracing::info!(url = %server.url(), "listening");
    server.run(shutdown).await
}
