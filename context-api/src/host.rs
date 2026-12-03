//! Tenants, leases and writer queues of a store daemon over one [`Session`].
//!
//! A [`Host`] is what the daemon drives: it registers tenants (`hello`),
//! tracks their event channels and lifetime, keeps a lease table per graph
//! (shared or exclusive, implicit or pinned), queues writers, closes and
//! unloads graphs, and reports waits with estimates. The transport only
//! maps credentials to a [`Caller`] and forwards requests and events.
//!
//! **Locking.** All coordination state (tenants, leases, queues, running
//! requests) lives in one mutex, `Inner::state`, with one condition
//! variable, `Inner::changed`. The mutex is held only for bookkeeping:
//! never across a graph operation (load, query, read, save, unload), never
//! while an event sink runs, and never while calling the [`Session`]. A
//! request is first *admitted* under the mutex (a query joins `running`; a
//! write takes a ticket in the graph's FIFO `queue` and becomes the
//! graph's `writer` when granted), then runs without it, then is removed
//! again under the mutex, which wakes all waiters. Queries therefore never
//! wait for a running read (the session's own locks let them run
//! concurrently), and writes run one at a time per graph.
//!
//! A waiter re-evaluates its condition under the mutex right before it
//! sleeps on the condition variable, and every state change notifies all
//! waiters, so no wakeup is lost; sleeps are also bounded by
//! [`HostTiming::poll`] so expiries, deadlines and an injected clock are
//! noticed. Exclusive operations (`close`, `delete`, overwrites) and
//! lease upgrades go through the same queue: once such a ticket is first
//! and no write runs, it *drains* (new requests of others wait, or get
//! `Closed` for a close) until the running requests finish, and it is
//! granted in the same critical section that checks that nothing runs, so
//! no request can start between the exclusive grant and the operation.

use std::{
    collections::{
        HashMap,
        HashSet,
        VecDeque,
    },
    fs,
    io::Read,
    path::PathBuf,
    sync::{
        Arc,
        Condvar,
        Mutex,
        MutexGuard,
    },
    time::{
        Duration,
        Instant,
        SystemTime,
        UNIX_EPOCH,
    },
};

use crate::{
    command::{
        Command,
        CommandResult,
        Outcome,
        Request,
        Response,
    },
    control::{
        Control,
        ControlOutcome,
        ControlReply,
        ControlRequest,
        ControlResponse,
        DaemonInfo,
        GraphStatus,
        LeaseInfo,
        LeaseMode,
        PROTOCOL_VERSION,
        QueueEntry,
        Secret,
        TenantInfo,
        TenantKind,
        WaitHolder,
        WaitReason,
    },
    error::{
        ApiError,
        ErrorResponse,
    },
    event::{
        Event,
        EventSink,
        ReadPhase,
    },
    progress::{
        Eta,
        ProgressTracker,
        ReadPlan,
        plan_read,
    },
    session::{
        Backend,
        Session,
        SessionConfig,
    },
    store::GraphLocation,
    types::SaveReport,
};

/// Load rate assumed before one was measured: 19 MB in 2.2 s.
const DEFAULT_LOAD_BYTES_PER_SEC: f64 = 19_000_000.0 / 2.2;
/// A `wait` event repeats only when the estimate changes by more than
/// this share (or the reason or position changes).
const WAIT_EVENT_CHANGE: f64 = 0.1;

/// Source of time, injectable so tests can shorten waits and expiries.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    /// Unix milliseconds at [`Self::now`].
    fn unix_ms(&self) -> u64;
}

/// The system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn unix_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or_default()
    }
}

/// Expiry times of a [`Host`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostTiming {
    /// `--lease-idle`: implicit leases, and tenants without an open event
    /// channel, end after this long without a request.
    pub lease_idle: Duration,
    /// `--exclusive-idle`: an exclusive lease ends after this long without
    /// a request from its holder.
    pub exclusive_idle: Duration,
    /// `--graph-idle`: an unleased graph is unloaded after this long
    /// unused (by [`Host::reap`]).
    pub graph_idle: Duration,
    /// Longest sleep of a waiting request before it looks again.
    pub poll: Duration,
    /// `wait` events of one request are at least this far apart.
    pub wait_events: Duration,
}

impl Default for HostTiming {
    fn default() -> Self {
        Self {
            lease_idle: Duration::from_secs(10 * 60),
            exclusive_idle: Duration::from_secs(5 * 60),
            graph_idle: Duration::from_secs(10 * 60),
            poll: Duration::from_millis(250),
            wait_events: Duration::from_secs(1),
        }
    }
}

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
    /// that are not tenants).
    pub events: Option<EventSink>,
}

