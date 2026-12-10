mod channel;
mod observers;
mod signals;
#[cfg(test)]
mod tests;

pub(super) use channel::EventChannel;
pub use observers::RequestObserver;
pub(crate) use signals::{
    FileWait,
    GraphBusy,
    GraphChanged,
    GraphSaved,
    LegacyEvent,
    RequestProgressEvent,
};

use std::{
    cell::Cell,
    collections::HashMap,
    path::Path,
    sync::{
        Arc,
        Mutex,
        Weak,
        atomic::{
            AtomicU64,
            Ordering,
        },
    },
    time::Instant,
};

pub type Observer = context_api::event::EventSink;
use context_api::{
    ObserveToken,
    control::{
        WaitHolder,
        WaitReason,
    },
    event::Event,
    util::sync::lock,
};
use context_telemetry::{
    Interest,
    Record,
    Signal,
    Sink,
};
use tracing::{
    Level,
    Span,
};

use super::{
    Inner,
    TenantId,
    state::Channels,
};

pub(super) const INTEREST: Interest = Interest {
    targets: &["context::request", "context::delivery"],
    level: Level::DEBUG,
    spans: false,
};

pub(super) struct Delivery {
    inner: Weak<Inner>,
    pub(super) subscribers: Option<EventChannel>,
    /// `Event::Trace` of the subscribers, with their own queue and observer
    /// so that a burst of records cannot crowd out their other events.
    traces: Option<EventChannel>,
    routes: Mutex<HashMap<u64, Arc<Route>>>,
    observers: observers::Observers,
}

pub(super) struct Route {
    pub(super) span: Weak<Span>,
    observer: Option<Observer>,
    channels: Option<Weak<Mutex<HashMap<u64, EventChannel>>>>,
    next: AtomicU64,
    progress_delivery: Mutex<()>,
    delivered: AtomicU64,
    pub(super) received: Instant,
    pub(super) labels: Vec<String>,
    public_graph: bool,
    request: Option<u64>,
    observe: Option<ObserveToken>,
}

impl Route {
    pub(super) fn revision(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(super) fn invalidate(&self) {
        // Wait cleanup can hold the host lock; don't wait for an observer.
        self.delivered.fetch_max(self.revision(), Ordering::Relaxed);
    }

    fn send_progress(
        &self,
        revision: u64,
        event: &Event,
        observer: Option<&Observer>,
    ) {
        let _delivery = lock(&self.progress_delivery);
        if self.delivered.fetch_max(revision, Ordering::Relaxed) < revision {
            match observer {
                Some(observer) => send(observer, event),
                None => self.send(event),
            }
        }
    }

    fn send(
        &self,
        event: &Event,
    ) {
        if let Some(observer) = &self.observer {
            send(observer, event);
        } else if let Some(channels) = self.channels.as_ref().and_then(Weak::upgrade) {
            let sinks: Vec<_> = lock(&channels).values().cloned().collect();
            for sink in sinks {
                sink.push(event);
            }
        }
    }
}

pub(super) struct Registration<'a> {
    delivery: &'a Delivery,
    id: u64,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        if let Some(route) = lock(&self.delivery.routes).remove(&self.id) {
            route.invalidate();
            if let Some(token) = &route.observe {
                self.delivery.observers.end(token);
            }
        }
    }
}

impl Delivery {
    pub(super) fn new(
        inner: Weak<Inner>,
        subscribers: Option<Observer>,
        trace_events: Option<Observer>,
        trace_queue: usize,
    ) -> Self {
        Self {
            inner,
            traces: trace_events.map(|sink| {
                EventChannel::with_capacity(sink, trace_queue.max(1)).expect("start host trace delivery")
            }),
            subscribers: subscribers.map(|sink| EventChannel::new(sink).expect("start host event delivery")),
            routes: Mutex::default(),
            observers: observers::Observers::default(),
        }
    }

    pub(super) fn traces_enabled(&self) -> bool {
        self.traces.is_some()
    }

    /// Never blocks: a full queue drops the record and the subscriber gets
    /// `Lagged`.
    pub(super) fn push_trace(
        &self,
        event: &Event,
    ) {
        if let Some(sink) = &self.traces {
            sink.push(event);
        }
    }

