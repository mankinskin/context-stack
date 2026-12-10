//! The host mutex guards calls, sessions, graph admission (leases, running
//! requests, queues and lifecycle), and the current model snapshots.
//! Each request mutex guards only its work tracker; a telemetry record never
//! needs the host mutex. Each tenant channel mutex guards legacy event
//! subscriptions, which may change during a request. The host can take either
//! local lock, but neither can take the host lock or call a client sink.

use std::{
    collections::{
        HashMap,
        VecDeque,
    },
    fs,
    path::PathBuf,
    sync::{
        Arc,
        Mutex,
        MutexGuard,
    },
    time::{
        Duration,
        Instant,
    },
};

use super::{
    Inner,
    TenantId,
    access::Access,
    clock::HostTiming,
    progress::{
        RequestProgress,
        assert_no_request_lock,
    },
    wait::Pending,
};
use context_api::{
    control::{
        LeaseMode,
        TenantKind,
        WaitHolder,
        WaitReason,
    },
    util::sync::lock,
};
use super::delivery::EventChannel;

use crate::store::GraphLocation;
use crate::work::{
    Models,
    Work,
};

pub(super) type Channels = Arc<Mutex<HashMap<u64, EventChannel>>>;

pub(super) struct TenantSession {
    pub(super) secret: String,
    pub(super) public_id: String,
    pub(super) name: String,
    pub(super) kind: TenantKind,
    pub(super) pid: u32,
    pub(super) channels: Channels,
    pub(super) last_active: Instant,
    /// Calls in progress (running or waiting).
    pub(super) active: usize,
}

