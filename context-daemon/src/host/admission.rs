//! Admission of queries and of writes through the graph's FIFO queue.

use std::{
    path::PathBuf,
    time::{
        Duration,
        Instant,
    },
};

use crate::work::Work;

use super::{
    ExecOptions,
    Inner,
    TenantId,
    access::Access,
    guards::Admission,
    state::{
        GraphAccess,
        GraphKey,
        Lease,
        ModelKey,
        Running,
        State,
        Ticket,
        holder_of,
        millis,
    },
    wait::{
        Pending,
        Step,
        Waiter,
    },
    work_tracker::WorkTracker,
};
use context_api::{
    control::{
        LeaseMode,
        WaitReason,
    },
    error::ApiError,
};

/// What a query admission does with the caller's lease.
pub(super) enum LeaseAction {
    None,
    Implicit,
    Pin(Lease),
}

impl Inner {
    /// Admit a query (or a lease or load) on `key`: it runs concurrently
    /// with other queries and with a write.
    pub(super) fn admit_query(
        &self,
        tenant: Option<TenantId>,
        key: &GraphKey,
        action: LeaseAction,
        work: Option<Work>,
        request: Option<u64>,
        opts: &ExecOptions,
    ) -> Result<u64, ApiError> {
        let path = key.location.path.clone();
        let mut waiter = Waiter::new(self, key, tenant, request, opts);
        let admission = Admission::new(self, key, tenant, None, matches!(action, LeaseAction::Pin(_)));
        let mut action = Some(action);
        self.wait_until(
            &mut waiter,
            |state, now, patient| {
                let models = state.models.get(&ModelKey::graph(&path)).cloned().unwrap_or_default();
                let id = state.next_id();
                let State {
                    timing,
                    sessions: tenants,
                    access: graphs,
                    ..
                } = state;
                let graph = graphs.entry(path.clone()).or_insert_with(|| GraphAccess::new(key, now));
                if graph.closing.is_some() {
                    return Step::Fail(ApiError::Closed {
                        graph: graph.name().to_string(),
                        eta_ms: graph.close_estimate(now, &models).map(millis),
                    });
                }
                if let Some(unload) = &graph.unloading {
                    return Step::Wait(Pending {
                        reason: WaitReason::Closing,
                        holder: None,
                        position: 0,
                        eta: Some(unload.remaining(now)),
                    });
                }
                if let Some((holder, lease)) = graph.exclusive_holder(tenant) {
                    let (request, eta) = graph.lease_blocker(holder, &lease, now, timing);
                    let holder = holder_of(tenants, Some(holder), request);
                    if !patient {
                        return Step::Fail(ApiError::Busy {
                            graph: graph.name().to_string(),
                            holder: Some(holder),
                            eta_ms: eta.map(millis),
                            reason: Some(WaitReason::ExclusiveLease),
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
                    .writer()
                    .filter(|run| run.access.exclusive())
                    .map(|run| (run.tenant, run.request, run.work_tracker.remaining(now)));
                let draining = graph
                    .queue
                    .iter()
                    .find(|ticket| graph.exclusive_holder(ticket.tenant).is_none())
                    .filter(|ticket| graph.writer.is_none() && ticket.access.exclusive())
                    .map(|ticket| {
                        let drain = graph.drain_for(ticket.access, ticket.tenant, now)
                            .map_or(Duration::ZERO, |(_, eta)| eta);
                        let eta = drain.saturating_add(ticket.work.estimate(&models));
                        (ticket.tenant, ticket.request, eta)
                    });
                if let Some((other, request, eta)) = exclusive_run.or(draining)
                    && (other.is_none() || other != tenant)
                {
                    return Step::Wait(Pending {
                        reason: WaitReason::ExclusiveLease,
                        holder: Some(holder_of(tenants, other, request)),
                        position: 0,
                        eta: Some(eta),
                    });
                }
                let mut replaced = None;
                graph.last_used = now;
                if let Some(tenant) = tenant {
                    match action.take() {
                        Some(LeaseAction::Pin(lease)) => {
                            replaced = graph.leases.insert(tenant, lease);
                        },
                        Some(LeaseAction::Implicit) => {
                            graph
                                .leases
                                .entry(tenant)
                                .or_insert(Lease::new(LeaseMode::Shared, false, now))
                                .last_used = now;
                        },
                        _ => {},
                    }
                }
                let request_work = work.clone().unwrap_or_else(|| {
                    Work::single(crate::work::Phase::Running, crate::work::Kind::Open, 1.0)
                }).reconcile_load(graph.loaded);
                graph.running.push(Running {
                    id,
                    tenant,
                    request,
                    access: Access::Query,
                    work_tracker: WorkTracker::new(request_work, now, models),
                    replaced,
                });
                admission.grant(id);
                Step::Done(id)
            },
            |_| {},
        )?;
        Ok(admission.granted())
    }

    /// Queue a write, an exclusive operation or a lease upgrade on `key`
    /// and wait for its turn. Returns the run id.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn queue_write(
        &self,
        tenant: Option<TenantId>,
        key: &GraphKey,
        access: Access,
        work: Work,
        lease: Option<Lease>,
        request: Option<u64>,
        opts: &ExecOptions,
    ) -> Result<u64, ApiError> {
        let path = key.location.path.clone();
        let rollback = lease.is_some();
        let ticket = {
            let mut state = self.lock();
            let now = self.clock.now();
            self.sweep(&mut state, now);
            if let Some(tenant) = tenant {
                let queued = state
                    .access
                    .values()
                    .flat_map(|graph| graph.queue.iter())
                    .filter(|ticket| ticket.tenant == Some(tenant))
                    .count();
                if queued >= self.max_queued {
                    return Err(ApiError::Busy {
                        graph: key.location.name.clone(),
                        holder: None,
                        eta_ms: None,
                        reason: Some(WaitReason::WriterQueue),
                    });
                }
            }
            let id = state.next_id();
            let since = self.clock.unix_ms();
            let models = state.models.get(&ModelKey::graph(&path)).cloned().unwrap_or_default();
            let graph = state.access.entry(path.clone()).or_insert_with(|| GraphAccess::new(key, now));
            if graph.closing.is_some() {
                return Err(ApiError::Closed {
                    graph: graph.name().to_string(),
                    eta_ms: graph.close_estimate(now, &models).map(millis),
                });
            }
            graph.queue.push_back(Ticket {
                id,
                tenant,
                request,
                access,
                work,
                lease,
                epoch: graph.epoch,
                since,
                pending: None,
            });
            id
        };
        let admission = Admission::new(self, key, tenant, Some(ticket), rollback);
        let mut waiter = Waiter::new(self, key, tenant, request, opts);
        self.wait_until(
            &mut waiter,
            |state, now, patient| {
                let step = self.ticket_step(state, &path, ticket, now, patient);
                if let Step::Done(run) = &step {
                    admission.grant(*run);
                }
                step
            },
            |state| {
                if let Some(graph) = state.access.get_mut(&path) {
                    graph.remove_ticket(ticket);
                }
            },
        )?;
        Ok(admission.granted())
    }

    fn ticket_step(
        &self,
        state: &mut State,
        path: &PathBuf,
        ticket: u64,
        now: Instant,
        patient: bool,
    ) -> Step<u64> {
        let models = state.models.get(&ModelKey::graph(path)).cloned().unwrap_or_default();
        let id = state.next_id();
        let State {
            timing,
            sessions: tenants,
            access: graphs,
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
        let holds_close = graph.closing == Some(ticket);
        if epoch != graph.epoch && !holds_close {
            return Step::Fail(ApiError::Closed {
                graph: graph.name().to_string(),
                eta_ms: graph.close_estimate(now, &models).map(millis),
            });
        }
        if graph.closing.is_some() && !holds_close {
            // It fails if the close commits, and goes on if the close fails.
            let holder = graph.closer().map(|(tenant, request)| holder_of(tenants, tenant, request));
            let eta = graph.close_estimate(now, &models);
            return self.pending(graph, index, Pending {
                reason: WaitReason::Closing,
                holder,
                position: 0,
                eta,
            });
        }
        if let Some(unload) = &graph.unloading {
            return self.pending(graph, index, Pending {
                reason: WaitReason::Closing,
                holder: None,
                position: 0,
                eta: Some(unload.remaining(now)),
            });
        }
        if let Some((holder, lease)) = graph.exclusive_holder(me) {
            let (request, eta) = graph.lease_blocker(holder, &lease, now, timing);
            let holder = holder_of(tenants, Some(holder), request);
            if !patient {
                return Step::Fail(ApiError::Busy {
                    graph: graph.name().to_string(),
                    holder: Some(holder),
                    eta_ms: eta.map(millis),
                    reason: Some(WaitReason::ExclusiveLease),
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
        let writer = graph.writer();
        if writer.is_some() || !ahead.is_empty() {
            let writer_eta = writer.map_or(Duration::ZERO, |run| run.work_tracker.remaining(now));
            let eta = ahead.iter().fold(writer_eta, |eta, &i| {
                let ticket = &graph.queue[i];
                let drain = graph.drain_for(ticket.access, ticket.tenant, now)
                    .map_or(Duration::ZERO, |(_, eta)| eta);
                eta.max(drain).saturating_add(ticket.work.estimate(&models))
            });
            // An exclusive request also waits for the running queries.
            let eta = graph.drain_for(access, me, now)
                .map_or(eta, |(_, drain)| eta.max(drain));
            let holder = match writer {
                Some(run) => Some(holder_of(tenants, run.tenant, run.request)),
                None => ahead
                    .first()
                    .map(|&i| holder_of(tenants, graph.queue[i].tenant, graph.queue[i].request)),
            };
            return self.pending(graph, index, Pending {
                reason: WaitReason::WriterQueue,
                holder,
                position: usize::from(writer.is_some()) + ahead.len(),
                eta: Some(eta),
            });
        }
        if access.exclusive() {
            if access == Access::Close && graph.closing.is_none() {
                // From here on, no request starts; queued ones wait for the
                // close to commit (and then fail) or to fail.
                graph.closing = Some(ticket);
                self.changed.notify_all();
            }
            let blocking = graph.drain_for(access, me, now);
            if let Some((run, eta)) = blocking {
                let holder = holder_of(tenants, run.tenant, run.request);
                return self.pending(graph, index, Pending {
                    reason: WaitReason::LeaseUpgrade,
                    holder: Some(holder),
                    position: 0,
                    eta: Some(eta),
                });
            }
        }
        let ticket = graph.queue.remove(index).expect("index is valid");
        let mut replaced = None;
        if let (Some(tenant), Some(mut lease)) = (me, ticket.lease) {
            lease.last_used = now;
            replaced = graph.leases.insert(tenant, lease);
        }
        graph.running.push(Running {
            id,
            tenant: me,
            request: ticket.request,
            access,
            work_tracker: WorkTracker::new(ticket.work.reconcile_load(graph.loaded), now, models),
            replaced,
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
        graph: &mut GraphAccess,
        index: usize,
        pending: Pending,
    ) -> Step<T> {
        graph.queue[index].pending = Some(pending.clone());
        Step::Wait(pending)
    }
}
