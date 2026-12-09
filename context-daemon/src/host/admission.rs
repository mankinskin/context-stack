//! Admission of queries and of writes through the graph's FIFO queue.

use crate::work::{Work, WorkTracker};
use std::{path::PathBuf, time::Instant};

use super::{
    ExecOptions, Inner, TenantId,
    cost::{Access, Cost},
    guards::Admission,
    state::{Graph, GraphKey, Lease, Running, State, Ticket, holder_of, millis, running_request},
    wait::{Pending, Step, Waiter},
};
use context_api::{
    control::{LeaseMode, WaitReason},
    error::ApiError,
    progress::{ProgressTracker, ReadPlan},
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
        let file_size = key.file_size();
        let mut waiter = Waiter::new(self, key, tenant, request, opts);
        let admission = Admission::new(
            self,
            key,
            tenant,
            None,
            matches!(action, LeaseAction::Pin(_)),
        );
        let mut action = Some(action);
        self.wait_until(
            &mut waiter,
            |state, now, patient| {
                let rates = state.rates.get(&path).copied().unwrap_or_default();
                let models = state.models.get(&path).cloned().unwrap_or_default();
                let id = state.next_id();
                let State {
                    timing,
                    tenants,
                    graphs,
                    ..
                } = state;
                let graph = graphs
                    .entry(path.clone())
                    .or_insert_with(|| Graph::new(key, now));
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
                let mut replaced = None;
                graph.last_used = now;
                if let Some(tenant) = tenant {
                    match action.take() {
                        Some(LeaseAction::Pin(lease)) => {
                            replaced = graph.leases.insert(tenant, lease);
                        }
                        Some(LeaseAction::Implicit) => {
                            graph
                                .leases
                                .entry(tenant)
                                .or_insert(Lease::new(LeaseMode::Shared, false, now))
                                .last_used = now;
                        }
                        _ => {}
                    }
                }
                let mut request_work = work.clone().unwrap_or_else(|| {
                    Work::single(crate::work::Phase::Running, crate::work::Kind::Open, 1.0)
                });
                request_work.reconcile_load(graph.loaded);
                graph.running.push(Running {
                    id,
                    tenant,
                    request,
                    access: Access::Query,
                    started: now,
                    tracker: None,
                    work_tracker: WorkTracker::new(request_work, now, models),
                    saving_at: None,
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
        cost: Cost,
        work: Work,
        plan: Option<ReadPlan>,
        lease: Option<Lease>,
        request: Option<u64>,
        opts: &ExecOptions,
    ) -> Result<u64, ApiError> {
        let path = key.location.path.clone();
        let file_size = key.file_size();
        let rollback = lease.is_some();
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
                        reason: Some(WaitReason::WriterQueue),
                    });
                }
            }
            let id = state.next_id();
            let since = self.clock.unix_ms();
            let rates = state.rates.get(&path).copied().unwrap_or_default();
            let graph = state
                .graphs
                .entry(path.clone())
                .or_insert_with(|| Graph::new(key, now));
            if graph.closing.is_some() {
                return Err(ApiError::Closed {
                    graph: graph.name().to_string(),
                    eta_ms: graph.close_estimate(now, &rates, file_size).map(millis),
                });
            }
            graph.queue.push_back(Ticket {
                id,
                tenant,
                request,
                access,
                cost,
                work,
                plan,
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
                let step = self.ticket_step(state, &path, ticket, now, patient, file_size);
                if let Step::Done(run) = &step {
                    admission.grant(*run);
                }
                step
            },
            |state| {
                if let Some(graph) = state.graphs.get_mut(&path) {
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
        file_size: u64,
    ) -> Step<u64> {
        let rates = state.rates.get(path).copied().unwrap_or_default();
        let models = state.models.get(path).cloned().unwrap_or_default();
        let id = state.next_id();
        let State {
            timing,
            tenants,
            graphs,
            ..
        } = state;
        let graph = graphs
            .get_mut(path)
            .expect("a queued ticket keeps its graph");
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
                eta_ms: graph.close_estimate(now, &rates, file_size).map(millis),
            });
        }
        if graph.closing.is_some() && !holds_close {
            // It fails if the close commits, and goes on if the close fails.
            let holder = graph
                .closer()
                .map(|(tenant, request)| holder_of(tenants, tenant, request));
            let eta = graph.close_estimate(now, &rates, file_size);
            return self.pending(
                graph,
                index,
                Pending {
                    reason: WaitReason::Closing,
                    holder,
                    position: 0,
                    eta,
                },
            );
        }
        if graph.unloading {
            return self.pending(
                graph,
                index,
                Pending {
                    reason: WaitReason::Closing,
                    holder: None,
                    position: 0,
                    eta: Cost::Save.estimate(&rates, None, file_size),
                },
            );
        }
        if let Some((holder, lease)) = graph.exclusive_holder(me) {
            let eta = graph.lease_estimate(holder, &lease, now, timing, &rates, file_size);
            let holder = holder_of(tenants, Some(holder), running_request(graph, holder));
            if !patient {
                return Step::Fail(ApiError::Busy {
                    graph: graph.name().to_string(),
                    holder: Some(holder),
                    eta_ms: eta.map(millis),
                    reason: Some(WaitReason::ExclusiveLease),
                });
            }
            return self.pending(
                graph,
                index,
                Pending {
                    reason: WaitReason::ExclusiveLease,
                    holder: Some(holder),
                    position: 0,
                    eta,
                },
            );
        }
        // Tickets ahead that wait for another tenant's exclusive lease do
        // not hold this one up.
        let ahead: Vec<usize> = (0..index)
            .filter(|&i| graph.exclusive_holder(graph.queue[i].tenant).is_none())
            .collect();
        if graph.writer.is_some() || !ahead.is_empty() {
            let (writer_eta, _) = graph.writer_estimate(now, &rates, file_size);
            let eta = ahead.iter().fold(writer_eta, |eta, &i| {
                eta.zip(Some(graph.queue[i].work.estimate(&models)))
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
            return self.pending(
                graph,
                index,
                Pending {
                    reason: WaitReason::WriterQueue,
                    holder,
                    position: usize::from(graph.writer.is_some()) + ahead.len(),
                    eta,
                },
            );
        }
        if access.exclusive() {
            if access == Access::Close && graph.closing.is_none() {
                // From here on, no request starts; queued ones wait for the
                // close to commit (and then fail) or to fail.
                graph.closing = Some(ticket);
                self.changed.notify_all();
            }
            let blocking = graph
                .running
                .iter()
                .find(|run| access != Access::Upgrade || run.tenant.is_none() || run.tenant != me);
            if let Some(run) = blocking {
                let holder = holder_of(tenants, run.tenant, run.request);
                return self.pending(
                    graph,
                    index,
                    Pending {
                        reason: WaitReason::LeaseUpgrade,
                        holder: Some(holder),
                        position: 0,
                        eta: None,
                    },
                );
            }
        }
        let mut ticket = graph.queue.remove(index).expect("index is valid");
        ticket.work.reconcile_load(graph.loaded);
        let tracker = match (&ticket.cost, ticket.plan) {
            (Cost::Chars(_), Some(plan)) => Some(ProgressTracker::new(now).with_plan(plan)),
            (Cost::Chars(_) | Cost::Unknown, None) if access == Access::Write => {
                Some(ProgressTracker::new(now))
            }
            _ => None,
        };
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
            started: now,
            tracker,
            work_tracker: WorkTracker::new(ticket.work, now, models),
            saving_at: None,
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
    fn pending<T>(&self, graph: &mut Graph, index: usize, pending: Pending) -> Step<T> {
        graph.queue[index].pending = Some(pending.clone());
        Step::Wait(pending)
    }
}
