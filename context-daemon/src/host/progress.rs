//! Request-local progress, independent of host coordination.

use std::{
    sync::{
        Arc,
        Mutex,
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
    time::{
        Duration,
        Instant,
    },
};

use context_api::util::sync::lock;
use context_read::ReadDone;
use context_telemetry::{
    Record,
    Signal,
    Sink,
    defer,
    emit,
};

use super::{
    clock::Clock,
    delivery::RequestProgressEvent,
    request::RequestEvents,
    state::millis,
};
use crate::signals::{
    MeasureSample,
    WorkTransition,
};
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
    events: Option<RequestEvents>,
    published: Arc<AtomicBool>,
    /// Transitions caused by signals. A subscriber cannot emit while it
    /// dispatches, so the next host call reports them.
    deferred: Arc<Mutex<Vec<Phase>>>,
    /// Roots of the sequences a read finished (`read.done`), until its
    /// results are recorded as inputs. Its own lock: queries read it under
    /// the host lock, the sink writes it.
    finished: Arc<Mutex<Vec<usize>>>,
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
            events: None,
            published: Arc::default(),
            deferred: Default::default(),
            finished: Default::default(),
        }
    }

    pub(super) fn with_events(
        mut self,
        events: Option<RequestEvents>,
    ) -> Self {
        self.events = events;
        self
    }

    pub(super) fn events(&self) -> Option<&RequestEvents> {
        self.events.as_ref()
    }

    pub(super) fn publish(&self) {
        let snapshot = self.with_tracker(|tracker| {
            self.published.store(true, Ordering::Relaxed);
            self.snapshot(tracker, self.clock.now())
        });
        if let (Some(events), Some(snapshot)) = (&self.events, snapshot) {
            publish(events, snapshot);
        }
    }

    pub(super) fn ensure_published(&self) {
        if !self.published.load(Ordering::Relaxed) {
            self.publish();
        }
    }

    pub(super) fn update_for_timer(
        &self,
        now: Instant,
    ) -> Option<RequestProgressEvent> {
        self.with_tracker(|tracker| {
            if self.published.load(Ordering::Relaxed) {
                self.snapshot(tracker, now)
            } else {
                None
            }
        })
    }

    fn snapshot(
        &self,
        tracker: &WorkTracker,
        now: Instant,
    ) -> Option<RequestProgressEvent> {
        let events = self.events.as_ref()?;
        let phase = match tracker.current_phase()? {
            Phase::Loading => "loading",
            Phase::Running => "running",
            Phase::Reading => "reading",
            Phase::Saving => "saving",
        };
        let (done, total, unit, index) = tracker.amount().map_or(
            (None, None, None, None),
            |(done, total, unit, item)| (Some(done), Some(total), Some(unit.to_owned()), item),
        );
        let labels = &events.route.labels;
        let label = index.and_then(|index| labels.get(index)).cloned();
        let mut snapshot = events.snapshot(now, phase, tracker.remaining(now));
        snapshot.done = done;
        snapshot.total = total;
        snapshot.unit = unit;
        snapshot.item_index = index;
        snapshot.item_count = label.as_ref().map(|_| labels.len());
        snapshot.item_label = label;
        Some(snapshot)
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
        let (phase, snapshot) = self.update(event, now);
        self.report_transitions(phase);
        if let (Some(events), Some(snapshot)) = (&self.events, snapshot) {
            publish(events, snapshot);
        }
        phase
    }

    fn update(
        &self,
        event: Event,
        now: Instant,
    ) -> (Option<Phase>, Option<RequestProgressEvent>) {
        self.with_tracker(|tracker| {
            let phase = tracker.update(event, now);
            let snapshot = phase.and_then(|_| {
                self.published.store(true, Ordering::Relaxed);
                self.snapshot(tracker, now)
            });
            (phase, snapshot)
        })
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

    pub(super) fn finished_tokens(&self) -> Vec<usize> {
        lock(&self.finished).clone()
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

    pub(super) fn finish(
        &self,
        success: bool,
        graph: &str,
    ) -> Vec<Sample> {
        self.report_transitions(None);
        let samples = self.with_tracker(|tracker| tracker.finish(self.clock.now(), success));
        if success {
            self.emit_samples(graph, &samples);
        }
        samples
    }

    pub(super) fn emit_samples(
        &self,
        graph: &str,
        samples: &[Sample],
    ) {
        let mut models = self.with_tracker(|tracker| tracker.models().as_ref().clone());
        for sample in samples {
            models.train([*sample]);
            let curve = models.curve(sample.kind);
            emit!(MeasureSample {
                graph: graph.to_owned(),
                kind: kind_name(sample.kind).to_owned(),
                x: sample.size,
                seconds: sample.elapsed.as_secs_f64(),
                c: curve.c,
                p: curve.p,
            });
        }
    }
}

fn kind_name(kind: crate::work::Kind) -> &'static str {
    use crate::work::Kind;
    match kind {
        Kind::Load => "load",
        Kind::Save => "save",
        Kind::Read => "read",
        Kind::Search => "search",
        Kind::Vertex => "vertex",
        Kind::Render => "render",
        Kind::Info => "info",
        Kind::Inputs => "inputs",
        Kind::List => "list",
        Kind::New => "new",
        Kind::Delete => "delete",
        Kind::Open => "open",
        Kind::Close => "close",
        Kind::Validate => "validate",
        Kind::Create => "create",
        Kind::ReadCreate => "read_create",
        Kind::Import => "import",
        Kind::Export => "export",
        #[cfg(feature = "logs")]
        Kind::ListLogs => "list_logs",
        #[cfg(feature = "logs")]
        Kind::GetLog => "get_log",
        #[cfg(feature = "logs")]
        Kind::QueryLog => "query_log",
        #[cfg(feature = "logs")]
        Kind::AnalyzeLog => "analyze_log",
        #[cfg(feature = "logs")]
        Kind::SearchLogs => "search_logs",
        #[cfg(feature = "logs")]
        Kind::DeleteLog => "delete_log",
        #[cfg(feature = "logs")]
        Kind::DeleteLogs => "delete_logs",
    }
}

