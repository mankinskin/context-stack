use std::{
    path::PathBuf,
    sync::{
        Arc,
        mpsc,
    },
    thread::JoinHandle,
    time::{
        Duration,
        Instant,
    },
};

use context_api::control::WaitReason;
use context_telemetry::spawn_in;

use super::{
    Inner,
    TenantId,
    delivery::RequestProgressEvent,
    progress::publish,
    request::RequestEvents,
    state::{
        ModelKey,
        State,
    },
    wait::Pending,
};
use crate::work::Work;

pub(super) struct Timer {
    stop: mpsc::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Timer {
    pub(super) fn start(
        inner: &Arc<Inner>,
        interval: Duration,
    ) -> Self {
        let (stop, stopped) = mpsc::channel();
        let weak = Arc::downgrade(inner);
        let interval = interval.max(Duration::from_millis(1));
        let thread = spawn_in(inner.span.clone(), "host-progress", 2 << 20, move || {
            let mut next = Instant::now() + interval;
            while stopped.recv_timeout(next.saturating_duration_since(Instant::now())) == Err(mpsc::RecvTimeoutError::Timeout) {
                let Some(inner) = weak.upgrade() else { break };
                inner.publish_progress();
                next += interval;
                let now = Instant::now();
                if next <= now {
                    next = now + interval;
                }
            }
        }).expect("start host progress timer");
        Self { stop, thread: Some(thread) }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            // A subscriber holding the last Host clone can release it here.
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

impl Inner {
    pub(super) fn publish_progress(&self) {
        let snapshots = {
            let state = self.lock();
            let now = self.clock.now();
            let mut snapshots = Vec::new();
            for entry in state.blocked.values() {
                if let Some(snapshot) = entry.snapshot(&state, now) {
                    snapshots.push((entry.events.clone(), snapshot));
                }
            }
            for graph in state.access.values() {
                for run in &graph.running {
                    let Some(events) = run.progress.events() else { continue };
                    if !state.blocked.contains_key(&events.id)
                        && let Some(snapshot) = run.progress.update_for_timer(now)
                    {
                        snapshots.push((events.clone(), snapshot));
                    }
                }
            }
            snapshots
        };
        for (events, snapshot) in snapshots {
            publish(&events, snapshot);
        }
    }
}

#[derive(Clone)]
pub(super) enum WaitSource {
    Query {
        work: Option<Work>,
        tenant: Option<TenantId>,
    },
    Ticket(u64),
    Loading(u64),
}

pub(super) struct BlockedEntry {
    pub(super) events: RequestEvents,
    pub(super) path: PathBuf,
    pub(super) pending: Pending,
    pub(super) source: WaitSource,
    pub(super) sampled: Instant,
}

impl BlockedEntry {
    pub(super) fn snapshot(
        &self,
        state: &State,
        now: Instant,
    ) -> Option<RequestProgressEvent> {
        let graph = state.access.get(&self.path)?;
        let models = state.models.get(&ModelKey::graph(&self.path)).cloned().unwrap_or_default();
        let mut current = self.pending.clone();
        let fallback = || self.pending.eta.unwrap_or_default()
            .saturating_sub(now.saturating_duration_since(self.sampled));
        let (wait, own) = match &self.source {
            WaitSource::Loading(run) => {
                let loader = graph.loading.and_then(|id| graph.run(id))?;
                let progress = &graph.run(*run)?.progress;
                let own = progress.remaining_at(now).saturating_sub(progress.loading_remaining(now));
                (loader.progress.loading_remaining(now), own)
            },
            WaitSource::Ticket(id) => {
                let index = graph.queue.iter().position(|ticket| ticket.id == *id)?;
                let ticket = &graph.queue[index];
                let wait = match current.reason {
                    WaitReason::WriterQueue => {
                        current = graph.writer_pending(index, graph.writers_ahead(index), &state.sessions, &models, now)?;
                        current.eta.unwrap_or_default()
                    },
                    WaitReason::ExclusiveLease => {
                        let (holder, lease) = graph.exclusive_holder(ticket.tenant)?;
                        graph.lease_blocker(holder, &lease, now, &state.timing).1.unwrap_or_default()
                    },
                    WaitReason::Closing => graph.close_estimate(now, &models).unwrap_or_else(fallback),
                    WaitReason::LeaseUpgrade => graph.drain_for(ticket.access, ticket.tenant, now)?.1,
                    _ => fallback(),
                };
                (wait, ticket.work.estimate(&models))
            },
            WaitSource::Query { work, tenant } => {
                let own = work.as_ref().map_or(Duration::ZERO, |work| work.estimate(&models));
                let wait = match current.reason {
                    WaitReason::Closing => graph.unloading.as_ref()?.remaining_at(now),
                    WaitReason::ExclusiveLease => {
                        if let Some((holder, lease)) = graph.exclusive_holder(*tenant) {
                            graph.lease_blocker(holder, &lease, now, &state.timing).1.unwrap_or_default()
                        } else {
                            graph.exclusive_operation(*tenant, &models, now)?.2
                        }
                    },
                    _ => fallback(),
                };
                (wait, own)
            },
        };
        let mut snapshot = self.events.snapshot(now, "blocked", wait.saturating_add(own));
        snapshot.reason = serde_json::to_value(current.reason).ok()
            .and_then(|value| value.as_str().map(str::to_owned));
        snapshot.holder = current.holder.and_then(|holder| serde_json::to_string(&holder).ok());
        snapshot.position = Some(current.position);
        Some(snapshot)
    }
}
