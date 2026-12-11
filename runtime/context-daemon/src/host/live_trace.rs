//! The live view of a request trace: a sink on the request span that sends
//! the trace/v1 lines of the request's trace file as `Event::Trace`.

use std::sync::{
    Arc,
    Mutex,
    atomic::{
        AtomicUsize,
        Ordering,
    },
};
use std::time::SystemTime;

use context_api::{
    event::Event,
    util::sync::lock,
};
use context_telemetry::{
    CaptureConfig,
    Interest,
    Record,
    Sink,
    attach,
    layers::envelope::Encoder,
};
use tracing::{
    Level,
    Span,
};

use super::{
    Inner,
    delivery::Delivery,
    state::GraphKey,
};

/// Held by a consumer of `Event::Trace`; requests that start while one is
/// held are traced live.
pub struct TraceWatch(Arc<AtomicUsize>);

impl TraceWatch {
    pub(super) fn new(watchers: &Arc<AtomicUsize>) -> Self {
        watchers.fetch_add(1, Ordering::AcqRel);
        Self(watchers.clone())
    }
}

impl Drop for TraceWatch {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct LiveTrace {
    encoder: Mutex<Encoder>,
    delivery: Arc<Delivery>,
    graph: String,
    request: Option<u64>,
    trace: u64,
}

impl LiveTrace {
    fn send(
        &self,
        line: serde_json::Value,
    ) {
        if let Ok(record) = serde_json::from_value(line) {
            self.delivery.push_trace(&Event::Trace {
                graph: self.graph.clone(),
                request: self.request,
                trace: self.trace,
                record,
            });
        }
    }
}

impl Sink for LiveTrace {
    fn record(
        &self,
        record: &Record,
    ) {
        // One lock for the encoding and the push keeps the order of the lines.
        let mut encoder = lock(&self.encoder);
        let line = encoder.encode(record);
        self.send(line);
    }
}

impl Inner {
    pub(super) fn trace_watch(&self) -> TraceWatch {
        TraceWatch::new(&self.trace_watchers)
    }

    /// Attach the live sink to `span` if a watcher exists and the graph is
    /// one that subscribers can name. Records have the level of the request
    /// trace files (all when they are off).
    pub(super) fn start_live_trace(
        &self,
        key: &GraphKey,
        request: Option<u64>,
        command: &str,
        tenant: Option<&str>,
        span: &Span,
        opened: SystemTime,
        stream: u64,
    ) {
        if span.is_disabled()
            || self.trace_watchers.load(Ordering::Acquire) == 0
            || !self.delivery.traces_enabled()
            || !self.public_graph(key)
        {
            return;
        }
        let level = match self.capture_config() {
            CaptureConfig::On { level, .. } => level,
            CaptureConfig::Off => Level::TRACE,
        };
        let mut encoder = Encoder::renumbering();
        let opening = encoder.opening(span, self.span_fields(key, request, command, tenant), opened);
        let live = Arc::new(LiveTrace {
            encoder: Mutex::new(encoder),
            delivery: self.delivery.clone(),
            graph: key.location.name.clone(),
            request,
            trace: stream,
        });
        let interest = Interest { targets: &[], names: &[], level, spans: true };
        if let Some(line) = opening {
            live.send(line);
        }
        let _ = attach(span, interest, live);
    }
}
