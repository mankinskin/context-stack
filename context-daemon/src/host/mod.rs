//! Tenants, leases and writer queues of a store daemon over one [`Graphs`].
//!
//! A [`Host`] is what the daemon drives: it registers tenants (`hello`),
//! tracks their event channels and lifetime, keeps a lease table per graph
//! (shared or exclusive, implicit or pinned), queues writers, closes and
//! unloads graphs, and reports waits with estimates. The transport only
//! maps credentials to a [`Caller`] and forwards requests and events.
//!
//! **Terms.** A *tenant session* is a client's state in the daemon; a
//! *loaded graph* is the daemon's one in-memory copy of a graph;
//! *graph access* is the per-graph synchronization. One loaded graph
//! is shared by all tenant sessions; the daemon synchronizes their access.
//!
//! **Locking.** All coordination state (tenants, leases, queues, running
//! requests) lives in one mutex, `Inner::state`, with one condition
//! variable, `Inner::changed`. The mutex is held only for bookkeeping:
//! never across a graph operation (load, query, read, save, unload), never
//! while an event sink runs, and never while calling the [`Graphs`]. A
//! request is first *admitted* under the mutex (a query joins `running`; a
//! write takes a ticket in the graph's FIFO `queue` and becomes the
//! graph's `writer` when granted), then runs without it, then is removed
//! again under the mutex, which wakes all waiters. Queries therefore never
//! wait for a running read (the graph registry's own locks let them run
//! concurrently), and writes run one at a time per graph.
//!
//! Progress signals update only their request's tracker. Host estimates
//! may take that request lock while holding the host mutex, never the
//! reverse. Each admitted request uses a snapshot of the cost models.
//!
//! A waiter re-evaluates its condition under the mutex right before it
//! sleeps on the condition variable; admission state changes notify all
//! waiters. Sleeps are bounded by [`HostTiming::poll`] so estimates,
//! expiries, deadlines and an injected clock are noticed. Exclusive
//! operations (`close`, `delete`, overwrites) and
//! lease upgrades go through the same queue: once such a ticket is first
//! and no write runs, it *drains* (new requests of others wait, or get
//! `Closed` for a close) until the running requests finish, and it is
//! granted in the same critical section that checks that nothing runs, so
//! no request can start between the exclusive grant and the operation.
//!
//! **Shutdown.** Every request enters the host as a *call* (recorded under
//! the mutex). [`Host::begin_shutdown`] and [`Host::begin_idle_exit`] check
//! the leases and calls of other tenants (or that nothing is loaded) and
//! set `draining` in one critical section, so no lease or request slips in
//! between; from then on new calls get `DaemonUnavailable`, while admitted
//! ones, running or queued, finish ([`Host::wait_drained`]). Then
//! [`Host::unload_all`] saves and unloads; a graph that fails to save stays
//! loaded, and [`Host::end_shutdown`] admits requests again.
//!
//! Request observers ([`ExecOptions::on_event`]) are trusted synchronous
//! adapters: they must not block or call back into the host. Tenant channels
//! and the subscriber sink use bounded queues; lagging consumers lose events
//! rather than blocking a request. Debug builds reject reentrant sink calls.

mod access;
mod admission;
mod backend;
mod clock;
mod delivery;
mod execute;
mod guards;
mod leases;
mod lifecycle;
mod live_trace;
mod list;
mod pending;
mod progress;
mod read_progress;
mod request;
mod request_trace;
mod state;
mod status;
mod sessions;
mod timer;
mod work_context;
#[cfg(test)]
mod tests;
mod wait;

pub use self::{
    backend::HostBackend,
    delivery::RequestObserver,
    live_trace::TraceWatch,
    clock::{
        Clock,
        HostTiming,
        SystemClock,
    },
};

use std::{
    collections::HashMap,
    sync::{
        Arc,
        Condvar,
        Mutex,
        atomic::{
            AtomicU64,
            AtomicUsize,
            Ordering,
        },
    },
    time::Duration,
};

use context_telemetry::fields;
use tracing::Span;

use self::{
    delivery::{
        Delivery,
        Observer,
    },
    state::State,
};
use context_api::{
    ObserveToken,
    PROTOCOL_VERSION,
    control::{
        DaemonInfo,
        Secret,
    },
    error::ErrorResponse,
};

