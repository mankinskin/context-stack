//! Shared server state: the [`Host`] (session, tenants, leases and writer
//! queues), the daemon-wide event channel, and the runtime settings of a
//! store daemon.

mod access;
mod control;
mod execute;
mod lifecycle;
mod listeners;
mod settings;
mod tenants;

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{
            AtomicBool,
            AtomicU32,
        },
        Arc,
        Mutex,
        OnceLock,
        Weak,
    },
    time::Duration,
};

use context_api::{
    daemon::BinaryIdentity,
    util::time::unix_ms,
    DaemonInfo,
    DaemonSave,
    ErrorResponse,
    Event,
    PROTOCOL_VERSION,
};
use context_daemon::{
    Caller,
    Host,
    HostConfig,
    HostTiming,
    Graphs,
    TenantId,
};
use tokio::{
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

pub use self::access::{
    Access,
    Scope,
};
pub(crate) use self::tenants::Identity;
use crate::{
    args::SaveArg,
    mcp::Mcp,
    tokens::{
        Grant,
        Tokens,
    },
    Error,
    ServerConfig,
    EVENT_CAPACITY,
};

/// The period of `save: interval` when none is given.
const DEFAULT_SAVE_INTERVAL: Duration = Duration::from_secs(30);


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
    /// `Event::Trace` of live request traces.
    traces: broadcast::Sender<Event>,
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
        // Trace records come in bursts: their own channel, so that they lag
        // only the trace subscribers.
        let (traces, _) = broadcast::channel(host_config.trace_queue.max(1));
        let trace_sender = traces.clone();
        host_config.trace_events = Some(Arc::new(move |event: &Event| {
            let _ = trace_sender.send(event.clone());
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
        let host = Host::new(config.graphs_config(), host_config);
        let (closing, _) = watch::channel(0);
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                host,
                info,
                binary: setup.binary,
                events,
                traces,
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

    pub fn graphs(&self) -> &Graphs {
        self.inner.host.graphs()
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

    /// Receive the live `Event::Trace` records (and the `Lagged` of the
    /// host's trace queue).
    pub(crate) fn subscribe_traces(&self) -> broadcast::Receiver<Event> {
        self.inner.traces.subscribe()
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
}
