//! Waiting under the state mutex and publishing wait signals.

use std::{
    path::PathBuf,
    time::{
        Duration,
        Instant,
    },
};

use super::{
    ExecOptions,
    Inner,
    TenantId,
    delivery::LegacyEvent,
    progress::publish,
    request::RequestEvents,
    state::{
        GraphKey,
        State,
        millis,
    },
    timer::{
        BlockedEntry,
        WaitSource,
    },
};
pub(super) use super::delivery::assert_not_in_sink;
use context_telemetry::emit;
use tracing::Span;

use crate::signals::{
    Admission,
    Decision,
    HostWait,
    HostWaitEnd,
};
use context_api::{
    control::{
        WaitHolder,
        WaitReason,
    },
    error::ApiError,
    event::Event,
};
use crate::work::Work;

/// A `wait` event repeats only when the estimate changes by more than
/// this share (or the reason or position changes).
const WAIT_EVENT_CHANGE: f64 = 0.1;

#[derive(Debug, Clone)]
pub(super) struct Pending {
    pub(super) reason: WaitReason,
    pub(super) holder: Option<WaitHolder>,
    pub(super) position: usize,
    pub(super) eta: Option<Duration>,
}

pub(super) enum Step<T> {
    Done(T),
    Fail(ApiError),
    Wait(Pending),
}

/// The `wait` events of one waiting request.
pub(super) struct Waiter {
    graph: String,
    request: Option<u64>,
    path: PathBuf,
    events: Option<RequestEvents>,
    source: WaitSource,
    deadline: Option<Instant>,
    since: Option<u64>,
    /// Whether this wait is an admission (its decisions are signals).
    admission: bool,
    queued: bool,
    /// The `host` span: the signals of the wait belong to it.
    host: Span,
    /// When the last `wait` was sent, and its reason, position and eta.
    last: Option<(Instant, WaitReason, usize, Option<u64>)>,
}

impl Waiter {
    pub(super) fn new(
        inner: &Inner,
        key: &GraphKey,
        request: Option<u64>,
        opts: &ExecOptions,
    ) -> Self {
        Self {
            graph: key.location.name.clone(),
            request,
            path: key.location.path.clone(),
            events: inner.request_events(key, request),
            source: WaitSource::Query {
                work: None,
                tenant: None,
            },
            deadline: opts
                .wait_ms
                .map(|ms| inner.clock.now() + Duration::from_millis(ms)),
            since: None,
            admission: false,
            queued: false,
            host: inner.span.clone(),
            last: None,
        }
    }

    /// Report the decisions of this wait as `Admission` signals.
    pub(super) fn admitting(
        mut self,
        work: Option<Work>,
        tenant: Option<TenantId>,
    ) -> Self {
        self.admission = true;
        self.source = WaitSource::Query { work, tenant };
        self
    }

    pub(super) fn ticket(
        mut self,
        ticket: u64,
    ) -> Self {
        self.source = WaitSource::Ticket(ticket);
        self
    }

    pub(super) fn loading(
        mut self,
        run: u64,
    ) -> Self {
        self.source = WaitSource::Loading(run);
        self
    }

