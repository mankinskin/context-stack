//! The coordination state under `Inner::state`: tenants, leases, graphs
//! with their running requests and queues.

use std::{
    collections::{
        HashMap,
        VecDeque,
    },
    fs,
    path::PathBuf,
    time::{
        Duration,
        Instant,
    },
};

use super::{
    Inner,
    TenantId,
    clock::HostTiming,
    cost::{
        Access,
        Cost,
        Rates,
    },
    wait::Pending,
    work_tracker::WorkTracker,
};
use context_api::{
    control::{
        LeaseMode,
        TenantKind,
        WaitHolder,
    },
    event::EventSink,
    progress::{
        ProgressTracker,
        ReadPlan,
    },
};

use crate::store::GraphLocation;
use crate::work::{
    Models,
    Work,
};

pub(super) struct Tenant {
    pub(super) secret: String,
    pub(super) public_id: String,
    pub(super) name: String,
    pub(super) kind: TenantKind,
    pub(super) pid: u32,
    pub(super) channels: HashMap<u64, EventSink>,
    pub(super) last_active: Instant,
    /// Calls in progress (running or waiting).
    pub(super) active: usize,
}

impl Tenant {
    pub(super) fn alive(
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
pub(super) struct Lease {
    pub(super) mode: LeaseMode,
    pub(super) pinned: bool,
    /// End of its ttl (set when the lease is granted).
    pub(super) expires_at: Option<Instant>,
    /// End of a pinned lease whose tenant's last event channel closed;
    /// removed when a channel opens again.
    pub(super) channel_cap: Option<Instant>,
    /// Grant or last request of the holder on the graph.
    pub(super) last_used: Instant,
}

impl Lease {
    pub(super) fn new(
        mode: LeaseMode,
        pinned: bool,
        now: Instant,
    ) -> Self {
        Self {
            mode,
            pinned,
            expires_at: None,
            channel_cap: None,
            last_used: now,
        }
    }

    /// The earlier of its ttl and its channel cap.
    pub(super) fn expiry(&self) -> Option<Instant> {
        match (self.expires_at, self.channel_cap) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Time left before the lease ends if its holder stays idle: the
    /// earlier of the idle limit of its kind (none for a pinned shared
    /// lease) and its expiry.
    pub(super) fn expires_in(
        &self,
        now: Instant,
        timing: &HostTiming,
    ) -> Option<Duration> {
        let idle = now.saturating_duration_since(self.last_used);
        let by_idle = match (self.mode, self.pinned) {
            (LeaseMode::Exclusive, _) => Some(timing.exclusive_idle.saturating_sub(idle)),
            (LeaseMode::Shared, false) => Some(timing.lease_idle.saturating_sub(idle)),
            (LeaseMode::Shared, true) => None,
        };
        let by_expiry = self.expiry().map(|at| at.saturating_duration_since(now));
        match (by_idle, by_expiry) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Whether the lease still holds; a holder with a running or queued
    /// request on the graph keeps every lease (checked by the caller).
    pub(super) fn valid(
        &self,
        now: Instant,
        timing: &HostTiming,
    ) -> bool {
        if self.expiry().is_some_and(|at| now >= at) {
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

pub(super) struct Ticket {
    pub(super) id: u64,
    pub(super) tenant: Option<TenantId>,
    pub(super) request: Option<u64>,
    pub(super) access: Access,
    pub(super) cost: Cost,
    pub(super) work: Work,
    pub(super) plan: Option<ReadPlan>,
    /// The lease an `Upgrade` grants.
    pub(super) lease: Option<Lease>,
    /// [`Graph::epoch`] at enqueueing.
    pub(super) epoch: u64,
    pub(super) since: u64,
    /// The latest wait computed for it (for `status`).
    pub(super) pending: Option<Pending>,
}

pub(super) struct Running {
    pub(super) id: u64,
    pub(super) tenant: Option<TenantId>,
    pub(super) request: Option<u64>,
    pub(super) access: Access,
    pub(super) started: Instant,
    pub(super) tracker: Option<ProgressTracker>,
    pub(super) work_tracker: WorkTracker,
    pub(super) saving_at: Option<Instant>,
    /// The caller's lease before this request pinned or upgraded it
    /// (restored if the request is rolled back).
    pub(super) replaced: Option<Lease>,
}

impl Running {
    /// Remaining time and the live read rate (chars per second).
    pub(super) fn estimate(
        &mut self,
        now: Instant,
        _rates: &Rates,
        _file_size: u64,
    ) -> (Option<Duration>, Option<f64>) {
        let mut live = None;
        if let Some(tracker) = &mut self.tracker {
            let snapshot = tracker.snapshot(now);
            let seconds = snapshot.elapsed.as_secs_f64();
            if snapshot.done > 0 && seconds > 0.0 {
                live = Some(snapshot.done as f64 / seconds);
            }
        }
        (Some(self.work_tracker.remaining(now)), live)
    }
}

/// The resolved graph a request is about.
#[derive(Debug, Clone)]
pub(super) struct GraphKey {
    pub(super) location: GraphLocation,
    /// The reference passed to the session.
    pub(super) reference: String,
}

impl GraphKey {
    pub(super) fn file_size(&self) -> u64 {
        fs::metadata(&self.location.path).map(|m| m.len()).unwrap_or(0)
    }
}

pub(super) struct Graph {
    pub(super) key: GraphKey,
    pub(super) loaded: bool,
    pub(super) leases: HashMap<TenantId, Lease>,
    pub(super) running: Vec<Running>,
    /// Id of the running write or exclusive operation (in `running`).
    pub(super) writer: Option<u64>,
    pub(super) queue: VecDeque<Ticket>,
    /// Run id of the request loading the graph, and since when.
    pub(super) loading: Option<(u64, Instant)>,
    /// Ticket id of a draining or running close.
    pub(super) closing: Option<u64>,
    /// Raised when a close commits (unloads): tickets queued before get
    /// `Closed`.
    pub(super) epoch: u64,
    pub(super) unloading: bool,
    pub(super) last_used: Instant,
}

impl Graph {
    pub(super) fn new(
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

    pub(super) fn name(&self) -> &str {
        &self.key.location.name
    }

    pub(super) fn idle(&self) -> bool {
        !self.loaded
            && self.leases.is_empty()
            && self.running.is_empty()
            && self.queue.is_empty()
            && self.loading.is_none()
            && self.closing.is_none()
            && !self.unloading
    }

    pub(super) fn run_mut(
        &mut self,
        id: u64,
    ) -> Option<&mut Running> {
        self.running.iter_mut().find(|run| run.id == id)
    }

    /// The tenant other than `me` holding an exclusive lease.
    pub(super) fn exclusive_holder(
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
    pub(super) fn writer_estimate(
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
    pub(super) fn lease_estimate(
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
        lease.expires_in(now, timing)
    }

    /// Remaining time of a close: the running write, then the save.
    pub(super) fn close_estimate(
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

    /// Tenant and request of the draining or running close.
    pub(super) fn closer(&self) -> Option<(Option<TenantId>, Option<u64>)> {
        let closing = self.closing?;
        let queued = self.queue.iter().find(|ticket| ticket.id == closing).map(|t| (t.tenant, t.request));
        queued.or_else(|| {
            self.running
                .iter()
                .find(|run| run.access == Access::Close)
                .map(|run| (run.tenant, run.request))
        })
    }

    /// Remove a ticket that will not run, and the close it started.
    pub(super) fn remove_ticket(
        &mut self,
        ticket: u64,
    ) {
        self.queue.retain(|t| t.id != ticket);
        if self.closing == Some(ticket) {
            self.closing = None;
        }
    }
}

/// What a [`Models`] set describes: a graph's file, or the store's listing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum ModelKey {
    Graph(PathBuf),
    Store,
}

impl ModelKey {
    pub(super) fn graph(path: &PathBuf) -> Self {
        Self::Graph(path.clone())
    }
}

pub(super) struct State {
    pub(super) timing: HostTiming,
    pub(super) next_id: u64,
    pub(super) tenants: HashMap<TenantId, Tenant>,
    pub(super) secrets: HashMap<String, TenantId>,
    pub(super) graphs: HashMap<PathBuf, Graph>,
    pub(super) rates: HashMap<PathBuf, Rates>,
    pub(super) models: HashMap<ModelKey, Models>,
    /// A shutdown stops admitting requests: new calls get
    /// `DaemonUnavailable`, while those in `calls` finish.
    pub(super) draining: bool,
    /// Host calls in progress (admitted before any drain), by id, with
    /// their tenant.
    pub(super) calls: HashMap<u64, Option<TenantId>>,
}

impl State {
    pub(super) fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

impl Inner {
    pub(super) fn with_running<R>(
        &self,
        key: &GraphKey,
        run: u64,
        f: impl FnOnce(&mut Running) -> R,
    ) -> Option<R> {
        let mut state = self.lock();
        state
            .graphs
            .get_mut(&key.location.path)
            .and_then(|graph| graph.run_mut(run))
            .map(f)
    }
}

pub(super) fn holder_of(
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

pub(super) fn millis(duration: Duration) -> u64 {
    duration.as_millis() as u64
}

/// The id of a running request of `tenant` on the graph.
pub(super) fn running_request(
    graph: &Graph,
    tenant: TenantId,
) -> Option<u64> {
    graph
        .running
        .iter()
        .find(|run| run.tenant == Some(tenant))
        .and_then(|run| run.request)
}