#[cfg(all(test, feature = "ts-gen"))]
pub(crate) use delivery::{
    GraphBusy,
    LegacyEvent,
    RequestProgressEvent,
};
pub(crate) use delivery::{
    FileWait,
    GraphChanged,
    GraphSaved,
};
#[cfg(test)]
pub(crate) use delivery::file_wait;

use crate::graphs::{
    Graphs,
    GraphsConfig,
};

/// Settings of a [`Host`].
#[derive(Clone)]
pub struct HostConfig {
    pub timing: HostTiming,
    /// Returned by `hello`.
    pub daemon: DaemonInfo,
    /// Requests one tenant may have waiting in writer queues; the next one
    /// gets `Busy`.
    pub max_queued_per_tenant: usize,
    /// Maximum number of open event channels (and their workers) per tenant.
    pub max_event_channels_per_tenant: usize,
    /// Receives public graph and legacy events through a bounded channel.
    pub events: Option<Observer>,
    /// Receives `Event::Trace` (and the `Lagged` of its queue), apart from
    /// `events`; without it nothing is traced live.
    pub trace_events: Option<Observer>,
    /// `Event::Trace` records queued per host for `trace_events` before they
    /// count as lagged (records come in bursts of thousands per read).
    pub trace_queue: usize,
    /// Request-trace setting; `None` follows the process's
    /// (`context_telemetry::capture`, changed by `configure`).
    pub capture: Option<context_telemetry::CaptureConfig>,
}

impl HostConfig {
    pub fn new(daemon: DaemonInfo) -> Self {
        Self {
            timing: HostTiming::default(),
            daemon,
            max_queued_per_tenant: 4,
            max_event_channels_per_tenant: 16,
            events: None,
            trace_events: None,
            trace_queue: 8192,
            capture: None,
        }
    }

    /// The settings of a host started now in this process with this
    /// protocol (tests that run the tools on a host without a daemon
    /// process).
    pub fn this_process() -> Self {
        Self::new(DaemonInfo {
            version: env!("CARGO_PKG_VERSION").into(),
            protocol: PROTOCOL_VERSION,
            pid: std::process::id(),
            started_at: context_api::util::time::unix_ms(),
            binary_replaced: false,
        })
    }
}

/// A registered tenant (opaque; obtained from [`Host::hello`] or
/// [`Host::authenticate`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TenantId(u64);

/// An open event channel of a tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChannelId(u64);

/// Who sends a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// No tenant secret: an implicit shared lease for the request only.
    Anonymous,
    Tenant(TenantId),
}

impl Caller {
    fn tenant(self) -> Option<TenantId> {
        match self {
            Caller::Anonymous => None,
            Caller::Tenant(tenant) => Some(tenant),
        }
    }
}

/// Options of one request.
#[derive(Clone, Default)]
pub struct ExecOptions {
    /// Wait up to this long for locks held by others instead of failing
    /// with `Busy` (a writer queues without it as long as needed, but gets
    /// `Busy` at once while another tenant holds an exclusive lease).
    pub wait_ms: Option<u64>,
    /// Receives this request's events (read progress, `wait`, `wait_end`);
    /// without it they go to the tenant's open event channels. May run on
    /// the request or timer thread: it must not block or call back into the host
    /// (see the module docs).
    pub on_event: Option<Observer>,
    /// Names this request's `progress` stream: when a subscriber holds a
    /// [`Host::observe_request`] for the token, the request's `progress`
    /// events go to it (and not to the tenant's channels).
    pub observe: Option<ObserveToken>,
}

impl ExecOptions {
    fn with_wait(
        &self,
        wait_ms: Option<u64>,
    ) -> Self {
        Self {
            wait_ms: wait_ms.or(self.wait_ms),
            on_event: self.on_event.clone(),
            observe: self.observe.clone(),
        }
    }
}

/// Result of [`Host::hello`].
#[derive(Debug, Clone)]
pub struct Registration {
    pub tenant: TenantId,
    pub secret: Secret,
    pub public_id: String,
}

/// What [`Host::reap`] ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reaped {
    /// Public ids of ended tenants.
    pub tenants: Vec<String>,
    /// Names of unloaded graphs.
    pub unloaded: Vec<String>,
    /// Graphs that stay loaded because saving them failed.
    pub failed: Vec<(String, ErrorResponse)>,
}

