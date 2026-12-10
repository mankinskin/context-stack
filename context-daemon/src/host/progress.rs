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
};

use super::clock::Clock;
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
        }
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
        self.with_tracker(|tracker| tracker.update(event, self.clock.now()))
    }

    pub(super) fn apply_at(
        &self,
        event: Event,
        now: Instant,
    ) -> Option<Phase> {
        self.with_tracker(|tracker| tracker.update(event, now))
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
        self.with_tracker(|tracker| tracker.finish(self.clock.now(), success))
    }
}

impl Sink for RequestProgress {
    fn record(&self, record: &Record) {
        if let Some(event) = Event::decode(record) {
            self.apply(event);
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