impl TenantSession {
    pub(super) fn alive(
        &self,
        now: Instant,
        timing: &HostTiming,
    ) -> bool {
        !lock(&self.channels).is_empty()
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
    pub(super) work: Work,
    /// The lease an `Upgrade` grants.
    pub(super) lease: Option<Lease>,
    /// [`GraphAccess::epoch`] at enqueueing.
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
    pub(super) progress: RequestProgress,
    /// The caller's lease before this request pinned or upgraded it
    /// (restored if the request is rolled back).
    pub(super) replaced: Option<Lease>,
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

pub(super) struct GraphAccess {
    pub(super) key: GraphKey,
    pub(super) loaded: bool,
    pub(super) leases: HashMap<TenantId, Lease>,
    pub(super) running: Vec<Running>,
    /// Id of the running write or exclusive operation (in `running`).
    pub(super) writer: Option<u64>,
    pub(super) queue: VecDeque<Ticket>,
    /// Run id of the request loading the graph.
    pub(super) loading: Option<u64>,
    /// Ticket id of a draining or running close.
    pub(super) closing: Option<u64>,
    /// Raised when a close commits (unloads): tickets queued before get
    /// `Closed`.
    pub(super) epoch: u64,
    /// The reaper's unload, if any.
    pub(super) unloading: Option<RequestProgress>,
    pub(super) last_used: Instant,
}

impl GraphAccess {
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
            unloading: None,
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
            && self.unloading.is_none()
    }

    pub(super) fn run(
        &self,
        id: u64,
    ) -> Option<&Running> {
        self.running.iter().find(|run| run.id == id)
    }

    pub(super) fn writer(&self) -> Option<&Running> {
        self.writer.and_then(|id| self.run(id))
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

    /// Requests drain in parallel; the last one determines the wait.
    fn last_to_finish(
        &self,
        now: Instant,
        mut matches: impl FnMut(&Running) -> bool,
    ) -> Option<(&Running, Duration)> {
        self.running.iter()
            .filter(|run| matches(run))
            .map(|run| (run, run.progress.remaining_at(now)))
            .max_by_key(|&(_, eta)| eta)
    }

    pub(super) fn drain_for(
        &self,
        access: Access,
        tenant: Option<TenantId>,
        now: Instant,
    ) -> Option<(&Running, Duration)> {
        if !access.exclusive() {
            return None;
        }
        self.last_to_finish(now, |run| {
            access != Access::Upgrade || run.tenant.is_none() || run.tenant != tenant
        })
    }

    /// How long the exclusive lease of `holder` may still block others.
    pub(super) fn lease_blocker(
        &self,
        holder: TenantId,
        lease: &Lease,
        now: Instant,
        timing: &HostTiming,
    ) -> (Option<u64>, Option<Duration>) {
        self.last_to_finish(now, |run| run.tenant == Some(holder))
            .map_or_else(|| (None, lease.expires_in(now, timing)), |(run, eta)| (run.request, Some(eta)))
    }

    /// A close either runs or waits for all running requests to drain.
    pub(super) fn close_estimate(
        &self,
        now: Instant,
        models: &Models,
    ) -> Option<Duration> {
        if let Some(run) = self.writer().filter(|run| run.access == Access::Close) {
            return Some(run.progress.remaining_at(now));
        }
        let closing = self.closing?;
        let ticket = self.queue.iter().find(|ticket| ticket.id == closing)?;
        let drain = self.drain_for(Access::Close, ticket.tenant, now)
            .map_or(Duration::ZERO, |(_, eta)| eta);
        Some(drain.saturating_add(ticket.work.estimate(models)))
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
    pub(super) sessions: HashMap<TenantId, TenantSession>,
    pub(super) secrets: HashMap<String, TenantId>,
    pub(super) access: HashMap<PathBuf, GraphAccess>,
    pub(super) models: HashMap<ModelKey, Arc<Models>>,
    /// A shutdown stops admitting requests: new calls get
    /// `DaemonUnavailable`, while those in `calls` finish.
    pub(super) draining: bool,
    /// Host calls in progress (admitted before any drain), by id, with
    /// their tenant.
    pub(super) calls: HashMap<u64, Option<TenantId>>,
    pub(super) blocked: HashMap<u64, super::timer::BlockedEntry>,
}

impl State {
    pub(super) fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

impl Inner {
    pub(super) fn lock(&self) -> MutexGuard<'_, State> {
        assert_no_request_lock();
        lock(&self.state)
    }
}

pub(super) fn holder_of(
    sessions: &HashMap<TenantId, TenantSession>,
    tenant: Option<TenantId>,
    request: Option<u64>,
) -> WaitHolder {
    let tenant = tenant.and_then(|id| sessions.get(&id));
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

impl GraphAccess {
    /// An exclusive operation of another caller runs or drains.
    pub(super) fn exclusive_operation(
        &self,
        tenant: Option<TenantId>,
        models: &Models,
        now: Instant,
    ) -> Option<(Option<TenantId>, Option<u64>, Duration)> {
        let blocker = if let Some(writer) = self.writer() {
            writer.access.exclusive()
                .then(|| (writer.tenant, writer.request, writer.progress.remaining_at(now)))
        } else {
            self.queue.iter()
                .find(|ticket| self.exclusive_holder(ticket.tenant).is_none())
                .filter(|ticket| ticket.access.exclusive())
                .map(|ticket| {
                    let drain = self.drain_for(ticket.access, ticket.tenant, now)
                        .map_or(Duration::ZERO, |(_, eta)| eta);
                    (ticket.tenant, ticket.request, drain.saturating_add(ticket.work.estimate(models)))
                })
        };
        blocker.filter(|(other, _, _)| other.is_none() || *other != tenant)
    }

    pub(super) fn writers_ahead(
        &self,
        index: usize,
    ) -> Vec<usize> {
        (0..index).filter(|&i| self.exclusive_holder(self.queue[i].tenant).is_none()).collect()
    }

    pub(super) fn writer_pending(
        &self,
        index: usize,
        ahead: Vec<usize>,
        tenants: &HashMap<TenantId, TenantSession>,
        models: &Models,
        now: Instant,
    ) -> Option<Pending> {
        let writer = self.writer();
        if writer.is_none() && ahead.is_empty() {
            return None;
        }
        let writer_eta = writer.map_or(Duration::ZERO, |run| run.progress.remaining_at(now));
        let eta = ahead.iter().fold(writer_eta, |eta, &i| {
            let ticket = &self.queue[i];
            let drain = self.drain_for(ticket.access, ticket.tenant, now)
                .map_or(Duration::ZERO, |(_, eta)| eta);
            eta.max(drain).saturating_add(ticket.work.estimate(models))
        });
        let ticket = &self.queue[index];
        let eta = self.drain_for(ticket.access, ticket.tenant, now)
            .map_or(eta, |(_, drain)| eta.max(drain));
        let holder = if let Some(run) = writer {
            Some(holder_of(tenants, run.tenant, run.request))
        } else {
            ahead.first().map(|&i| holder_of(tenants, self.queue[i].tenant, self.queue[i].request))
        };
        Some(Pending {
            reason: WaitReason::WriterQueue,
            holder,
            position: usize::from(writer.is_some()) + ahead.len(),
            eta: Some(eta),
        })
    }
}
