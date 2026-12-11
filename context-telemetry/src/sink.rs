//! Records, interest and in-memory or callback sinks.

use std::{
    error::Error,
    fmt,
    sync::{
        Arc,
        Mutex,
    },
    thread,
    time::SystemTime,
};

use tracing::{
    Level,
    Metadata,
    Span,
};

use crate::{
    Fields,
    Signal,
    attach,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordKind {
    Event,
    SpanNew,
    Enter,
    Exit,
    SpanClose,
}

/// An owned snapshot of an event or span lifecycle notification.
#[derive(Clone, Debug)]
pub struct Record {
    pub kind: RecordKind,
    pub name: &'static str,
    pub target: &'static str,
    pub level: Level,
    /// The affected span, or the event's parent span.
    pub span: Option<u64>,
    /// The parent of the affected span, for lifecycle notifications.
    pub parent: Option<u64>,
    pub fields: Fields,
    pub at: SystemTime,
    pub thread: Option<Arc<str>>,
    pub file: Option<&'static str>,
    pub line: Option<u32>,
}

thread_local! {
    static THREAD_NAME: Option<Arc<str>> = thread::current().name().map(Arc::from);
}

impl Record {
    pub(crate) fn new(
        kind: RecordKind,
        meta: &'static Metadata<'static>,
        span: Option<u64>,
    ) -> Self {
        Self {
            kind,
            name: meta.name(),
            target: meta.target(),
            level: *meta.level(),
            span,
            parent: None,
            fields: Fields::new(),
            at: SystemTime::now(),
            thread: THREAD_NAME.with(Clone::clone),
            file: meta.file(),
            line: meta.line(),
        }
    }
}

pub trait Sink: Send + Sync {
    /// Runs on the emitting thread. Keep work bounded and do not wait for
    /// locks held by code that can call this sink.
    fn record(&self, record: &Record);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Interest {
    /// Exact target names. An empty list matches every target.
    pub targets: &'static [&'static str],
    /// Exact event/span names. An empty list matches every name.
    pub names: &'static [&'static str],
    /// The most verbose level to collect.
    pub level: Level,
    pub spans: bool,
}

impl Interest {
    /// Subscribe to the signal's target, name, and level. Use `Signal::decode`
    /// to decode the matching event.
    pub fn signal<S: Signal>() -> Self {
        Self {
            targets: &[S::TARGET],
            names: &[S::NAME],
            level: S::LEVEL,
            spans: false,
        }
    }

    pub const fn all() -> Self {
        Self {
            targets: &[],
            names: &[],
            level: Level::TRACE,
            spans: true,
        }
    }

    pub(crate) fn matches(
        self,
        metadata: &Metadata<'_>,
    ) -> bool {
        (metadata.is_event() || self.spans)
            && *metadata.level() <= self.level
            && (self.targets.is_empty() || self.targets.contains(&metadata.target()))
            && (self.names.is_empty() || self.names.contains(&metadata.name()))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TelemetryError {
    MissingSinkLayer,
    DisabledSpan,
}

impl fmt::Display for TelemetryError {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        f.write_str(match self {
            Self::MissingSinkLayer => "the tracing dispatcher has no context-telemetry SinkLayer",
            Self::DisabledSpan => "cannot attach a telemetry sink to a disabled span",
        })
    }
}

impl Error for TelemetryError {}

#[derive(Default)]
pub struct Recorder {
    records: Mutex<Vec<Record>>,
}

impl Recorder {
    pub fn records(&self) -> Vec<Record> {
        self.records.lock().unwrap().clone()
    }

    pub fn signals<S: Signal>(&self) -> Vec<S> {
        self.records().iter().filter_map(S::decode).collect()
    }
}

impl Sink for Recorder {
    fn record(
        &self,
        record: &Record,
    ) {
        self.records.lock().unwrap().push(record.clone());
    }
}

/// Attach a recorder to the current span. Panics if there is no enabled
/// current span with `SinkLayer`; use `attach` for fallible setup.
pub fn record_current(interest: Interest) -> Arc<Recorder> {
    let recorder = Arc::new(Recorder::default());
    attach(&Span::current(), interest, recorder.clone())
        .expect("record_current requires an enabled span and SinkLayer");
    recorder
}

pub fn from_fn(f: impl Fn(&Record) + Send + Sync) -> impl Sink {
    FnSink(f)
}

struct FnSink<F>(F);

impl<F: Fn(&Record) + Send + Sync> Sink for FnSink<F> {
    fn record(
        &self,
        record: &Record,
    ) {
        (self.0)(record);
    }
}
