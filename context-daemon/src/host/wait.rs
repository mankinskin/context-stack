//! Waiting under the state mutex, `wait` events and event delivery.

use std::{
    cell::Cell,
    time::{
        Duration,
        Instant,
    },
};

use super::{
    ExecOptions,
    Inner,
    TenantId,
    state::{
        GraphKey,
        State,
        millis,
    },
};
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
    event::{
        Event,
        EventSink,
    },
    util::sync::lock,
};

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

thread_local! {
    /// Event sinks running on this thread.
    static IN_SINK: Cell<usize> = const { Cell::new(0) };
}

/// Run an event sink, marking its thread as inside one.
pub(super) fn emit(
    sink: &EventSink,
    event: &Event,
) {
    struct Mark;
    impl Drop for Mark {
        fn drop(&mut self) {
            IN_SINK.with(|depth| depth.set(depth.get() - 1));
        }
    }
    IN_SINK.with(|depth| depth.set(depth.get() + 1));
    let _mark = Mark;
    sink(event);
}

/// Debug check of the sink contract: sinks do not call back into the host.
pub(super) fn assert_not_in_sink() {
    debug_assert!(
        IN_SINK.with(Cell::get) == 0,
        "an event sink called back into the Host (sinks must not block or reenter it)"
    );
}

pub(super) enum Step<T> {
    Done(T),
    Fail(ApiError),
    Wait(Pending),
}

/// The `wait` events of one waiting request.
pub(super) struct Waiter<'a> {
    graph: String,
    request: Option<u64>,
    tenant: Option<TenantId>,
    on_event: Option<&'a EventSink>,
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

impl<'a> Waiter<'a> {
    pub(super) fn new(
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
            admission: false,
            queued: false,
            host: inner.span.clone(),
            last: None,
        }
    }

    /// Report the decisions of this wait as `Admission` signals.
    pub(super) fn admitting(mut self) -> Self {
        self.admission = true;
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
}

impl Inner {
    /// Send a request's event to its sink, else to its tenant's channels.
    pub(super) fn deliver(
        &self,
        tenant: Option<TenantId>,
        on_event: Option<&EventSink>,
        event: &Event,
    ) {
        if let Some(sink) = on_event {
            emit(sink, event);
            return;
        }
        let Some(tenant) = tenant else { return };
        let sinks: Vec<EventSink> = self
            .lock()
            .sessions
            .get(&tenant)
            .map(|t| lock(&t.channels).values().cloned().collect())
            .unwrap_or_default();
        for sink in sinks {
            emit(&sink, event);
        }
    }

    /// Send a request's `wait` or `wait_end` like [`Self::deliver`]; an
    /// anonymous request's (no sink, no tenant) goes to `HostConfig::events`
    /// instead, where its read progress goes too, so a one-shot client
    /// subscribed to the `wait` topic sees its own waits.
    fn deliver_wait(
        &self,
        tenant: Option<TenantId>,
        on_event: Option<&EventSink>,
        event: &Event,
    ) {
        match (tenant, on_event, &self.events) {
            (None, None, Some(sink)) => emit(sink, event),
            _ => self.deliver(tenant, on_event, event),
        }
    }

    /// Send a graph event to the channels of all tenants leasing it.
    pub(super) fn broadcast(
        &self,
        event: &Event,
        except: Option<TenantId>,
    ) {
        let Some(name) = event.graph() else { return };
        let sinks: Vec<EventSink> = {
            let state = self.lock();
            state
                .access
                .values()
                .filter(|graph| graph.name() == name)
                .flat_map(|graph| graph.leases.keys())
                .filter(|tenant| Some(**tenant) != except)
                .filter_map(|tenant| state.sessions.get(tenant))
                .flat_map(|tenant| lock(&tenant.channels).values().cloned().collect::<Vec<_>>())
                .collect()
        };
        for sink in sinks {
            emit(&sink, event);
        }
    }

    /// Wait until `step` is done, sending `wait` events. On a failure or
    /// after the deadline `cleanup` runs under the lock; a deadline gives
    /// `Busy` with the holder and estimate of the last wait.
    pub(super) fn wait_until<T>(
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
                    let interval = state.timing.wait_events;
                    if let Some(event) = waiter.update(&pending, now, self.clock.unix_ms(), interval) {
                        drop(state);
                        self.deliver_wait(waiter.tenant, waiter.on_event, &event);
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
            self.deliver_wait(waiter.tenant, waiter.on_event, &event);
        }
        result
    }
}
