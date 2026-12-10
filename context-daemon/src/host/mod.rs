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
//! **Event sinks** (`ExecOptions::on_event`, channel sinks of
//! [`Host::open_channel`], `HostConfig::events`) run synchronously on the
//! thread of a request, for example in the middle of a read. They must not
//! block and must not call back into the [`Host`]: a sink that, say, closes
//! the graph it gets events of would wait for the very request that runs
//! it. A transport hands events to its own queue and sends them from
//! another task. Debug builds assert that no host call comes from a sink.

mod access;
mod admission;
mod backend;
mod clock;
mod execute;
mod guards;
mod leases;
mod lifecycle;
mod list;
mod pending;
mod progress;
mod read_progress;
mod request;
mod state;
mod status;
mod sessions;
mod work_context;
#[cfg(test)]
mod tests;
mod wait;

pub use self::{
    backend::HostBackend,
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
            Ordering,
        },
    },
    time::Duration,
};

use context_telemetry::fields;
use tracing::Span;

use self::{
    state::State,
    wait::emit,
};
use context_api::{
    PROTOCOL_VERSION,
    control::{
        DaemonInfo,
        Secret,
    },
    error::ErrorResponse,
    event::{
        Event,
        EventSink,
    },
};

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
    /// Receives every session event and every `graph_busy` (subscribers
    /// that are not tenants). Must not block or call back into the host
    /// (see the module docs).
    pub events: Option<EventSink>,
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
            events: None,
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
    /// without it they go to the tenant's open event channels. Runs on the
    /// request's thread: it must not block or call back into the host
    /// (see the module docs).
    pub on_event: Option<EventSink>,
}

impl ExecOptions {
    fn with_wait(
        &self,
        wait_ms: Option<u64>,
    ) -> Self {
        Self {
            wait_ms: wait_ms.or(self.wait_ms),
            on_event: self.on_event.clone(),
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

struct Inner {
    /// The `host` span: the scope of the host's own signals (request spans
    /// keep the caller's span as parent and follow from this one).
    span: Span,
    id: u64,
    graphs: Graphs,
    clock: Arc<dyn Clock>,
    daemon: DaemonInfo,
    max_queued: usize,
    events: Option<EventSink>,
    capture: Option<context_telemetry::CaptureConfig>,
    state: Mutex<State>,
    me: std::sync::Weak<Inner>,
    changed: Condvar,
}

/// The tenants, leases and queues of a store daemon over its [`Graphs`].
/// Cheap to clone; all clones share the state.
#[derive(Clone)]
pub struct Host {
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
        let span = tracing::info_span!("host", { fields::HOST } = id);
        let inner = Arc::new_cyclic(|weak: &std::sync::Weak<Inner>| {
            let mut graphs = Graphs::new(config);
            let external = host.events.clone();
            let me = weak.clone();
            let weak = weak.clone();
            graphs.set_event_sink(Arc::new(move |event: &Event| {
                if let Some(sink) = &external {
                    emit(sink, event);
                }
                if matches!(event, Event::GraphChanged { .. } | Event::Saved { .. })
                    && let Some(inner) = weak.upgrade()
                {
                    inner.broadcast(event, None);
                }
            }));
            Inner {
                span,
                id,
                graphs,
                clock,
                daemon: host.daemon,
                max_queued: host.max_queued_per_tenant,
                events: host.events.clone(),
                capture: host.capture,
                state: Mutex::new(State {
                    timing: host.timing,
                    next_id: 0,
                    sessions: HashMap::new(),
                    secrets: HashMap::new(),
                    access: HashMap::new(),
                    models: HashMap::new(),
                    draining: false,
                    calls: HashMap::new(),
                }),
                me,
                changed: Condvar::new(),
            }
        });
        Self { inner }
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