impl HostConfig {
    pub fn new(daemon: DaemonInfo) -> Self {
        Self {
            timing: HostTiming::default(),
            daemon,
            max_queued_per_tenant: 4,
            events: None,
        }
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
    /// without it they go to the tenant's open event channels.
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

// ── state ───────────────────────────────────────────────────────────

struct Tenant {
    secret: String,
    public_id: String,
    name: String,
    kind: TenantKind,
    pid: u32,
    channels: HashMap<u64, EventSink>,
    last_active: Instant,
    /// Calls in progress (running or waiting).
    active: usize,
}

impl Tenant {
    fn alive(
        &self,
        now: Instant,
        timing: &HostTiming,
    ) -> bool {
        !self.channels.is_empty()
            || self.active > 0
            || now.saturating_duration_since(self.last_active) < timing.lease_idle
    }
}

#[derive(Debug, Clone)]
struct Lease {
    mode: LeaseMode,
    pinned: bool,
    expires_at: Option<Instant>,
    /// Grant or last request of the holder on the graph.
    last_used: Instant,
}

impl Lease {
    /// Whether the lease still holds; a holder with a running or queued
    /// request on the graph keeps every lease (checked by the caller).
    fn valid(
        &self,
        now: Instant,
        timing: &HostTiming,
    ) -> bool {
        if self.expires_at.is_some_and(|at| now >= at) {
            return false;
        }
        let idle = now.saturating_duration_since(self.last_used);
        match (self.mode, self.pinned) {
            (LeaseMode::Exclusive, _) => idle < timing.exclusive_idle,
            (LeaseMode::Shared, true) => true,
            (LeaseMode::Shared, false) => idle < timing.lease_idle,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    Query,
    Write,
    /// `delete` and overwrites: exclusive for the request.
    Exclusive,
    /// An exclusive lease.
    Upgrade,
    Close,
}

impl Access {
    fn of(command: &Command) -> Self {
        match command {
            Command::Close { .. } => Access::Close,
            Command::Delete { .. }
            | Command::New {
                overwrite: true, ..
            }
            | Command::Create {
                overwrite: true, ..
            }
            | Command::Import {
                overwrite: true, ..
            } => Access::Exclusive,
            command if command.is_mutation() => Access::Write,
            _ => Access::Query,
        }
    }

    fn exclusive(self) -> bool {
        matches!(self, Access::Exclusive | Access::Upgrade | Access::Close)
    }
}

/// Expected cost of a write, for estimates.
#[derive(Debug, Clone, Copy)]
enum Cost {
    Zero,
    /// Chars to read.
    Chars(usize),
    /// Saving the graph file.
    Save,
    Unknown,
}

impl Cost {
    fn of(command: &Command) -> (Self, Option<ReadPlan>) {
        match command {
            Command::Read { inputs, split, .. } | Command::Create { inputs, split, .. } => {
                let plan = plan_read(inputs, *split);
                let cost = plan.as_ref().map_or(Cost::Unknown, |plan| Cost::Chars(plan.total_chars()));
                (cost, plan)
            },
            Command::Save { .. } => (Cost::Save, None),
            Command::New { .. } | Command::Delete { .. } => (Cost::Zero, None),
            _ => (Cost::Unknown, None),
        }
    }

    fn estimate(
        self,
        rates: &Rates,
        read_rate: Option<f64>,
        file_size: u64,
    ) -> Option<Duration> {
        let seconds = match self {
            Cost::Zero => 0.0,
            Cost::Chars(chars) => chars as f64 / read_rate?,
            Cost::Save => file_size as f64 / rates.save?,
            Cost::Unknown => return None,
        };
        Some(Duration::from_secs_f64(seconds))
    }
}

/// Measured rates of a graph (kept across unloads).
#[derive(Debug, Clone, Copy)]
struct Rates {
    /// File bytes per second.
    load: f64,
    save: Option<f64>,
    /// Chars per second of the last read.
    read: Option<f64>,
}

impl Default for Rates {
    fn default() -> Self {
        Self {
            load: DEFAULT_LOAD_BYTES_PER_SEC,
            save: None,
            read: None,
        }
    }
}

#[derive(Debug, Clone)]
struct Pending {
    reason: WaitReason,
    holder: Option<WaitHolder>,
    position: usize,
    eta: Option<Duration>,
}

struct Ticket {
    id: u64,
    tenant: Option<TenantId>,
    request: Option<u64>,
    access: Access,
    cost: Cost,
    plan: Option<ReadPlan>,
    /// The lease an `Upgrade` grants.
    lease: Option<Lease>,
    /// [`Graph::epoch`] at enqueueing.
    epoch: u64,
    since: u64,
    /// The latest wait computed for it (for `status`).
    pending: Option<Pending>,
}

struct Running {
    id: u64,
    tenant: Option<TenantId>,
    request: Option<u64>,
    access: Access,
    cost: Cost,
    started: Instant,
    tracker: Option<ProgressTracker>,
    saving_at: Option<Instant>,
}

impl Running {
    /// Remaining time and the live read rate (chars per second).
    fn estimate(
        &mut self,
        now: Instant,
        rates: &Rates,
        file_size: u64,
    ) -> (Option<Duration>, Option<f64>) {
        if self.access == Access::Query {
            return (None, None);
        }
        let (mut eta, mut live) = (None, None);
        if let Some(tracker) = &mut self.tracker {
            let snapshot = tracker.snapshot(now);
            if let Eta::Remaining(remaining) = snapshot.eta {
                eta = Some(remaining);
            }
            let seconds = snapshot.elapsed.as_secs_f64();
            if snapshot.done > 0 && seconds > 0.0 {
                live = Some(snapshot.done as f64 / seconds);
            }
        }
        if eta.is_none() {
            let elapsed = now.saturating_duration_since(self.started);
            eta = self
                .cost
                .estimate(rates, rates.read, file_size)
                .map(|cost| cost.saturating_sub(elapsed));
        }
        (eta, live)
    }
}

/// The resolved graph a request is about.
#[derive(Debug, Clone)]
struct GraphKey {
    location: GraphLocation,
    /// The reference passed to the session.
    reference: String,
}

impl GraphKey {
    fn file_size(&self) -> u64 {
        fs::metadata(&self.location.path).map(|m| m.len()).unwrap_or(0)
    }
}

struct Graph {
    key: GraphKey,
    loaded: bool,
    leases: HashMap<TenantId, Lease>,
    running: Vec<Running>,
    /// Id of the running write or exclusive operation (in `running`).
    writer: Option<u64>,
    queue: VecDeque<Ticket>,
    /// Run id of the request loading the graph, and since when.
    loading: Option<(u64, Instant)>,
    /// Ticket id of a draining or running close.
    closing: Option<u64>,
    /// Raised when a close starts draining: tickets queued before get
    /// `Closed`.
    epoch: u64,
    unloading: bool,
    last_used: Instant,
}

impl Graph {
    fn new(
        key: &GraphKey,
        now: Instant,
    ) -> Self {
        Self {
            key: key.clone(),
            loaded: false,
            leases: HashMap::new(),
            running: Vec::new(),
            writer: None,
            queue: VecDeque::new(),
            loading: None,
            closing: None,
            epoch: 0,
            unloading: false,
            last_used: now,
        }
    }

    fn name(&self) -> &str {
        &self.key.location.name
    }

    fn idle(&self) -> bool {
        !self.loaded
            && self.leases.is_empty()
            && self.running.is_empty()
            && self.queue.is_empty()
            && self.loading.is_none()
            && self.closing.is_none()
            && !self.unloading
    }

    fn run_mut(
        &mut self,
        id: u64,
    ) -> Option<&mut Running> {
        self.running.iter_mut().find(|run| run.id == id)
    }

    /// The tenant other than `me` holding an exclusive lease.
    fn exclusive_holder(
        &self,
        me: Option<TenantId>,
    ) -> Option<(TenantId, Lease)> {
        self.leases
            .iter()
            .find(|(tenant, lease)| lease.mode == LeaseMode::Exclusive && Some(**tenant) != me)
            .map(|(tenant, lease)| (*tenant, lease.clone()))
    }

    /// Remaining time of the running write (zero without one) and its live
    /// read rate.
    fn writer_estimate(
        &mut self,
        now: Instant,
        rates: &Rates,
        file_size: u64,
    ) -> (Option<Duration>, Option<f64>) {
        match self.writer {
            None => (Some(Duration::ZERO), None),
            Some(id) => self
                .run_mut(id)
                .map_or((None, None), |run| run.estimate(now, rates, file_size)),
        }
    }

    /// How long the exclusive lease of `holder` may still block others.
    fn lease_estimate(
        &mut self,
        holder: TenantId,
        lease: &Lease,
        now: Instant,
        timing: &HostTiming,
        rates: &Rates,
        file_size: u64,
    ) -> Option<Duration> {
        if self.running.iter().any(|run| run.tenant == Some(holder)) {
            let writes = self
                .writer
                .and_then(|id| self.running.iter().find(|run| run.id == id))
                .is_some_and(|run| run.tenant == Some(holder));
            return if writes { self.writer_estimate(now, rates, file_size).0 } else { None };
        }
        Some(timing.exclusive_idle.saturating_sub(now.saturating_duration_since(lease.last_used)))
    }

    /// Remaining time of a close: the running write, then the save.
    fn close_estimate(
        &mut self,
        now: Instant,
        rates: &Rates,
        file_size: u64,
    ) -> Option<Duration> {
        let closing_runs = self
            .writer
            .and_then(|id| self.running.iter().find(|run| run.id == id))
            .is_some_and(|run| run.access == Access::Close);
        let before = if closing_runs { Some(Duration::ZERO) } else { self.writer_estimate(now, rates, file_size).0 };
        let save = Cost::Save.estimate(rates, None, file_size);
        before.zip(save).map(|(a, b)| a + b)
    }
}

struct State {
    timing: HostTiming,
    next_id: u64,
    tenants: HashMap<TenantId, Tenant>,
    secrets: HashMap<String, TenantId>,
    graphs: HashMap<PathBuf, Graph>,
    rates: HashMap<PathBuf, Rates>,
}

impl State {
    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

fn holder_of(
    tenants: &HashMap<TenantId, Tenant>,
    tenant: Option<TenantId>,
    request: Option<u64>,
) -> WaitHolder {
    let tenant = tenant.and_then(|id| tenants.get(&id));
    WaitHolder {
        tenant: tenant.map(|t| t.name.clone()),
        public_id: tenant.map(|t| t.public_id.clone()),
        kind: tenant.map(|t| t.kind),
        request,
        pid: None,
    }
}

fn millis(duration: Duration) -> u64 {
    duration.as_millis() as u64
}

enum Step<T> {
    Done(T),
    Fail(ApiError),
    Wait(Pending),
}

/// What a query admission does with the caller's lease.
enum LeaseAction {
    None,
    Implicit,
    Pin(Lease),
}

/// The `wait` events of one waiting request.
struct Waiter<'a> {
    graph: String,
    request: Option<u64>,
    tenant: Option<TenantId>,
    on_event: Option<&'a EventSink>,
    deadline: Option<Instant>,
    since: Option<u64>,
    /// When the last `wait` was sent, and its reason, position and eta.
    last: Option<(Instant, WaitReason, usize, Option<u64>)>,
}

impl<'a> Waiter<'a> {
    fn new(
        inner: &Inner,
        key: &GraphKey,
        tenant: Option<TenantId>,
        request: Option<u64>,
        opts: &'a ExecOptions,
    ) -> Self {
        Self {
            graph: key.location.name.clone(),
            request,
            tenant,
            on_event: opts.on_event.as_ref(),
            deadline: opts
                .wait_ms
                .map(|ms| inner.clock.now() + Duration::from_millis(ms)),
            since: None,
            last: None,
        }
    }

    fn patient(&self) -> bool {
        self.deadline.is_some()
    }

    /// The `wait` event to send for `pending`, if one is due.
    fn update(
        &mut self,
        pending: &Pending,
        now: Instant,
        unix_ms: u64,
        interval: Duration,
    ) -> Option<Event> {
        let eta = pending.eta.map(millis);
        let due = match self.last {
            None => true,
            Some((at, reason, position, last_eta)) =>
                now.saturating_duration_since(at) >= interval
                    && (reason != pending.reason
                        || position != pending.position
                        || match (last_eta, eta) {
                            (None, None) => false,
                            (Some(a), Some(b)) =>
                                (a as f64 - b as f64).abs() > WAIT_EVENT_CHANGE * a as f64,
                            _ => true,
                        }),
        };
        if !due {
            return None;
        }
        self.last = Some((now, pending.reason, pending.position, eta));
        Some(Event::Wait {
            request_id: self.request,
            graph: self.graph.clone(),
            reason: pending.reason,
            holder: pending.holder.clone(),
            position: pending.position,
            eta_ms: eta,
            since: *self.since.get_or_insert(unix_ms),
        })
    }

    fn end(&self) -> Option<Event> {
        self.last.map(|_| Event::WaitEnd {
            request_id: self.request,
            graph: self.graph.clone(),
        })
    }
}

struct Inner {
    session: Session,
    clock: Arc<dyn Clock>,
    daemon: DaemonInfo,
    max_queued: usize,
    events: Option<EventSink>,
    state: Mutex<State>,
    changed: Condvar,
}

/// The tenants, leases and queues of a store daemon over its [`Session`].
/// Cheap to clone; all clones share the state.
#[derive(Clone)]
pub struct Host {
    inner: Arc<Inner>,
}

impl Host {
    /// A host over a new session of `config`: graphs stay loaded and
    /// exclusively file-locked until closed or idle (`keep_open`, no lease
    /// mode).
    pub fn new(
        config: SessionConfig,
        host: HostConfig,
    ) -> Self {
        Self::with_clock(config, host, Arc::new(SystemClock))
    }

    pub fn with_clock(
        mut config: SessionConfig,
        host: HostConfig,
        clock: Arc<dyn Clock>,
    ) -> Self {
        config.keep_open = true;
        config.lease = false;
        let inner = Arc::new_cyclic(|weak: &std::sync::Weak<Inner>| {
            let mut session = Session::new(config);
            let external = host.events.clone();
            let weak = weak.clone();
            session.set_event_sink(Arc::new(move |event: &Event| {
                if let Some(sink) = &external {
                    sink(event);
                }
                if matches!(event, Event::GraphChanged { .. } | Event::Saved { .. })
                    && let Some(inner) = weak.upgrade()
                {
                    inner.broadcast(event, None);
                }
            }));
            Inner {
                session,
                clock,
                daemon: host.daemon,
                max_queued: host.max_queued_per_tenant,
                events: host.events.clone(),
                state: Mutex::new(State {
                    timing: host.timing,
                    next_id: 0,
                    tenants: HashMap::new(),
                    secrets: HashMap::new(),
                    graphs: HashMap::new(),
                    rates: HashMap::new(),
                }),
                changed: Condvar::new(),
            }
        });
        Self { inner }
    }

    pub fn session(&self) -> &Session {
        &self.inner.session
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

    // ── tenants ─────────────────────────────────────────────────────

    /// Register a tenant; `DaemonIncompatible` for another protocol.
    pub fn hello(
        &self,
        name: &str,
        kind: TenantKind,
        pid: u32,
        protocol: u32,
    ) -> Result<Registration, ApiError> {
        self.inner.hello(name, kind, pid, protocol)
    }

    /// The tenant of a secret; `UnknownTenant` if it ended or never existed.
    pub fn authenticate(
        &self,
        secret: &str,
    ) -> Result<TenantId, ApiError> {
        let mut state = self.inner.lock();
        self.inner.sweep(&mut state, self.inner.clock.now());
        state.secrets.get(secret).copied().ok_or(ApiError::UnknownTenant)
    }

    /// Record activity of a tenant (any request counts).
    pub fn touch(
        &self,
        tenant: TenantId,
    ) -> Result<(), ApiError> {
        let mut state = self.inner.lock();
        let now = self.inner.clock.now();
        self.inner.sweep(&mut state, now);
        let tenant = state.tenants.get_mut(&tenant).ok_or(ApiError::UnknownTenant)?;
        tenant.last_active = now;
        Ok(())
    }

    /// The tenant's event channel opened: it stays alive while the channel
    /// is open, and receives events of its leased graphs and of requests
    /// sent without their own sink.
    pub fn open_channel(
        &self,
        tenant: TenantId,
        sink: EventSink,
    ) -> Result<ChannelId, ApiError> {
        let mut state = self.inner.lock();
        let now = self.inner.clock.now();
        self.inner.sweep(&mut state, now);
        let id = state.next_id();
        let tenant = state.tenants.get_mut(&tenant).ok_or(ApiError::UnknownTenant)?;
        tenant.channels.insert(id, sink);
        tenant.last_active = now;
        Ok(ChannelId(id))
    }

    /// The channel closed: the tenant falls back to the idle rule
    /// (`lease-idle` from now).
    pub fn close_channel(
        &self,
        tenant: TenantId,
        channel: ChannelId,
    ) {
        let mut state = self.inner.lock();
        let now = self.inner.clock.now();
        if let Some(tenant) = state.tenants.get_mut(&tenant) {
            tenant.channels.remove(&channel.0);
            tenant.last_active = now;
        }
    }

    /// End a tenant now (`DELETE /v1/mcp`, revoked token): its leases end.
    pub fn end_tenant(
        &self,
        tenant: TenantId,
    ) {
        let mut state = self.inner.lock();
        Inner::remove_tenant(&mut state, tenant);
        drop(state);
        self.inner.changed.notify_all();
    }

    pub fn tenants(&self) -> Vec<TenantInfo> {
        let mut state = self.inner.lock();
        let now = self.inner.clock.now();
        self.inner.sweep(&mut state, now);
        let mut tenants: Vec<_> = state
            .tenants
            .values()
            .map(|t| TenantInfo {
                public_id: t.public_id.clone(),
                name: t.name.clone(),
                kind: t.kind,
                pid: t.pid,
                channel_open: !t.channels.is_empty(),
                idle_ms: millis(now.saturating_duration_since(t.last_active)),
            })
            .collect();
        tenants.sort_by(|a, b| a.public_id.cmp(&b.public_id));
        tenants
    }

    // ── requests ────────────────────────────────────────────────────

    /// Run a graph command for `caller` under the lease rules: queries run
    /// concurrently, writes queue per graph, `close`, `delete` and
    /// overwrites are exclusive for the request.
    pub fn execute(
        &self,
        caller: Caller,
        request: Request,
        opts: &ExecOptions,
    ) -> Response {
        let id = request.id;
        self.inner
            .execute(caller, request, opts)
            .unwrap_or_else(|err| Response::from_result(id, Err(err)))
    }

    /// Run the controls a host implements (`hello`, `lease`, `release`,
    /// `load`, `close`); the daemon-wide ones (`status`, `shutdown`,
    /// `configure`, listeners, tokens) are `Unsupported` here.
    pub fn control(
        &self,
        caller: Caller,
        request: ControlRequest,
        opts: &ExecOptions,
    ) -> ControlResponse {
        let id = request.id;
        let need_tenant = || {
            caller.tenant().ok_or_else(|| {
                ApiError::InvalidInput("leases need a registered tenant (hello)".into())
            })
        };
        let result = match request.control {
            Control::Hello {
                name,
                kind,
                pid,
                protocol,
            } => self.hello(&name, kind, pid, protocol).map(|registration| ControlReply::Hello {
                tenant_secret: registration.secret,
                public_id: registration.public_id,
                daemon: self.inner.daemon.clone(),
            }),
            Control::Lease {
                graph,
                mode,
                wait_ms,
                ttl_ms,
            } => need_tenant()
                .and_then(|tenant| self.lease(tenant, &graph, mode, ttl_ms, &opts.with_wait(wait_ms))),
            Control::Release { graph } => need_tenant().and_then(|tenant| self.release(tenant, &graph)),
            Control::Load { graph } => self.load(caller, &graph, opts),
            Control::Close {
                graph,
                save,
                wait_ms,
                force,
            } => self.close(caller, &graph, save, force, &opts.with_wait(wait_ms)),
            _ => Err(ApiError::Unsupported("this control is handled by the daemon".into())),
        };
        ControlResponse {
            id,
            outcome: match result {
                Ok(reply) => ControlOutcome::Ok(reply),
                Err(err) => ControlOutcome::Error(ErrorResponse::from(&err)),
            },
        }
    }

    /// Take, renew, upgrade or downgrade a pinned lease and load the graph.
    /// Without an open event channel the lease's ttl is capped at
    /// `lease-idle` (`capped` in the reply).
    pub fn lease(
        &self,
        tenant: TenantId,
        graph: &str,
        mode: LeaseMode,
        ttl_ms: Option<u64>,
        opts: &ExecOptions,
    ) -> Result<ControlReply, ApiError> {
        self.inner.lease(tenant, graph, mode, ttl_ms, opts)
    }

    pub fn release(
        &self,
        tenant: TenantId,
        graph: &str,
    ) -> Result<ControlReply, ApiError> {
        let key = self.inner.key(graph)?;
        let mut state = self.inner.lock();
        let now = self.inner.clock.now();
        self.inner.sweep(&mut state, now);
        state.tenants.get_mut(&tenant).ok_or(ApiError::UnknownTenant)?.last_active = now;
        if let Some(graph) = state.graphs.get_mut(&key.location.path) {
            graph.leases.remove(&tenant);
        }
        drop(state);
        self.inner.changed.notify_all();
        Ok(ControlReply::Released {
            graph: key.location.name,
        })
    }

    /// Load a graph without a lease.
    pub fn load(
        &self,
        caller: Caller,
        graph: &str,
        opts: &ExecOptions,
    ) -> Result<ControlReply, ApiError> {
        self.inner.load(caller, graph, opts)
    }

    /// Save (if `save`), unload and drop the file lock and all leases, as
    /// one exclusive operation: running requests finish first, queued
    /// writers and new requests get `Closed`. `Busy` while another tenant
    /// holds an exclusive lease (or after `wait_ms`). An exclusive lease
    /// past `exclusive-idle` has already ended, so `force` needs no
    /// separate takeover; before that time a forced close is refused like
    /// any other.
    pub fn close(
        &self,
        caller: Caller,
        graph: &str,
        save: bool,
        force: bool,
        opts: &ExecOptions,
    ) -> Result<ControlReply, ApiError> {
        let _ = force;
        let key = self.inner.key(graph)?;
        let tenant = self.inner.begin(caller)?;
        let _active = Active(&self.inner, tenant);
        let saved = self.inner.close(tenant, &key, save, None, opts)?;
        Ok(ControlReply::Closed {
            graph: key.location.name,
            saved,
        })
    }

    /// End tenants and leases that expired, and unload graphs without
    /// leases that were unused for `graph-idle` (saving them first). The
    /// daemon calls this periodically.
    pub fn reap(&self) -> Reaped {
        self.inner.reap()
    }

    /// Whether no graph is loaded and no request runs (`--idle-exit`).
    pub fn is_idle(&self) -> bool {
        let quiet = {
            let state = self.inner.lock();
            state.graphs.values().all(|graph| graph.running.is_empty() && graph.queue.is_empty())
        };
        quiet && self.inner.session.open_graphs().is_empty()
    }

    /// Per graph: loaded, leases, idle time, the running write and the
    /// queue with estimates.
    pub fn graph_status(&self) -> Vec<GraphStatus> {
        self.inner.graph_status()
    }

    /// A [`Backend`] executing as `caller` (for handlers written against
    /// `Backend`, such as the MCP tools).
    pub fn backend(
        &self,
        caller: Caller,
    ) -> HostBackend {
        HostBackend {
            host: self.clone(),
            caller,
        }
    }
}

/// [`Host::execute`] as one caller.
#[derive(Clone)]
pub struct HostBackend {
    host: Host,
    caller: Caller,
}

impl Backend for HostBackend {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        self.host.execute(self.caller, request, &ExecOptions::default())
    }

    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        let opts = ExecOptions {
            wait_ms: None,
            on_event: Some(on_event),
        };
        self.host.execute(self.caller, request, &opts)
    }
}

/// Marks a call of a tenant in progress (it keeps the tenant alive).
struct Active<'a>(&'a Inner, Option<TenantId>);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        let Some(tenant) = self.1 else { return };
        let mut state = self.0.lock();
        let now = self.0.clock.now();
        if let Some(tenant) = state.tenants.get_mut(&tenant) {
            tenant.active = tenant.active.saturating_sub(1);
            tenant.last_active = now;
        }
    }
}