    pub(super) fn decide(
        &self,
        decision: Decision,
        position: usize,
    ) {
        if self.admission {
            self.host.in_scope(|| {
                emit!(Admission {
                    request: self.request,
                    graph: self.graph.clone(),
                    decision,
                    position,
                })
            });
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
        self.host.in_scope(|| {
            emit!(HostWait {
                request: self.request,
                graph: self.graph.clone(),
                reason: format!("{:?}", pending.reason),
                position: pending.position,
                eta_ms: eta,
            })
        });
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
        self.last.map(|_| {
            self.host.in_scope(|| {
                emit!(HostWaitEnd {
                    request: self.request,
                    graph: self.graph.clone(),
                })
            });
            Event::WaitEnd {
            request_id: self.request,
            graph: self.graph.clone(),
            }
        })
    }

    fn legacy(
        &self,
        event: Event,
    ) {
        if let Some(span) = self.events.as_ref().and_then(|events| events.span.upgrade()) {
            emit!(parent: span.as_ref(), LegacyEvent {
                event: serde_json::to_string(&event).expect("serializable wait"),
            });
        }
    }
}

impl Inner {
    /// Wait until `step` is done, sending `wait` events. On a failure or
    /// after the deadline `cleanup` runs under the lock; a deadline gives
    /// `Busy` with the holder and estimate of the last wait.
    pub(super) fn wait_until<T>(
        &self,
        waiter: &mut Waiter,
        mut step: impl FnMut(&mut State, Instant, bool) -> Step<T>,
        mut cleanup: impl FnMut(&mut State),
    ) -> Result<T, ApiError> {
        let id = waiter.events.as_ref().map(|events| events.id);
        let mut blocked = Blocking { inner: self, id, installed: false };
        let mut state = self.lock();
        let result = loop {
            let now = self.clock.now();
            self.sweep(&mut state, now);
            let expired = waiter.deadline.is_some_and(|deadline| now >= deadline);
            match step(&mut state, now, waiter.patient()) {
                Step::Done(value) => {
                    waiter.decide(Decision::Granted, 0);
                    break Ok(value);
                },
                Step::Fail(err) => {
                    cleanup(&mut state);
                    waiter.decide(Decision::Rejected, 0);
                    break Err(err);
                },
                Step::Wait(pending) if expired => {
                    cleanup(&mut state);
                    waiter.decide(Decision::Rejected, pending.position);
                    break Err(ApiError::Busy {
                        graph: waiter.graph.clone(),
                        holder: pending.holder,
                        eta_ms: pending.eta.map(millis),
                        // A wait behind writers has no message of its own.
                        reason: Some(pending.reason).filter(|reason| *reason != WaitReason::WriterQueue),
                    });
                },
                Step::Wait(pending) => {
                    if !std::mem::replace(&mut waiter.queued, true) {
                        waiter.decide(Decision::Queued, pending.position);
                    }
                    let mut phase = None;
                    if let (Some(id), Some(events)) = (id, &waiter.events) {
                        let changed = state.blocked.get(&id).is_none_or(|old| {
                            old.pending.reason != pending.reason
                                || old.pending.position != pending.position
                                || old.pending.holder != pending.holder
                        });
                        let entry = BlockedEntry {
                            events: events.clone(),
                            path: waiter.path.clone(),
                            pending: pending.clone(),
                            source: waiter.source.clone(),
                            sampled: now,
                        };
                        if changed {
                            phase = entry.snapshot(&state, now);
                        }
                        state.blocked.insert(id, entry);
                        blocked.installed = true;
                    }
                    let interval = state.timing.wait_events;
                    let legacy = waiter.update(&pending, now, self.clock.unix_ms(), interval);
                    if phase.is_some() || legacy.is_some() {
                        drop(state);
                        if let Some(event) = legacy {
                            waiter.legacy(event);
                        }
                        if let (Some(events), Some(phase)) = (&waiter.events, phase) {
                            publish(events, phase);
                        }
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
        blocked.remove(&mut state);
        drop(state);
        self.changed.notify_all();
        if let Some(event) = waiter.end() {
            waiter.legacy(event);
        }

        struct Blocking<'a> {
            inner: &'a Inner,
            id: Option<u64>,
            installed: bool,
        }

        impl Blocking<'_> {
            fn remove(
                &mut self,
                state: &mut State,
            ) {
                if let Some(id) = self.id
                    && let Some(entry) = state.blocked.remove(&id)
                {
                    entry.events.route.invalidate();
                }
                self.installed = false;
            }
        }

        impl Drop for Blocking<'_> {
            fn drop(&mut self) {
                if self.installed {
                    self.remove(&mut self.inner.lock());
                }
            }
        }
        result
    }
}