/// Distinguishes the `host` spans of hosts in one process.
static NEXT_HOST: AtomicU64 = AtomicU64::new(1);
static NEXT_TENANT: AtomicU64 = AtomicU64::new(1);

struct Inner {
    /// The root of the host's request and background signals.
    span: Span,
    id: u64,
    graphs: Graphs,
    clock: Arc<dyn Clock>,
    daemon: DaemonInfo,
    max_queued: usize,
    max_event_channels: usize,
    delivery: Arc<Delivery>,
    capture: Option<context_telemetry::CaptureConfig>,
    /// Live consumers of `Event::Trace` (see [`Host::watch_traces`]).
    trace_watchers: Arc<AtomicUsize>,
    next_trace: AtomicU64,
    state: Mutex<State>,
    me: std::sync::Weak<Inner>,
    changed: Condvar,
}

/// The tenants, leases and queues of a store daemon over its [`Graphs`].
/// Cheap to clone; all clones share the state.
#[derive(Clone)]
pub struct Host {
    _timer: Arc<timer::Timer>,
    inner: Arc<Inner>,
}

impl Host {
    /// A host over a new session of `config`: graphs stay loaded and
    /// exclusively file-locked until closed or idle (`keep_open`, no lease
    /// mode).
    ///
    /// Panics unless the tracing dispatcher has a `context_telemetry::SinkLayer`:
    /// request progress is a sink on the request span.
    pub fn new(
        config: GraphsConfig,
        host: HostConfig,
    ) -> Self {
        Self::with_clock(config, host, Arc::new(SystemClock))
    }

    pub fn with_clock(
        mut config: GraphsConfig,
        host: HostConfig,
        clock: Arc<dyn Clock>,
    ) -> Self {
        #[cfg(test)]
        context_telemetry::test::init();
        assert!(
            context_telemetry::sinks_available(),
            "a Host needs a tracing dispatcher with a context_telemetry::SinkLayer (see context_telemetry::test::init)"
        );
        config.keep_open = true;
        config.lease = false;
        let id = NEXT_HOST.fetch_add(1, Ordering::Relaxed);
        let span = tracing::info_span!(parent: None, "host", { fields::HOST } = id);
        let interval = host.timing.progress;
        let inner = Arc::new_cyclic(|weak| Inner {
            span,
            id,
            graphs: Graphs::new(config),
            clock,
            daemon: host.daemon,
            max_queued: host.max_queued_per_tenant,
            max_event_channels: host.max_event_channels_per_tenant,
            delivery: Arc::new(Delivery::new(weak.clone(), host.events, host.trace_events, host.trace_queue)),
            capture: host.capture,
            trace_watchers: Arc::default(),
            next_trace: AtomicU64::new(1),
            state: Mutex::new(State {
                timing: host.timing,
                next_id: 0,
                sessions: HashMap::new(),
                secrets: HashMap::new(),
                access: HashMap::new(),
                models: HashMap::new(),
                draining: false,
                calls: HashMap::new(),
                blocked: HashMap::new(),
            }),
            me: weak.clone(),
            changed: Condvar::new(),
        });
        context_telemetry::attach(&inner.span, delivery::INTEREST, inner.delivery.clone())
            .expect("a Host needs an enabled span with SinkLayer");
        let timer = Arc::new(timer::Timer::start(&inner, interval));
        Self { _timer: timer, inner }
    }

    /// The `host` span. A thread or task the daemon runs for the host
    /// (reaper, autosave) runs inside it, e.g. through
    /// `context_telemetry::spawn_in`.
    pub fn span(&self) -> &Span {
        &self.inner.span
    }

    pub fn graphs(&self) -> &Graphs {
        &self.inner.graphs
    }

    /// Declare a consumer of `Event::Trace` (sent to [`HostConfig::trace_events`]):
    /// requests that start while the guard is held are traced live, in the
    /// form of their trace file. The consumer must have checked that its
    /// subscriber may read traces; records go to the host's subscribers, not
    /// to tenant channels.
    pub fn watch_traces(&self) -> TraceWatch {
        self.inner.trace_watch()
    }

    pub fn timing(&self) -> HostTiming {
        self.inner.lock().timing.clone()
    }

    /// Change `graph-idle` at runtime (`configure`).
    pub fn set_graph_idle(
        &self,
        graph_idle: Duration,
    ) {
        self.inner.lock().timing.graph_idle = graph_idle;
        self.inner.changed.notify_all();
    }
}