/// An admitted request; dropping it removes it from the graph.
struct RunGuard<'a> {
    inner: &'a Inner,
    path: PathBuf,
    run: u64,
    tenant: Option<TenantId>,
    /// Whether the session holds the graph afterwards (`None`: unknown).
    loaded: Option<bool>,
    /// The graph was closed or deleted: its leases end.
    removed: bool,
    /// Chars read and bytes saved by a read.
    read: Option<(usize, Option<u64>)>,
    /// Duration and bytes of a save outside a read.
    saved: Option<(Duration, u64)>,
}

impl<'a> RunGuard<'a> {
    fn new(
        inner: &'a Inner,
        key: &GraphKey,
        run: u64,
        tenant: Option<TenantId>,
    ) -> Self {
        Self {
            inner,
            path: key.location.path.clone(),
            run,
            tenant,
            loaded: None,
            removed: false,
            read: None,
            saved: None,
        }
    }
}

impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        self.inner.finish(self);
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn key(
        &self,
        graph: &str,
    ) -> Result<GraphKey, ApiError> {
        self.session.check_graph_ref(graph)?;
        Ok(GraphKey {
            location: self.session.store().resolve(graph)?,
            reference: graph.to_string(),
        })
    }

    fn hello(
        &self,
        name: &str,
        kind: TenantKind,
        pid: u32,
        protocol: u32,
    ) -> Result<Registration, ApiError> {
        if protocol != PROTOCOL_VERSION {
            return Err(ApiError::DaemonIncompatible {
                daemon: format!(
                    "{} (protocol {PROTOCOL_VERSION}, pid {})",
                    self.daemon.version, self.daemon.pid
                ),
                client: format!("protocol {protocol}"),
                hints: vec![
                    "use a client of the daemon's version, or stop the daemon when it is idle: `context-cli daemon stop`".into(),
                ],
            });
        }
        let mut state = self.lock();
        let now = self.clock.now();
        self.sweep(&mut state, now);
        let secret = random_hex(16);
        let public_id = loop {
            let id = random_hex(4);
            if state.tenants.values().all(|t| t.public_id != id) {
                break id;
            }
        };
        let id = TenantId(state.next_id());
        state.secrets.insert(secret.clone(), id);
        state.tenants.insert(id, Tenant {
            secret: secret.clone(),
            public_id: public_id.clone(),
            name: name.to_string(),
            kind,
            pid,
            channels: HashMap::new(),
            last_active: now,
            active: 0,
        });
        Ok(Registration {
            tenant: id,
            secret: Secret::new(secret),
            public_id,
        })
    }

    fn remove_tenant(
        state: &mut State,
        tenant: TenantId,
    ) -> Option<String> {
        let removed = state.tenants.remove(&tenant)?;
        state.secrets.remove(&removed.secret);
        for graph in state.graphs.values_mut() {
            graph.leases.remove(&tenant);
        }
        Some(removed.public_id)
    }

    /// End expired tenants and leases; forget idle unloaded graphs.
    /// Returns the public ids of ended tenants.
    fn sweep(
        &self,
        state: &mut State,
        now: Instant,
    ) -> Vec<String> {
        let timing = state.timing.clone();
        let ended: Vec<TenantId> = state
            .tenants
            .iter()
            .filter(|(_, tenant)| !tenant.alive(now, &timing))
            .map(|(id, _)| *id)
            .collect();
        let ended: Vec<String> = ended
            .into_iter()
            .filter_map(|tenant| Self::remove_tenant(state, tenant))
            .collect();
        let mut expired = false;
        for graph in state.graphs.values_mut() {
            let busy: HashSet<TenantId> = graph
                .running
                .iter()
                .filter_map(|run| run.tenant)
                .chain(graph.queue.iter().filter_map(|ticket| ticket.tenant))
                .collect();
            let before = graph.leases.len();
            graph
                .leases
                .retain(|tenant, lease| busy.contains(tenant) || lease.valid(now, &timing));
            expired |= graph.leases.len() != before;
        }
        state.graphs.retain(|_, graph| !graph.idle());
        if expired || !ended.is_empty() {
            self.changed.notify_all();
        }
        ended
    }

    /// Mark a call of `caller` in progress; `UnknownTenant` for an ended
    /// tenant.
    fn begin(
        &self,
        caller: Caller,
    ) -> Result<Option<TenantId>, ApiError> {
        let Some(tenant) = caller.tenant() else {
            return Ok(None);
        };
        let mut state = self.lock();
        let now = self.clock.now();
        self.sweep(&mut state, now);
        let entry = state.tenants.get_mut(&tenant).ok_or(ApiError::UnknownTenant)?;
        entry.active += 1;
        entry.last_active = now;
        Ok(Some(tenant))
    }

    /// Send a request's event to its sink, else to its tenant's channels.
    fn deliver(
        &self,
        tenant: Option<TenantId>,
        on_event: Option<&EventSink>,
        event: &Event,
    ) {
        if let Some(sink) = on_event {
            sink(event);
            return;
        }
        let Some(tenant) = tenant else { return };
        let sinks: Vec<EventSink> = self
            .lock()
            .tenants
            .get(&tenant)
            .map(|t| t.channels.values().cloned().collect())
            .unwrap_or_default();
        for sink in sinks {
            sink(event);
        }
    }

    /// Send a graph event to the channels of all tenants leasing it.
    fn broadcast(
        &self,
        event: &Event,
        except: Option<TenantId>,
    ) {
        let Some(name) = event.graph() else { return };
        let sinks: Vec<EventSink> = {
            let state = self.lock();
            state
                .graphs
                .values()
                .filter(|graph| graph.name() == name)
                .flat_map(|graph| graph.leases.keys())
                .filter(|tenant| Some(**tenant) != except)
                .filter_map(|tenant| state.tenants.get(tenant))
                .flat_map(|tenant| tenant.channels.values().cloned())
                .collect()
        };
        for sink in sinks {
            sink(event);
        }
    }

    /// Wait until `step` is done, sending `wait` events. On a failure or
    /// after the deadline `cleanup` runs under the lock; a deadline gives
    /// `Busy` with the holder and estimate of the last wait.
    fn wait_until<T>(
        &self,
        waiter: &mut Waiter<'_>,
        mut step: impl FnMut(&mut State, Instant, bool) -> Step<T>,
        mut cleanup: impl FnMut(&mut State),
    ) -> Result<T, ApiError> {
        let mut state = self.lock();
        let result = loop {
            let now = self.clock.now();
            self.sweep(&mut state, now);
            let expired = waiter.deadline.is_some_and(|deadline| now >= deadline);
            match step(&mut state, now, waiter.patient()) {
                Step::Done(value) => break Ok(value),
                Step::Fail(err) => {
                    cleanup(&mut state);
                    break Err(err);
                },
                Step::Wait(pending) if expired => {
                    cleanup(&mut state);
                    break Err(ApiError::Busy {
                        graph: waiter.graph.clone(),
                        holder: pending.holder,
                        eta_ms: pending.eta.map(millis),
                    });
                },
                Step::Wait(pending) => {
                    let interval = state.timing.wait_events;
                    if let Some(event) = waiter.update(&pending, now, self.clock.unix_ms(), interval) {
                        drop(state);
                        self.deliver(waiter.tenant, waiter.on_event, &event);
                        state = self.lock();
                        continue;
                    }
                    let mut slice = state.timing.poll;
                    if let Some(deadline) = waiter.deadline {
                        slice = slice.min(deadline.saturating_duration_since(now));
                    }
                    state = self
                        .changed
                        .wait_timeout(state, slice.max(Duration::from_millis(1)))
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                },
            }
        };
        drop(state);
        self.changed.notify_all();
        if let Some(event) = waiter.end() {
            self.deliver(waiter.tenant, waiter.on_event, &event);
        }
        result
    }

    /// Admit a query (or a lease or load) on `key`: it runs concurrently
    /// with other queries and with a write.
    fn admit_query(
        &self,
        tenant: Option<TenantId>,
        key: &GraphKey,
        action: LeaseAction,
        request: Option<u64>,
        opts: &ExecOptions,
    ) -> Result<u64, ApiError> {
        let path = key.location.path.clone();
        let file_size = key.file_size();
        let mut waiter = Waiter::new(self, key, tenant, request, opts);
        let mut action = Some(action);
        self.wait_until(
            &mut waiter,
            |state, now, patient| {
                let rates = state.rates.get(&path).copied().unwrap_or_default();
                let id = state.next_id();
                let State {
                    timing,
                    tenants,
                    graphs,
                    ..
                } = state;
                let graph = graphs.entry(path.clone()).or_insert_with(|| Graph::new(key, now));
                if graph.closing.is_some() {
                    return Step::Fail(ApiError::Closed {
                        graph: graph.name().to_string(),
                        eta_ms: graph.close_estimate(now, &rates, file_size).map(millis),
                    });
                }
                if graph.unloading {
                    return Step::Wait(Pending {
                        reason: WaitReason::Closing,
                        holder: None,
                        position: 0,
                        eta: Cost::Save.estimate(&rates, None, file_size),
                    });
                }
                if let Some((holder, lease)) = graph.exclusive_holder(tenant) {
                    let eta = graph.lease_estimate(holder, &lease, now, timing, &rates, file_size);
                    let holder = holder_of(tenants, Some(holder), running_request(graph, holder));
                    if !patient {
                        return Step::Fail(ApiError::Busy {
                            graph: graph.name().to_string(),
                            holder: Some(holder),
                            eta_ms: eta.map(millis),
                        });
                    }
                    return Step::Wait(Pending {
                        reason: WaitReason::ExclusiveLease,
                        holder: Some(holder),
                        position: 0,
                        eta,
                    });
                }
                // An exclusive operation of another caller runs or drains.
                let exclusive_run = graph
                    .writer
                    .and_then(|id| graph.running.iter().find(|run| run.id == id))
                    .filter(|run| run.access.exclusive())
                    .map(|run| (run.tenant, run.request));
                let draining = graph
                    .queue
                    .iter()
                    .find(|ticket| graph.exclusive_holder(ticket.tenant).is_none())
                    .filter(|ticket| graph.writer.is_none() && ticket.access.exclusive())
                    .map(|ticket| (ticket.tenant, ticket.request));
                if let Some((other, request)) = exclusive_run.or(draining)
                    && (other.is_none() || other != tenant)
                {
                    return Step::Wait(Pending {
                        reason: WaitReason::ExclusiveLease,
                        holder: Some(holder_of(tenants, other, request)),
                        position: 0,
                        eta: None,
                    });
                }
                graph.running.push(Running {
                    id,
                    tenant,
                    request,
                    access: Access::Query,
                    cost: Cost::Zero,
                    started: now,
                    tracker: None,
                    saving_at: None,
                });
                graph.last_used = now;
                if let Some(tenant) = tenant {
                    match action.take() {
                        Some(LeaseAction::Pin(lease)) => {
                            graph.leases.insert(tenant, lease);
                        },
                        Some(LeaseAction::Implicit) => {
                            graph
                                .leases
                                .entry(tenant)
                                .or_insert(Lease {
                                    mode: LeaseMode::Shared,
                                    pinned: false,
                                    expires_at: None,
                                    last_used: now,
                                })
                                .last_used = now;
                        },
                        _ => {},
                    }
                }
                Step::Done(id)
            },
            |_| {},
        )
    }

    /// Queue a write, an exclusive operation or a lease upgrade on `key`
    /// and wait for its turn. Returns the run id.
    #[allow(clippy::too_many_arguments)]
    fn queue_write(
        &self,
        tenant: Option<TenantId>,
        key: &GraphKey,
        access: Access,
        cost: Cost,
        plan: Option<ReadPlan>,
        lease: Option<Lease>,
        request: Option<u64>,
        opts: &ExecOptions,
    ) -> Result<u64, ApiError> {
        let path = key.location.path.clone();
        let file_size = key.file_size();
        let ticket = {
            let mut state = self.lock();
            let now = self.clock.now();
            self.sweep(&mut state, now);
            if let Some(tenant) = tenant {
                let queued = state
                    .graphs
                    .values()
                    .flat_map(|graph| graph.queue.iter())
                    .filter(|ticket| ticket.tenant == Some(tenant))
                    .count();
                if queued >= self.max_queued {
                    return Err(ApiError::Busy {
                        graph: key.location.name.clone(),
                        holder: None,
                        eta_ms: None,
                    });
                }
            }
            let id = state.next_id();
            let since = self.clock.unix_ms();
            let graph = state.graphs.entry(path.clone()).or_insert_with(|| Graph::new(key, now));
            graph.queue.push_back(Ticket {
                id,
                tenant,
                request,
                access,
                cost,
                plan,
                lease,
                epoch: graph.epoch,
                since,
                pending: None,
            });
            id
        };
        let mut waiter = Waiter::new(self, key, tenant, request, opts);
        self.wait_until(
            &mut waiter,
            |state, now, patient| self.ticket_step(state, &path, ticket, now, patient, file_size),
            |state| {
                if let Some(graph) = state.graphs.get_mut(&path) {
                    graph.queue.retain(|t| t.id != ticket);
                    if graph.closing == Some(ticket) {
                        graph.closing = None;
                    }
                }
            },
        )
    }

    fn ticket_step(
        &self,
        state: &mut State,
        path: &PathBuf,
        ticket: u64,
        now: Instant,
        patient: bool,
        file_size: u64,
    ) -> Step<u64> {
        let rates = state.rates.get(path).copied().unwrap_or_default();
        let id = state.next_id();
        let State {
            timing,
            tenants,
            graphs,
            ..
        } = state;
        let graph = graphs.get_mut(path).expect("a queued ticket keeps its graph");
        let index = graph
            .queue
            .iter()
            .position(|t| t.id == ticket)
            .expect("a waiting ticket is queued");
        let (me, access, epoch) = {
            let t = &graph.queue[index];
            (t.tenant, t.access, t.epoch)
        };
        let closed_by_other = graph.closing.is_some_and(|closing| closing != ticket);
        if closed_by_other || (access != Access::Close && epoch != graph.epoch) {
            return Step::Fail(ApiError::Closed {
                graph: graph.name().to_string(),
                eta_ms: graph.close_estimate(now, &rates, file_size).map(millis),
            });
        }
        if graph.unloading {
            return self.pending(graph, index, Pending {
                reason: WaitReason::Closing,
                holder: None,
                position: 0,
                eta: Cost::Save.estimate(&rates, None, file_size),
            });
        }
        if let Some((holder, lease)) = graph.exclusive_holder(me) {
            let eta = graph.lease_estimate(holder, &lease, now, timing, &rates, file_size);
            let holder = holder_of(tenants, Some(holder), running_request(graph, holder));
            if !patient {
                return Step::Fail(ApiError::Busy {
                    graph: graph.name().to_string(),
                    holder: Some(holder),
                    eta_ms: eta.map(millis),
                });
            }
            return self.pending(graph, index, Pending {
                reason: WaitReason::ExclusiveLease,
                holder: Some(holder),
                position: 0,
                eta,
            });
        }
        // Tickets ahead that wait for another tenant's exclusive lease do
        // not hold this one up.
        let ahead: Vec<usize> = (0..index)
            .filter(|&i| graph.exclusive_holder(graph.queue[i].tenant).is_none())
            .collect();
        if graph.writer.is_some() || !ahead.is_empty() {
            let (writer_eta, live_rate) = graph.writer_estimate(now, &rates, file_size);
            let read_rate = rates.read.or(live_rate);
            let eta = ahead.iter().fold(writer_eta, |eta, &i| {
                eta.zip(graph.queue[i].cost.estimate(&rates, read_rate, file_size))
                    .map(|(a, b)| a + b)
            });
            let holder = match graph.writer {
                Some(writer) => graph
                    .running
                    .iter()
                    .find(|run| run.id == writer)
                    .map(|run| holder_of(tenants, run.tenant, run.request)),
                None => ahead
                    .first()
                    .map(|&i| holder_of(tenants, graph.queue[i].tenant, graph.queue[i].request)),
            };
            return self.pending(graph, index, Pending {
                reason: WaitReason::WriterQueue,
                holder,
                position: usize::from(graph.writer.is_some()) + ahead.len(),
                eta,
            });
        }
        if access.exclusive() {
            if access == Access::Close && graph.closing.is_none() {
                // From here on, no request starts and queued ones fail.
                graph.closing = Some(ticket);
                graph.epoch += 1;
                self.changed.notify_all();
            }
            let blocking = graph
                .running
                .iter()
                .find(|run| access != Access::Upgrade || run.tenant.is_none() || run.tenant != me);
            if let Some(run) = blocking {
                let holder = holder_of(tenants, run.tenant, run.request);
                return self.pending(graph, index, Pending {
                    reason: WaitReason::LeaseUpgrade,
                    holder: Some(holder),
                    position: 0,
                    eta: None,
                });
            }
        }
        let ticket = graph.queue.remove(index).expect("index is valid");
        let tracker = match (&ticket.cost, ticket.plan) {
            (Cost::Chars(_), Some(plan)) => Some(ProgressTracker::new(now).with_plan(plan)),
            (Cost::Chars(_) | Cost::Unknown, None) if access == Access::Write => Some(ProgressTracker::new(now)),
            _ => None,
        };
        if let (Some(tenant), Some(mut lease)) = (me, ticket.lease) {
            lease.last_used = now;
            graph.leases.insert(tenant, lease);
        }
        graph.running.push(Running {
            id,
            tenant: me,
            request: ticket.request,
            access,
            cost: ticket.cost,
            started: now,
            tracker,
            saving_at: None,
        });
        if access != Access::Upgrade {
            graph.writer = Some(id);
        }
        graph.last_used = now;
        if let Some(lease) = me.and_then(|tenant| graph.leases.get_mut(&tenant)) {
            lease.last_used = now;
        }
        Step::Done(id)
    }

    /// Record the wait of the ticket at `index` (for `status`).
    fn pending<T>(
        &self,
        graph: &mut Graph,
        index: usize,
        pending: Pending,
    ) -> Step<T> {
        graph.queue[index].pending = Some(pending.clone());
        Step::Wait(pending)
    }

    /// Load the graph of an admitted request unless it is loaded; one
    /// request loads, the others wait for it.
    fn ensure_loaded(
        &self,
        tenant: Option<TenantId>,
        key: &GraphKey,
        run: u64,
        request: Option<u64>,
        opts: &ExecOptions,
    ) -> Result<(), ApiError> {
        if !key.location.path.is_file() {
            return Ok(());
        }
        let path = key.location.path.clone();
        let file_size = key.file_size();
        let mut waiter = Waiter::new(self, key, tenant, request, opts);
        let loader = self.wait_until(
            &mut waiter,
            |state, now, _| {
                let rates = state.rates.get(&path).copied().unwrap_or_default();
                let State {
                    tenants, graphs, ..
                } = state;
                let Some(graph) = graphs.get_mut(&path) else {
                    return Step::Done(false);
                };
                if graph.loaded {
                    return Step::Done(false);
                }
                match graph.loading {
                    Some((loader, since)) => {
                        let holder = graph
                            .running
                            .iter()
                            .find(|r| r.id == loader)
                            .map(|r| holder_of(tenants, r.tenant, r.request));
                        let total = Duration::from_secs_f64(file_size as f64 / rates.load);
                        Step::Wait(Pending {
                            reason: WaitReason::Loading,
                            holder,
                            position: 0,
                            eta: Some(total.saturating_sub(now.saturating_duration_since(since))),
                        })
                    },
                    None => {
                        graph.loading = Some((run, now));
                        Step::Done(true)
                    },
                }
            },
            |_| {},
        )?;
        if !loader {
            return Ok(());
        }
        let start = self.clock.now();
        let result = self.session.load(&key.reference);
        let seconds = self.clock.now().saturating_duration_since(start).as_secs_f64();
        let mut state = self.lock();
        if result.is_ok() && seconds > 0.0 && file_size > 0 {
            state.rates.entry(path.clone()).or_default().load = file_size as f64 / seconds;
        }
        if let Some(graph) = state.graphs.get_mut(&path) {
            graph.loading = None;
            graph.loaded |= result.is_ok();
        }
        drop(state);
        self.changed.notify_all();
        result
    }

    /// Remove a finished request and record what it measured.
    fn finish(
        &self,
        guard: &RunGuard<'_>,
    ) {
        let mut state = self.lock();
        let now = self.clock.now();
        let State {
            tenants,
            graphs,
            rates,
            ..
        } = &mut *state;
        if let Some(graph) = graphs.get_mut(&guard.path) {
            let run = graph
                .running
                .iter()
                .position(|run| run.id == guard.run)
                .map(|i| graph.running.swap_remove(i));
            if graph.writer == Some(guard.run) {
                graph.writer = None;
            }
            if graph.loading.is_some_and(|(loader, _)| loader == guard.run) {
                graph.loading = None;
            }
            if let Some(loaded) = guard.loaded {
                graph.loaded = loaded;
            }
            if guard.removed {
                graph.leases.clear();
            } else if let Some(lease) = guard.tenant.and_then(|tenant| graph.leases.get_mut(&tenant)) {
                lease.last_used = now;
            }
            graph.last_used = now;
            if let Some(run) = run {
                if run.access == Access::Close {
                    graph.closing = None;
                }
                let rates = rates.entry(guard.path.clone()).or_default();
                if let Some((chars, saved)) = guard.read {
                    let reading = run.saving_at.unwrap_or(now).saturating_duration_since(run.started);
                    if chars > 0 && reading > Duration::ZERO {
                        rates.read = Some(chars as f64 / reading.as_secs_f64());
                    }
                    if let (Some(at), Some(bytes)) = (run.saving_at, saved) {
                        let saving = now.saturating_duration_since(at);
                        if saving > Duration::ZERO {
                            rates.save = Some(bytes as f64 / saving.as_secs_f64());
                        }
                    }
                }
                if let Some((saving, bytes)) = guard.saved
                    && saving > Duration::ZERO
                {
                    rates.save = Some(bytes as f64 / saving.as_secs_f64());
                }
            }
        }
        if let Some(tenant) = guard.tenant.and_then(|tenant| tenants.get_mut(&tenant)) {
            tenant.last_active = now;
        }
        drop(state);
        self.changed.notify_all();
    }

    /// The sink of a write: read progress feeds the write's estimate.
    fn observer(
        self: &Arc<Self>,
        key: &GraphKey,
        run: u64,
        tenant: Option<TenantId>,
        on_event: Option<EventSink>,
    ) -> EventSink {
        let inner = self.clone();
        let path = key.location.path.clone();
        Arc::new(move |event: &Event| {
            inner.deliver(tenant, on_event.as_ref(), event);
            if let Event::ReadProgress { phase, .. } = event {
                let now = inner.clock.now();
                let mut state = inner.lock();
                if let Some(running) = state.graphs.get_mut(&path).and_then(|graph| graph.run_mut(run)) {
                    if let Some(tracker) = &mut running.tracker {
                        tracker.update(event, now);
                    }
                    if *phase == Some(ReadPhase::Saving) {
                        running.saving_at.get_or_insert(now);
                    }
                }
                drop(state);
                inner.changed.notify_all();
            }
        })
    }

    /// Tell the tenants leasing the graph that a write or exclusive lease
    /// started.
    fn announce_busy(
        &self,
        key: &GraphKey,
        run: u64,
    ) {
        let file_size = key.file_size();
        let event = {
            let mut state = self.lock();
            let now = self.clock.now();
            let rates = state.rates.get(&key.location.path).copied().unwrap_or_default();
            let State {
                tenants, graphs, ..
            } = &mut *state;
            let Some(graph) = graphs.get_mut(&key.location.path) else { return };
            let Some(running) = graph.run_mut(run) else { return };
            let (eta, _) = running.estimate(now, &rates, file_size);
            let tenant = running.tenant;
            let event = Event::GraphBusy {
                graph: key.location.name.clone(),
                holder: holder_of(tenants, tenant, running.request),
                eta_ms: eta.map(millis),
            };
            (event, tenant)
        };
        if let Some(sink) = &self.events {
            sink(&event.0);
        }
        self.broadcast(&event.0, event.1);
    }

    fn execute(
        self: &Arc<Self>,
        caller: Caller,
        request: Request,
        opts: &ExecOptions,
    ) -> Result<Response, ApiError> {
        let tenant = self.begin(caller)?;
        let _active = Active(self, tenant);
        let Some(graph) = request.command.graph().map(str::to_string) else {
            return Ok(self.session.execute(request));
        };
        let key = self.key(&graph)?;
        let id = request.id;
        let access = Access::of(&request.command);
        if let Command::Close { save, .. } = request.command {
            let saved = self.close(tenant, &key, save, id, opts)?;
            return Ok(Response::from_result(id, Ok(CommandResult::Closed {
                graph: key.location.name,
                saved,
            })));
        }
        let needs_load = matches!(
            request.command,
            Command::Search { .. }
                | Command::Vertex { .. }
                | Command::Inputs { .. }
                | Command::Validate { .. }
                | Command::Render { .. }
                | Command::Export { .. }
                | Command::Read { .. }
                | Command::Save { .. }
        );
        if access == Access::Query {
            let run = self.admit_query(tenant, &key, LeaseAction::Implicit, id, opts)?;
            let mut guard = RunGuard::new(self, &key, run, tenant);
            if needs_load {
                self.ensure_loaded(tenant, &key, run, id, opts)?;
            }
            let response = self.session.execute(request);
            guard.loaded = Some(self.session.is_open(&key.location));
            return Ok(response);
        }
        let (cost, plan) = Cost::of(&request.command);
        let run = self.queue_write(tenant, &key, access, cost, plan, None, id, opts)?;
        let mut guard = RunGuard::new(self, &key, run, tenant);
        if let Some(tenant) = tenant {
            let mut state = self.lock();
            let now = self.clock.now();
            if let Some(graph) = state.graphs.get_mut(&key.location.path) {
                graph.leases.entry(tenant).or_insert(Lease {
                    mode: LeaseMode::Shared,
                    pinned: false,
                    expires_at: None,
                    last_used: now,
                });
            }
        }
        self.announce_busy(&key, run);
        if needs_load {
            self.ensure_loaded(tenant, &key, run, id, opts)?;
        }
        let delete = matches!(request.command, Command::Delete { .. });
        let observer = self.observer(&key, run, tenant, opts.on_event.clone());
        let response = self.session.execute_observed(request, observer);
        guard.loaded = Some(self.session.is_open(&key.location));
        if let Outcome::Ok(CommandResult::Read(report)) = &response.outcome {
            let chars = report.inputs.iter().map(|input| input.chars).sum();
            guard.read = Some((chars, report.saved.as_ref().map(|saved| saved.bytes)));
        }
        guard.removed = delete && response.is_ok();
        Ok(response)
    }

    fn close(
        &self,
        tenant: Option<TenantId>,
        key: &GraphKey,
        save: bool,
        request: Option<u64>,
        opts: &ExecOptions,
    ) -> Result<Option<SaveReport>, ApiError> {
        let run = self.queue_write(tenant, key, Access::Close, Cost::Save, None, None, request, opts)?;
        let mut guard = RunGuard::new(self, key, run, tenant);
        let start = self.clock.now();
        let result = self.session.unload(&key.reference, save);
        let elapsed = self.clock.now().saturating_duration_since(start);
        guard.loaded = Some(self.session.is_open(&key.location));
        if let Ok(saved) = &result {
            guard.removed = true;
            guard.saved = saved.as_ref().map(|saved| (elapsed, saved.bytes));
        }
        result
    }

    fn lease(
        &self,
        tenant: TenantId,
        graph: &str,
        mode: LeaseMode,
        ttl_ms: Option<u64>,
        opts: &ExecOptions,
    ) -> Result<ControlReply, ApiError> {
        let key = self.key(graph)?;
        if !key.location.path.is_file() {
            return Err(ApiError::GraphNotFound {
                graph: key.location.name,
            });
        }
        let tenant = self.begin(Caller::Tenant(tenant))?.expect("a tenant");
        let _active = Active(self, Some(tenant));
        let (now, channel_open, lease_idle, holds_exclusive) = {
            let state = self.lock();
            let holds = state
                .graphs
                .get(&key.location.path)
                .and_then(|graph| graph.leases.get(&tenant))
                .is_some_and(|lease| lease.mode == LeaseMode::Exclusive);
            let open = state.tenants.get(&tenant).is_some_and(|t| !t.channels.is_empty());
            (self.clock.now(), open, state.timing.lease_idle, holds)
        };
        let cap = millis(lease_idle);
        let (ttl_ms, capped) = match (channel_open, ttl_ms) {
            (true, ttl) => (ttl, false),
            (false, Some(ttl)) if ttl <= cap => (Some(ttl), false),
            (false, _) => (Some(cap), true),
        };
        let lease = Lease {
            mode,
            pinned: true,
            expires_at: ttl_ms.map(|ms| now + Duration::from_millis(ms)),
            last_used: now,
        };
        let id = None;
        let run = if mode == LeaseMode::Exclusive && !holds_exclusive {
            let run = self.queue_write(Some(tenant), &key, Access::Upgrade, Cost::Unknown, None, Some(lease), id, opts)?;
            self.announce_busy(&key, run);
            run
        } else {
            self.admit_query(Some(tenant), &key, LeaseAction::Pin(lease), id, opts)?
        };
        let mut guard = RunGuard::new(self, &key, run, Some(tenant));
        self.ensure_loaded(Some(tenant), &key, run, id, opts)?;
        guard.loaded = Some(self.session.is_open(&key.location));
        Ok(ControlReply::Lease {
            graph: key.location.name,
            mode,
            pinned: true,
            ttl_ms,
            capped,
        })
    }

    fn load(
        &self,
        caller: Caller,
        graph: &str,
        opts: &ExecOptions,
    ) -> Result<ControlReply, ApiError> {
        let key = self.key(graph)?;
        if !key.location.path.is_file() {
            return Err(ApiError::GraphNotFound {
                graph: key.location.name,
            });
        }
        let tenant = self.begin(caller)?;
        let _active = Active(self, tenant);
        let run = self.admit_query(tenant, &key, LeaseAction::None, None, opts)?;
        let mut guard = RunGuard::new(self, &key, run, tenant);
        self.ensure_loaded(tenant, &key, run, None, opts)?;
        guard.loaded = Some(self.session.is_open(&key.location));
        Ok(ControlReply::Loaded {
            graph: key.location.name,
        })
    }

    fn reap(&self) -> Reaped {
        let (tenants, idle) = {
            let mut state = self.lock();
            let now = self.clock.now();
            let tenants = self.sweep(&mut state, now);
            let graph_idle = state.timing.graph_idle;
            let mut idle = Vec::new();
            for graph in state.graphs.values_mut() {
                let unused = graph.loaded
                    && graph.leases.is_empty()
                    && graph.running.is_empty()
                    && graph.queue.is_empty()
                    && graph.loading.is_none()
                    && graph.closing.is_none()
                    && !graph.unloading
                    && now.saturating_duration_since(graph.last_used) >= graph_idle;
                if unused {
                    graph.unloading = true;
                    idle.push(graph.key.clone());
                }
            }
            (tenants, idle)
        };
        let mut unloaded = Vec::new();
        let mut failed = Vec::new();
        for key in idle {
            let start = self.clock.now();
            let result = self.session.unload(&key.reference, true);
            let elapsed = self.clock.now().saturating_duration_since(start);
            let loaded = self.session.is_open(&key.location);
            let mut state = self.lock();
            if let Ok(Some(saved)) = &result
                && elapsed > Duration::ZERO
            {
                state.rates.entry(key.location.path.clone()).or_default().save =
                    Some(saved.bytes as f64 / elapsed.as_secs_f64());
            }
            if let Some(graph) = state.graphs.get_mut(&key.location.path) {
                graph.unloading = false;
                graph.loaded = loaded;
            }
            drop(state);
            self.changed.notify_all();
            match result {
                Err(err) => failed.push((key.location.name, ErrorResponse::from(&err))),
                Ok(_) if !loaded => unloaded.push(key.location.name),
                Ok(_) => {},
            }
        }
        Reaped {
            tenants,
            unloaded,
            failed,
        }
    }

    fn graph_status(&self) -> Vec<GraphStatus> {
        let mut graphs = {
            let mut state = self.lock();
            let now = self.clock.now();
            self.sweep(&mut state, now);
            let timing = state.timing.clone();
            let State {
                tenants, graphs, ..
            } = &mut *state;
            graphs
                .values_mut()
                .map(|graph| {
                    let file_size = graph.key.file_size();
                    let leases = graph
                        .leases
                        .iter()
                        .filter_map(|(id, lease)| {
                            let tenant = tenants.get(id)?;
                            let idle = now.saturating_duration_since(lease.last_used);
                            let left = match (lease.mode, lease.pinned) {
                                (LeaseMode::Exclusive, _) => Some(timing.exclusive_idle.saturating_sub(idle)),
                                (LeaseMode::Shared, false) => Some(timing.lease_idle.saturating_sub(idle)),
                                (LeaseMode::Shared, true) => None,
                            };
                            let ttl = lease.expires_at.map(|at| at.saturating_duration_since(now));
                            let expires = match (left, ttl) {
                                (Some(a), Some(b)) => Some(a.min(b)),
                                (a, b) => a.or(b),
                            };
                            Some(LeaseInfo {
                                public_id: tenant.public_id.clone(),
                                name: tenant.name.clone(),
                                mode: lease.mode,
                                pinned: lease.pinned,
                                idle_ms: millis(idle),
                                expires_in_ms: expires.map(millis),
                            })
                        })
                        .collect();
                    let running = graph.writer.and_then(|writer| {
                        let run = graph.running.iter().find(|run| run.id == writer)?;
                        Some(holder_of(tenants, run.tenant, run.request))
                    });
                    let queue = graph
                        .queue
                        .iter()
                        .map(|ticket| {
                            let pending = ticket.pending.clone();
                            QueueEntry {
                                position: pending.as_ref().map_or(0, |p| p.position),
                                reason: pending.as_ref().map_or(WaitReason::WriterQueue, |p| p.reason),
                                waiter: holder_of(tenants, ticket.tenant, ticket.request),
                                eta_ms: pending.and_then(|p| p.eta).map(millis),
                                since: ticket.since,
                            }
                        })
                        .collect();
                    (graph.key.clone(), GraphStatus {
                        graph: graph.name().to_string(),
                        loaded: graph.loaded,
                        file_size,
                        vertex_count: None,
                        leases,
                        idle_ms: millis(now.saturating_duration_since(graph.last_used)),
                        running,
                        queue,
                    })
                })
                .collect::<Vec<_>>()
        };
        for (key, status) in &mut graphs {
            status.vertex_count = self.session.open_vertex_count(&key.location);
            status.loaded = status.vertex_count.is_some();
            status.leases.sort_by(|a, b| a.public_id.cmp(&b.public_id));
        }
        let mut graphs: Vec<GraphStatus> = graphs.into_iter().map(|(_, status)| status).collect();
        graphs.sort_by(|a, b| a.graph.cmp(&b.graph));
        graphs
    }
}

