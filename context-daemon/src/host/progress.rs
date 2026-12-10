//! Request-local progress, independent of host coordination.

use std::{
    sync::{
        Arc,
        Mutex,
    },
    time::{
        Duration,
        Instant,
    },
};

use context_api::util::sync::lock;
use context_telemetry::{
    Record,
    Sink,
    emit,
};

use super::clock::Clock;
use crate::signals::WorkTransition;
use crate::work::{
    Event,
    Models,
    Phase,
    Sample,
    Work,
    WorkTracker,
};

/// Shared by admission, execution and the sink on one request span.
#[derive(Clone)]
pub(super) struct RequestProgress {
    tracker: Arc<Mutex<WorkTracker>>,
    clock: Arc<dyn Clock>,
    request: Option<u64>,
    /// Transitions caused by signals. A subscriber cannot emit while it
    /// dispatches, so the next host call reports them.
    deferred: Arc<Mutex<Vec<Phase>>>,
}

impl RequestProgress {
    pub(super) fn new(
        work: Work,
        models: Arc<Models>,
        clock: Arc<dyn Clock>,
        now: Instant,
    ) -> Self {
        Self {
            tracker: Arc::new(Mutex::new(WorkTracker::new(work, now, models))),
            clock,
            request: None,
            deferred: Default::default(),
        }
    }

    pub(super) fn for_request(
        mut self,
        request: Option<u64>,
    ) -> Self {
        self.request = request;
        self
    }

    /// Report the transitions that signals caused (inside the request span).
    pub(super) fn flush_transitions(&self) {
        self.report_transitions(None);
    }

    pub(super) fn with_tracker<T>(
        &self,
        f: impl FnOnce(&mut WorkTracker) -> T,
    ) -> T {
        #[cfg(debug_assertions)]
        let _held = RequestLock::enter();
        f(&mut lock(&self.tracker))
    }

    pub(super) fn apply(
        &self,
        event: Event,
    ) -> Option<Phase> {
        self.apply_at(event, self.clock.now())
    }

    pub(super) fn apply_at(
        &self,
        event: Event,
        now: Instant,
    ) -> Option<Phase> {
        let phase = self.with_tracker(|tracker| tracker.update(event, now));
        self.report_transitions(phase);
        phase
    }

    fn report_transitions(
        &self,
        phase: Option<Phase>,
    ) {
        let deferred = std::mem::take(&mut *lock(&self.deferred));
        for phase in deferred.into_iter().chain(phase) {
            emit!(WorkTransition {
                request: self.request,
                phase: format!("{phase:?}"),
            });
        }
    }

    pub(super) fn remaining(&self) -> Duration {
        self.remaining_at(self.clock.now())
    }

    pub(super) fn remaining_at(
        &self,
        now: Instant,
    ) -> Duration {
        self.with_tracker(|tracker| tracker.remaining(now))
    }

    pub(super) fn loading_remaining(
        &self,
        now: Instant,
    ) -> Duration {
        self.with_tracker(|tracker| tracker.loading_remaining(now))
    }

    pub(super) fn begin_load(
        &self,
        bytes: u64,
        now: Instant,
    ) {
        self.with_tracker(|tracker| tracker.begin_load(bytes, now));
    }

    pub(super) fn reconcile_read_create(
        &self,
        loaded: bool,
        bytes: Option<u64>,
    ) {
        self.with_tracker(|tracker| tracker.reconcile_read_create(loaded, bytes));
    }

    pub(super) fn complete_save(
        &self,
        bytes: u64,
        now: Instant,
    ) {
        self.with_tracker(|tracker| tracker.complete_save(bytes, now));
    }

    pub(super) fn finish(&self, success: bool) -> Vec<Sample> {
        self.report_transitions(None);
        self.with_tracker(|tracker| tracker.finish(self.clock.now(), success))
    }
}

impl Sink for RequestProgress {
    fn record(&self, record: &Record) {
        if let Some(event) = Event::decode(record)
            && let Some(phase) = self.with_tracker(|tracker| tracker.update(event, self.clock.now()))
        {
            lock(&self.deferred).push(phase);
        }
    }
}

#[cfg(debug_assertions)]
thread_local! {
    static REQUEST_LOCK_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(debug_assertions)]
struct RequestLock;

#[cfg(debug_assertions)]
impl RequestLock {
    fn enter() -> Self {
        REQUEST_LOCK_HELD.with(|held| assert!(!held.replace(true), "nested request locks"));
        Self
    }
}

#[cfg(debug_assertions)]
impl Drop for RequestLock {
    fn drop(&mut self) {
        REQUEST_LOCK_HELD.with(|held| held.set(false));
    }
}

pub(super) fn assert_no_request_lock() {
    #[cfg(debug_assertions)]
    REQUEST_LOCK_HELD.with(|held| assert!(!held.get(), "host lock inside a request lock"));
}