impl Sink for RequestProgress {
    fn record(&self, record: &Record) {
        if let Some(done) = ReadDone::decode(record) {
            lock(&self.finished).extend(done.token);
        }
        let Some(event) = Event::decode(record) else { return };
        let (phase, snapshot) = self.update(event, self.clock.now());
        if let Some(phase) = phase {
            lock(&self.deferred).push(phase);
        }
        if let (Some(events), Some(snapshot)) = (&self.events, snapshot) {
            let events = events.clone();
            defer(move || publish(&events, snapshot));
        }
    }
}

impl RequestEvents {
    pub(super) fn snapshot(
        &self,
        now: Instant,
        phase: &str,
        remaining: Duration,
    ) -> RequestProgressEvent {
        RequestProgressEvent {
            revision: self.route.revision(),
            request_id: self.request,
            graph: self.graph.clone(),
            phase: phase.to_owned(),
            elapsed_ms: millis(now.saturating_duration_since(self.route.received)),
            remaining_ms: millis(remaining),
            done: None,
            total: None,
            unit: None,
            item_index: None,
            item_count: None,
            item_label: None,
            reason: None,
            holder: None,
            position: None,
        }
    }
}

pub(super) fn publish(
    events: &RequestEvents,
    snapshot: RequestProgressEvent,
) {
    let Some(span) = events.span.upgrade() else { return };
    let RequestProgressEvent {
        revision,
        request_id,
        graph,
        phase,
        done,
        total,
        unit,
        elapsed_ms,
        remaining_ms,
        item_index,
        item_count,
        item_label,
        reason,
        holder,
        position,
    } = snapshot;
    emit!(parent: span.as_ref(), RequestProgressEvent {
        revision,
        request_id,
        graph,
        phase,
        done,
        total,
        unit,
        elapsed_ms,
        remaining_ms,
        item_index,
        item_count,
        item_label,
        reason,
        holder,
        position,
    });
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