/// The id of a running request of `tenant` on the graph.
fn running_request(
    graph: &Graph,
    tenant: TenantId,
) -> Option<u64> {
    graph
        .running
        .iter()
        .find(|run| run.tenant == Some(tenant))
        .and_then(|run| run.request)
}

/// `bytes` random bytes as hex, from the OS where available.
fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    let filled = fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut buffer))
        .is_ok();
    if !filled {
        use std::hash::{
            BuildHasher,
            Hasher,
        };
        for chunk in buffer.chunks_mut(8) {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u128(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or_default(),
            );
            let value = hasher.finish().to_le_bytes();
            let len = chunk.len();
            chunk.copy_from_slice(&value[..len]);
        }
    }
    buffer.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            atomic::{
                AtomicBool,
                Ordering,
            },
            mpsc,
        },
        thread,
    };

    use super::*;
    use crate::{
        error::ErrorKind,
        progress::ETA_ANCHOR_TOLERANCE,
        store::{
            GraphStore,
            OpenMode,
        },
        types::{
            Input,
            SavePolicy,
            Split,
        },
    };

    /// Upper bound of every synchronization in these tests.
    const TIMEOUT: Duration = Duration::from_secs(30);
    const LEASE_IDLE: Duration = Duration::from_secs(600);
    const EXCLUSIVE_IDLE: Duration = Duration::from_secs(300);
    const GRAPH_IDLE: Duration = Duration::from_secs(60);

    /// Time that moves only when a test says so.
    struct ManualClock {
        base: Instant,
        offset: Mutex<Duration>,
    }

    impl ManualClock {
        fn advance(
            &self,
            by: Duration,
        ) {
            *self.offset.lock().unwrap() += by;
        }

        fn set(
            &self,
            offset: Duration,
        ) {
            *self.offset.lock().unwrap() = offset;
        }
    }

    impl Clock for ManualClock {
        fn now(&self) -> Instant {
            self.base + *self.offset.lock().unwrap()
        }

        fn unix_ms(&self) -> u64 {
            1_800_000_000_000 + millis(*self.offset.lock().unwrap())
        }
    }

    struct Fixture {
        dir: tempfile::TempDir,
        clock: Arc<ManualClock>,
        host: Host,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock {
            base: Instant::now(),
            offset: Mutex::new(Duration::ZERO),
        });
        let mut config = HostConfig::new(DaemonInfo {
            version: "0.0.0".into(),
            build_id: "test".into(),
            protocol: PROTOCOL_VERSION,
            pid: std::process::id(),
            started_at: 0,
        });
        config.timing = HostTiming {
            lease_idle: LEASE_IDLE,
            exclusive_idle: EXCLUSIVE_IDLE,
            graph_idle: GRAPH_IDLE,
            poll: Duration::from_millis(2),
            // The test clock stands still while a test waits for an event.
            wait_events: Duration::ZERO,
        };
        let host = Host::with_clock(SessionConfig::new(dir.path()), config, clock.clone());
        Fixture { dir, clock, host }
    }

    fn noop() -> EventSink {
        Arc::new(|_: &Event| {})
    }

    fn search(graph: &str) -> Command {
        Command::Search {
            graph: graph.into(),
            query: "ab".into(),
            view: Default::default(),
            limits: Default::default(),
        }
    }

    fn read(
        graph: &str,
        texts: &[String],
    ) -> Command {
        Command::Read {
            graph: graph.into(),
            inputs: texts
                .iter()
                .map(|text| Input::Text {
                    text: text.clone(),
                    label: None,
                })
                .collect(),
            split: Split::None,
            create: false,
            save: SavePolicy::Auto,
            steps: false,
        }
    }

    impl Fixture {
        fn tenant(
            &self,
            name: &str,
        ) -> (TenantId, Registration) {
            let registration = self.host.hello(name, TenantKind::Mcp, 1, PROTOCOL_VERSION).unwrap();
            (registration.tenant, registration)
        }

        fn run(
            &self,
            caller: Caller,
            command: Command,
        ) -> Result<CommandResult, ErrorResponse> {
            self.host.execute(caller, Request::new(command), &ExecOptions::default()).into_result()
        }

        fn create(
            &self,
            graph: &str,
        ) {
            self.run(Caller::Anonymous, Command::New { graph: graph.into(), overwrite: false }).unwrap();
            self.run(Caller::Anonymous, read(graph, &["abcabd".into()])).unwrap();
        }

        fn loaded(&self) -> Vec<String> {
            self.host.session().open_graphs()
        }

        fn leases(
            &self,
            graph: &str,
        ) -> Vec<LeaseInfo> {
            self.host
                .graph_status()
                .into_iter()
                .find(|status| status.graph == graph)
                .map(|status| status.leases)
                .unwrap_or_default()
        }

        fn lease(
            &self,
            tenant: TenantId,
            mode: LeaseMode,
        ) -> ControlReply {
            self.host.lease(tenant, "g", mode, None, &ExecOptions::default()).unwrap()
        }

        fn file_lock_free(
            &self,
            graph: &str,
        ) -> bool {
            GraphStore::new(self.dir.path()).open(graph, OpenMode::Exclusive).is_ok()
        }
    }

    /// The events of one request; tests wait for conditions on them.
    #[derive(Clone, Default)]
    struct Recorder(Arc<(Mutex<Vec<Event>>, Condvar)>);

    impl Recorder {
        fn opts(&self) -> ExecOptions {
            let recorder = self.clone();
            ExecOptions {
                wait_ms: None,
                on_event: Some(Arc::new(move |event: &Event| {
                    recorder.0.0.lock().unwrap().push(event.clone());
                    recorder.0.1.notify_all();
                })),
            }
        }

        /// The events once `done` holds for them.
        fn wait_for(
            &self,
            done: impl Fn(&[Event]) -> bool,
        ) -> Vec<Event> {
            let (events, changed) = &*self.0;
            let (events, timeout) = changed
                .wait_timeout_while(events.lock().unwrap(), TIMEOUT, |events| !done(events))
                .unwrap();
            assert!(!timeout.timed_out(), "{:?}", *events);
            events.clone()
        }

        fn events(&self) -> Vec<Event> {
            self.0.0.lock().unwrap().clone()
        }
    }

    fn waits(events: &[Event]) -> Vec<(WaitReason, usize, Option<u64>, Option<WaitHolder>)> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Wait {
                    reason,
                    position,
                    eta_ms,
                    holder,
                    ..
                } => Some((*reason, *position, *eta_ms, holder.clone())),
                _ => None,
            })
            .collect()
    }

    /// The last wait event ended with `wait_end`.
    fn ended(events: &[Event]) -> bool {
        let last_wait = events.iter().rposition(|e| matches!(e, Event::Wait { .. }));
        let end = events.iter().rposition(|e| matches!(e, Event::WaitEnd { .. }));
        matches!((last_wait, end), (Some(wait), Some(end)) if end > wait)
    }

    fn assert_eta(
        eta_ms: Option<u64>,
        expected: Duration,
    ) {
        let eta = eta_ms.expect("an estimate") as f64;
        let expected = millis(expected) as f64;
        assert!(
            (eta - expected).abs() <= ETA_ANCHOR_TOLERANCE * expected,
            "eta {eta} ms, expected {expected} ms"
        );
    }

    /// Holds a read at each of its progress events until the test lets it
    /// go on.
    struct Stepper {
        events: Mutex<mpsc::Receiver<Event>>,
        go: mpsc::Sender<()>,
        free: Arc<AtomicBool>,
        sink: EventSink,
    }

    fn stepper() -> Stepper {
        timed_stepper(None)
    }

    /// A stepper that also sets the test clock to the time the read
    /// reaches each event at `chars_per_sec`, so every progress sample lies
    /// on one rate (the host records an event after its sink returns).
    fn timed_stepper(clock: Option<(Arc<ManualClock>, u64)>) -> Stepper {
        let (events_tx, events) = mpsc::channel();
        let (go, go_rx) = mpsc::channel::<()>();
        let (events_tx, go_rx) = (Mutex::new(events_tx), Mutex::new(go_rx));
        let free = Arc::new(AtomicBool::new(false));
        let released = free.clone();
        let sink: EventSink = Arc::new(move |event: &Event| {
            let reading = matches!(event, Event::ReadProgress { phase: Some(ReadPhase::Reading) | None, .. });
            if !reading || released.load(Ordering::SeqCst) {
                return;
            }
            if let (Some((clock, rate)), Event::ReadProgress { request_chars: Some(chars), .. }) = (&clock, event) {
                clock.set(Duration::from_millis(*chars as u64 * 1000 / rate));
            }
            let _ = events_tx.lock().unwrap().send(event.clone());
            let _ = go_rx.lock().unwrap().recv();
        });
        Stepper {
            events: Mutex::new(events),
            go,
            free,
            sink,
        }
    }

    impl Stepper {
        fn opts(&self) -> ExecOptions {
            ExecOptions {
                wait_ms: None,
                on_event: Some(self.sink.clone()),
            }
        }

        /// The event the read is held at.
        fn next(&self) -> Event {
            self.events.lock().unwrap().recv_timeout(TIMEOUT).expect("a progress event")
        }

        /// Let the read go on to its next event.
        fn step(&self) -> Event {
            self.go.send(()).unwrap();
            self.next()
        }

        /// Let the read go on to the start of input `input`.
        fn step_to_input(
            &self,
            input: usize,
        ) -> Event {
            loop {
                let event = self.step();
                if matches!(event, Event::ReadProgress { input: i, chars: 0, .. } if i == input) {
                    return event;
                }
            }
        }

        fn finish(&self) {
            self.free.store(true, Ordering::SeqCst);
            let _ = self.go.send(());
        }

        /// Lets the read run free when dropped, so a failed assertion in a
        /// thread scope does not wait for a held read forever.
        fn release_on_drop(&self) -> Release<'_> {
            Release(self)
        }
    }

    struct Release<'a>(&'a Stepper);

    impl Drop for Release<'_> {
        fn drop(&mut self) {
            self.0.finish();
        }
    }

    /// §8 D2: two shared holders query concurrently while a read runs.
    #[test]
    fn shared_holders_query_while_a_read_runs() {
        let f = fixture();
        f.create("g");
        let (a, _) = f.tenant("a");
        let (b, _) = f.tenant("b");
        for tenant in [a, b] {
            f.lease(tenant, LeaseMode::Shared);
        }
        let stepper = stepper();
        thread::scope(|s| {
            let _release = stepper.release_on_drop();
            let reader = s.spawn(|| {
                f.host.execute(Caller::Tenant(a), Request::with_id(1, read("g", &["xy".repeat(100)])), &stepper.opts())
            });
            stepper.next();
            let f = &f;
            let queries: Vec<_> = [a, b]
                .into_iter()
                .map(|tenant| s.spawn(move || f.run(Caller::Tenant(tenant), search("g"))))
                .collect();
            for query in queries {
                query.join().unwrap().unwrap();
            }
            assert!(!reader.is_finished(), "the queries returned while the read runs");
            stepper.finish();
            assert!(reader.join().unwrap().is_ok());
        });
    }

    /// §8 D2: a queued read gets `wait` events following the running read's
    /// ETA, a third read is at position 2 with an estimate at least the
    /// second's, and estimates are absent until the running read reports
    /// progress (no read rate is measured yet); waits end with `wait_end`.
    #[test]
    fn queued_reads_wait_with_estimates_of_the_running_read() {
        let f = fixture();
        f.run(Caller::Anonymous, Command::New { graph: "g".into(), overwrite: false }).unwrap();
        let (a, a_reg) = f.tenant("a");
        let (b, _) = f.tenant("b");
        let (c, _) = f.tenant("c");
        // Four inputs of 200 chars at 40 chars per second of the test clock.
        let inputs: Vec<String> = ["ab", "cd", "ef", "gh"].iter().map(|pair| pair.repeat(100)).collect();
        let stepper = timed_stepper(Some((f.clock.clone(), 40)));
        let (b_events, c_events) = (Recorder::default(), Recorder::default());
        let latest_eta = |events: &[Event]| waits(events).last().and_then(|wait| wait.2);
        thread::scope(|s| {
            let _release = stepper.release_on_drop();
            let reader = s.spawn(|| f.host.execute(Caller::Tenant(a), Request::with_id(1, read("g", &inputs)), &stepper.opts()));
            stepper.next();
            let second = s.spawn(|| {
                f.host.execute(Caller::Tenant(b), Request::with_id(2, read("g", &["xyz".repeat(34)])), &b_events.opts())
            });
            let first = waits(&b_events.wait_for(|e| !waits(e).is_empty()))[0].clone();
            assert_eq!((first.0, first.1, first.2), (WaitReason::WriterQueue, 1, None));
            let holder = first.3.unwrap();
            assert_eq!((holder.public_id, holder.request), (Some(a_reg.public_id.clone()), Some(1)));
            let third = s.spawn(|| {
                f.host.execute(Caller::Tenant(c), Request::with_id(3, read("g", &["uvw".repeat(10)])), &c_events.opts())
            });
            let first = waits(&c_events.wait_for(|e| !waits(e).is_empty()))[0].clone();
            assert_eq!((first.1, first.2), (2, None));

            // Input 0 read: 200 of 800 chars in 5 s, 15 s left. The waits
            // follow the running read's estimate once it is recorded.
            stepper.step_to_input(1);
            let eta_b = latest_eta(&b_events.wait_for(|e| latest_eta(e) == Some(15_000)));
            assert_eta(eta_b, Duration::from_secs(15));
            // Behind it: 102 chars at the running read's 40 chars per second.
            let behind_b = |e: &[Event]| latest_eta(e).is_some_and(|eta| eta.abs_diff(17_550) <= 1000);
            let (_, position, eta_c, _) = waits(&c_events.wait_for(behind_b)).last().unwrap().clone();
            assert_eq!(position, 2);
            assert!(eta_c.unwrap() >= eta_b.unwrap(), "{eta_c:?} < {eta_b:?}");

            // Input 1 read: 400 of 800 chars in 10 s, 10 s left.
            stepper.step_to_input(2);
            let later = latest_eta(&b_events.wait_for(|e| latest_eta(e).is_some_and(|eta| eta < 15_000)));
            assert_eta(later, Duration::from_secs(10));

            stepper.finish();
            assert!(reader.join().unwrap().is_ok());
            assert!(second.join().unwrap().is_ok());
            assert!(third.join().unwrap().is_ok());
        });
        assert!(ended(&b_events.events()), "{:?}", b_events.events());
        assert!(ended(&c_events.events()), "{:?}", c_events.events());
    }

    /// §8 D2: `Busy` with the holder and an estimate while another tenant
    /// holds an exclusive lease; success after `release`.
    #[test]
    fn exclusive_leases_make_others_busy_until_released() {
        let f = fixture();
        f.create("g");
        let (a, a_reg) = f.tenant("a");
        let (b, _) = f.tenant("b");
        f.lease(a, LeaseMode::Exclusive);
        for command in [search("g"), read("g", &["zz".into()])] {
            let err = f.run(Caller::Tenant(b), command).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Locked);
            assert_eq!(err.holder.unwrap().public_id, Some(a_reg.public_id.clone()));
            assert_eq!(err.eta_ms, Some(millis(EXCLUSIVE_IDLE)));
        }
        f.run(Caller::Tenant(a), read("g", &["qq".into()])).unwrap();
        f.host.release(a, "g").unwrap();
        f.run(Caller::Tenant(b), search("g")).unwrap();
    }

    /// With `wait_ms` a request waits for another tenant's exclusive lease
    /// and runs after `release`, or gets `Busy` at its deadline.
    #[test]
    fn requests_with_wait_ms_wait_for_exclusive_leases() {
        let f = fixture();
        f.create("g");
        let (a, _) = f.tenant("a");
        let (b, _) = f.tenant("b");
        for released in [true, false] {
            f.lease(a, LeaseMode::Exclusive);
            let events = Recorder::default();
            let opts = ExecOptions {
                wait_ms: Some(10_000),
                ..events.opts()
            };
            thread::scope(|s| {
                let query = s.spawn(|| f.host.execute(Caller::Tenant(b), Request::with_id(4, search("g")), &opts));
                events.wait_for(|e| waits(e).iter().any(|w| w.0 == WaitReason::ExclusiveLease));
                if released {
                    f.host.release(a, "g").unwrap();
                    assert!(query.join().unwrap().is_ok());
                } else {
                    f.clock.advance(Duration::from_secs(10));
                    let err = query.join().unwrap().into_result().unwrap_err();
                    assert_eq!(err.kind, ErrorKind::Locked);
                    assert!(err.holder.is_some() && err.eta_ms.is_some());
                }
            });
            assert!(ended(&events.events()));
        }
    }

    /// §8 D2: an exclusive lease expires after `exclusive-idle`; a forced
    /// close before that is refused.
    #[test]
    fn exclusive_leases_expire_and_forced_closes_wait_for_it() {
        let f = fixture();
        f.create("g");
        let (a, _) = f.tenant("a");
        let (b, _) = f.tenant("b");
        f.host.open_channel(a, noop()).unwrap();
        f.lease(a, LeaseMode::Exclusive);
        f.clock.advance(EXCLUSIVE_IDLE - Duration::from_secs(1));
        let err = f.host.close(Caller::Tenant(b), "g", true, true, &ExecOptions::default()).unwrap_err();
        assert!(matches!(err, ApiError::Busy { eta_ms: Some(1000), .. }), "{err:?}");
        f.clock.advance(Duration::from_secs(1));
        f.host.close(Caller::Tenant(b), "g", true, true, &ExecOptions::default()).unwrap();
        assert!(f.loaded().is_empty() && f.leases("g").is_empty());
    }

    /// §8 D2: an implicit lease expires after `lease-idle` and the graph
    /// unloads; a pinned lease of a tenant with an open channel keeps its
    /// graph; without a channel the pinned lease is capped.
    #[test]
    fn implicit_leases_expire_and_pinned_leases_keep_graphs() {
        let f = fixture();
        f.create("g");
        f.create("h");
        let (a, _) = f.tenant("a");
        let (b, _) = f.tenant("b");
        let (c, _) = f.tenant("c");
        f.host.open_channel(a, noop()).unwrap();
        f.host.open_channel(b, noop()).unwrap();
        f.run(Caller::Tenant(a), search("h")).unwrap();
        assert!(!f.leases("h")[0].pinned);
        let pinned = f.host.lease(b, "g", LeaseMode::Shared, None, &ExecOptions::default()).unwrap();
        assert_eq!(pinned, ControlReply::Lease { graph: "g".into(), mode: LeaseMode::Shared, pinned: true, ttl_ms: None, capped: false });
        let capped = f.host.lease(c, "g", LeaseMode::Shared, None, &ExecOptions::default()).unwrap();
        assert_eq!(capped, ControlReply::Lease { graph: "g".into(), mode: LeaseMode::Shared, pinned: true, ttl_ms: Some(millis(LEASE_IDLE)), capped: true });

        f.clock.advance(LEASE_IDLE - Duration::from_secs(1));
        assert_eq!(f.host.reap().unloaded, Vec::<String>::new());
        assert_eq!(f.leases("h").len(), 1);
        f.clock.advance(Duration::from_secs(1) + GRAPH_IDLE);
        assert_eq!(f.host.reap().unloaded, ["h"]);
        assert!(f.leases("h").is_empty() && f.file_lock_free("h"));
        assert_eq!(f.loaded(), ["g"]);
        let leases = f.leases("g");
        assert_eq!(leases.len(), 1, "{leases:?}");
        assert_eq!(leases[0].name, "b");
    }

    /// §8 D2: a long-running request keeps its lease (and graph) alive.
    #[test]
    fn running_requests_keep_their_lease() {
        let f = fixture();
        f.create("g");
        let (a, _) = f.tenant("a");
        let stepper = stepper();
        thread::scope(|s| {
            let _release = stepper.release_on_drop();
            let reader = s.spawn(|| {
                f.host.execute(Caller::Tenant(a), Request::with_id(1, read("g", &["xy".repeat(100)])), &stepper.opts())
            });
            stepper.next();
            f.clock.advance(LEASE_IDLE + GRAPH_IDLE + EXCLUSIVE_IDLE);
            assert_eq!(f.host.reap(), Reaped::default());
            assert_eq!(f.leases("g").len(), 1);
            stepper.finish();
            assert!(reader.join().unwrap().is_ok());
        });
        assert_eq!(f.host.reap(), Reaped::default());
        assert_eq!(f.leases("g").len(), 1);
        f.clock.advance(LEASE_IDLE + GRAPH_IDLE);
        assert_eq!(f.host.reap().unloaded, ["g"]);
    }

    /// §8 D2: `close` lets running requests finish, gives queued writers
    /// `Closed`, and releases the file lock.
    #[test]
    fn close_finishes_running_requests_and_fails_queued_writers() {
        let f = fixture();
        f.create("g");
        let (a, _) = f.tenant("a");
        let (b, _) = f.tenant("b");
        let (c, _) = f.tenant("c");
        let stepper = stepper();
        let (closer, writer) = (Recorder::default(), Recorder::default());
        thread::scope(|s| {
            let _release = stepper.release_on_drop();
            let reader = s.spawn(|| {
                f.host.execute(Caller::Tenant(a), Request::with_id(1, read("g", &["xy".repeat(100)])), &stepper.opts())
            });
            stepper.next();
            let close = s.spawn(|| f.host.close(Caller::Tenant(b), "g", true, false, &closer.opts()));
            closer.wait_for(|e| waits(e).iter().any(|w| w.0 == WaitReason::WriterQueue));
            let queued = s.spawn(|| {
                f.host.execute(Caller::Tenant(c), Request::with_id(3, read("g", &["qq".into()])), &writer.opts())
            });
            let wait = waits(&writer.wait_for(|e| !waits(e).is_empty()))[0].clone();
            assert_eq!(wait.1, 2);
            stepper.finish();
            assert!(reader.join().unwrap().is_ok());
            assert!(matches!(close.join().unwrap(), Ok(ControlReply::Closed { .. })));
            assert_eq!(queued.join().unwrap().into_result().unwrap_err().kind, ErrorKind::Closed);
        });
        assert!(ended(&writer.events()) && ended(&closer.events()));
        assert!(f.loaded().is_empty());
        assert!(f.file_lock_free("g"));
        assert!(f.leases("g").is_empty());
    }

    /// §8 D2: `close` by a shared holder waits for another holder's running
    /// query (a lease-upgrade wait), refuses new requests meanwhile, and
    /// gets `Busy` while another tenant holds an exclusive lease.
    #[test]
    fn close_upgrades_after_running_queries() {
        let f = fixture();
        f.create("g");
        let (a, _) = f.tenant("a");
        let (b, b_reg) = f.tenant("b");
        let (c, _) = f.tenant("c");
        f.lease(a, LeaseMode::Shared);
        f.lease(b, LeaseMode::Shared);
        let key = f.host.inner.key("g").unwrap();
        let run = f.host.inner.admit_query(Some(b), &key, LeaseAction::Implicit, Some(7), &ExecOptions::default()).unwrap();
        let query = RunGuard::new(&f.host.inner, &key, run, Some(b));
        let closer = Recorder::default();
        thread::scope(|s| {
            let close = s.spawn(|| f.host.close(Caller::Tenant(a), "g", true, false, &closer.opts()));
            let wait = waits(&closer.wait_for(|e| !waits(e).is_empty()))[0].clone();
            assert_eq!(wait.0, WaitReason::LeaseUpgrade);
            assert_eq!(wait.3.unwrap().public_id, Some(b_reg.public_id.clone()));
            assert_eq!(f.run(Caller::Tenant(c), search("g")).unwrap_err().kind, ErrorKind::Closed);
            assert!(!close.is_finished());
            drop(query);
            assert!(matches!(close.join().unwrap(), Ok(ControlReply::Closed { .. })));
        });
        assert!(f.loaded().is_empty() && f.file_lock_free("g"));

        f.lease(b, LeaseMode::Exclusive);
        let err = f.host.close(Caller::Tenant(a), "g", true, false, &ExecOptions::default()).unwrap_err();
        match err {
            ApiError::Busy { holder, eta_ms, .. } => {
                assert_eq!(holder.unwrap().public_id, Some(b_reg.public_id));
                assert!(eta_ms.is_some());
            },
            other => panic!("{other:?}"),
        }
    }

    /// §8 D2: one-shot callers close without taking a lease first.
    #[test]
    fn one_shot_callers_close_without_a_lease() {
        let f = fixture();
        f.create("g");
        f.create("h");
        f.run(Caller::Anonymous, search("g")).unwrap();
        let closed = f.host.close(Caller::Anonymous, "g", true, false, &ExecOptions::default()).unwrap();
        assert!(matches!(closed, ControlReply::Closed { graph, .. } if graph == "g"));
        let closed = f.run(Caller::Anonymous, Command::Close { graph: "h".into(), save: true }).unwrap();
        assert!(matches!(closed, CommandResult::Closed { graph, .. } if graph == "h"));
        assert!(f.loaded().is_empty() && f.file_lock_free("g") && f.file_lock_free("h"));
        f.run(Caller::Anonymous, search("g")).unwrap();
        assert_eq!(f.loaded(), ["g"]);
    }

    /// §8 D2: a tenant whose channel closed lives until `lease-idle`
    /// without requests, a reconnected channel keeps it, and an ended
    /// tenant's secret gets `UnknownTenant`.
    #[test]
    fn tenants_live_while_their_channel_is_open_or_they_are_active() {
        let f = fixture();
        f.create("g");
        let (a, a_reg) = f.tenant("a");
        let channel = f.host.open_channel(a, noop()).unwrap();
        f.lease(a, LeaseMode::Shared);
        f.host.close_channel(a, channel);
        f.clock.advance(LEASE_IDLE - Duration::from_secs(1));
        assert!(f.host.reap().tenants.is_empty());
        let channel = f.host.open_channel(a, noop()).unwrap();
        f.clock.advance(LEASE_IDLE * 2);
        assert!(f.host.reap().tenants.is_empty());
        assert_eq!(f.leases("g").len(), 1);
        assert_eq!(f.host.authenticate(a_reg.secret.expose()).unwrap(), a);

        f.host.close_channel(a, channel);
        f.clock.advance(LEASE_IDLE);
        assert_eq!(f.host.reap().tenants, [a_reg.public_id]);
        assert!(f.leases("g").is_empty());
        assert!(matches!(f.host.authenticate(a_reg.secret.expose()), Err(ApiError::UnknownTenant)));
        assert_eq!(f.run(Caller::Tenant(a), search("g")).unwrap_err().kind, ErrorKind::UnknownTenant);
    }

    /// §8 D2: a graph locked by another process gives `Locked` with that
    /// process's pid and no estimate.
    #[cfg(target_os = "linux")]
    #[test]
    fn locked_graphs_name_the_holding_process() {
        let f = fixture();
        let store = GraphStore::new(f.dir.path());
        drop(store.create("g", false).unwrap());
        let _held = store.open("g", OpenMode::Exclusive).unwrap();
        let err = f.run(Caller::Anonymous, search("g")).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Locked);
        assert_eq!(err.holder.and_then(|holder| holder.pid), Some(std::process::id()));
        assert_eq!(err.eta_ms, None);
    }
}