    pub(super) fn register(
        &self,
        span: &Arc<Span>,
        observer: Option<Observer>,
        channels: Option<&Channels>,
        received: Instant,
        labels: Vec<String>,
        public_graph: bool,
        request: Option<u64>,
        observe: Option<ObserveToken>,
    ) -> Registration<'_> {
        let id = span.id().expect("the request span is enabled").into_u64();
        lock(&self.routes).insert(id, Arc::new(Route {
            span: Arc::downgrade(span),
            observer,
            channels: channels.map(Arc::downgrade),
            next: AtomicU64::default(),
            progress_delivery: Mutex::default(),
            delivered: AtomicU64::default(),
            received,
            labels,
            public_graph,
            request,
            observe,
        }));
        Registration { delivery: self, id }
    }

    pub(super) fn route(
        &self,
        id: Option<u64>,
    ) -> Option<Arc<Route>> {
        lock(&self.routes).get(&id?).cloned()
    }

    fn graph(
        &self,
        path: Option<&str>,
        except: Option<TenantId>,
        event: &Event,
    ) {
        // Never substitute lossy UTF-8 for a graph identity.
        let (Some(inner), Some(path)) = (self.inner.upgrade(), path) else { return };
        let path = Path::new(path);
        let sinks: Vec<_> = {
            let state = inner.lock();
            state.access.get(path).into_iter()
                .flat_map(|graph| graph.leases.keys())
                .filter(|tenant| Some(**tenant) != except)
                .filter_map(|tenant| state.sessions.get(tenant))
                .flat_map(|tenant| lock(&tenant.channels).values().cloned().collect::<Vec<_>>())
                .collect()
        };
        for sink in sinks {
            sink.push(event);
        }

        // A public graph name is resolvable only in the store, not in an
        // arbitrary directory containing a file with the same basename.
        if let Some(sink) = &self.subscribers
            && let Some(graph) = event.graph()
            && inner.graphs.store().resolve(graph).is_ok_and(|location| location.path == path)
        {
            sink.push(event);
        }
    }
    fn legacy(
        &self,
        route: &Route,
        event: &Event,
    ) {
        if route.observer.is_some() || route.channels.is_some() {
            route.send(event);
        } else if route.public_graph
            && let Some(sink) = &self.subscribers
        {
            sink.push(event);
        }
    }
}

impl Sink for Delivery {
    fn record(
        &self,
        record: &Record,
    ) {
        if let Some(signal) = RequestProgressEvent::decode(record) {
            let revision = signal.revision;
            if let Some(route) = self.route(record.span)
                && let Some(event) = signal.into_event()
            {
                let slot = route.observe.as_ref().and_then(|token| self.observers.get(token));
                route.send_progress(revision, &event, slot.as_ref().map(|slot| &slot.sink));
            }
        } else if let Some(signal) = GraphChanged::decode(record) {
            let Ok(new_inputs) = serde_json::from_str(&signal.new_inputs) else { return };
            self.graph(signal.path.as_deref(), None, &Event::GraphChanged {
                graph: signal.graph,
                generation: signal.generation,
                vertex_count: signal.vertex_count,
                new_inputs,
            });
        } else if let Some(signal) = GraphSaved::decode(record) {
            self.graph(signal.path.as_deref(), None, &Event::Saved {
                graph: signal.graph,
                generation: signal.generation,
            });
        } else if let Some(signal) = GraphBusy::decode(record) {
            let Some(holder) = signals::decode_holder(&signal.holder) else { return };
            self.graph(signal.path.as_deref(), signal.except.map(TenantId), &Event::GraphBusy {
                graph: signal.graph,
                holder,
                eta_ms: Some(signal.eta_ms),
            });
        } else if let Some(signal) = LegacyEvent::decode(record) {
            let Ok(event) = serde_json::from_str(&signal.event) else { return };
            if let Some(route) = self.route(record.span) {
                self.legacy(&route, &event);
            }
        } else if let Some(signal) = FileWait::decode(record) {
            if let Some(route) = self.route(record.span) {
                self.legacy(&route, &file_wait(signal, route.request));
            }
        }
    }
}

pub(crate) fn file_wait(
    signal: FileWait,
    request_id: Option<u64>,
) -> Event {
    if signal.ended {
        Event::WaitEnd { request_id, graph: signal.graph }
    } else {
        Event::Wait {
            request_id,
            graph: signal.graph,
            reason: WaitReason::FileLock,
            holder: Some(WaitHolder { pid: signal.pid, ..WaitHolder::default() }),
            position: 0,
            eta_ms: None,
            since: signal.since,
        }
    }
}

thread_local! {
    static IN_SINK: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn send(
    sink: &Observer,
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

pub(super) fn assert_not_in_sink() {
    debug_assert!(
        IN_SINK.with(Cell::get) == 0,
        "an event sink called back into the Host (sinks must not block or reenter it)"
    );
}
