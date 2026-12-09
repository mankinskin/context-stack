//! Blocking client of a context server or store daemon (feature `client`).
//!
//! - [`RemoteBackend`]: a [`Backend`](crate::Backend) that sends every
//!   [`Request`](crate::Request) to
//!   `POST /v1/execute` (ureq, no async runtime), plus one request with a
//!   framed body to `POST /v1/graphs/{g}/read` for large reads, and the daemon's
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
//! Transport failures become [`Response`](crate::Response)s with
//! [`ErrorKind::Io`](crate::ErrorKind::Io) naming the
//! server URL (or socket), so callers handle remote and local errors alike.

mod auth;
mod backend;
mod events;
mod reply;
mod requests;
#[cfg(test)]
pub(crate) mod tests;
mod transport;
#[cfg(unix)]
pub mod unix;
mod watch;

pub use self::{
    events::EventStream,
    watch::EventWatcher,
};

use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        Mutex,
    },
    time::Duration,
};
#[cfg(unix)]
use std::path::{
    Path,
    PathBuf,
};

use serde::Deserialize;

use self::{
    auth::TenantCredential,
    transport::{
        Endpoint,
        build_agent,
    },
};
use crate::{
    DaemonInfo,
    util::sync::lock,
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
    pub protocol: Option<u32>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub started_at: Option<u64>,
    #[serde(default)]
    pub binary_replaced: bool,
    #[serde(default)]
    pub graphs_open: Vec<String>,
}

impl Health {
    /// The identity of the daemon that answered (protocol `0` when it
    /// reports none).
    pub fn daemon(&self) -> DaemonInfo {
        DaemonInfo {
            version: self.version.clone(),
            protocol: self.protocol.unwrap_or(0),
            pid: self.pid.unwrap_or(0),
            started_at: self.started_at.unwrap_or(0),
            binary_replaced: self.binary_replaced,
        }
    }
}

/// A [`Backend`](crate::Backend) executing requests on a context server over HTTP, or on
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
    tenant: Arc<TenantCredential>,
    /// The daemon's identity, for version hints.
    peer: Option<DaemonInfo>,
    notes: Arc<Mutex<Vec<String>>>,
    /// Graphs this client holds pinned leases on, as far as it knows (a
    /// lease that expired on the daemon stays listed).
    pinned: Arc<Mutex<BTreeSet<String>>>,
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
            tenant: Arc::new(TenantCredential::default()),
            peer: None,
            notes: Arc::new(Mutex::new(Vec::new())),
            pinned: Arc::default(),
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
}
