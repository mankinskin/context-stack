use std::{
    sync::{
        Arc,
        Mutex,
    },
    time::{
        Duration,
        SystemTime,
    },
};

use context_api::util::sync::lock;
use context_telemetry::{
    CaptureConfig,
    Field,
    Fields,
    Interest,
    Record,
    RecordKind,
    Sink,
    attach,
    fields,
    layers::RequestTrace,
};
use tracing::Span;

use super::{
    Inner,
    state::GraphKey,
};
use crate::traces;

pub(super) struct Trace {
    trace: Arc<RequestTrace>,
    outcome: Mutex<Option<(bool, Duration, Option<u64>)>>,
}

impl Trace {
    pub(super) fn end(
        &self,
        ok: bool,
        elapsed: Duration,
        generation: Option<u64>,
    ) {
        *lock(&self.outcome) = Some((ok, elapsed, generation));
    }
}

impl Sink for Trace {
    fn record(
        &self,
        record: &Record,
    ) {
        self.trace.record(record);
        if record.kind == RecordKind::SpanClose
            && record.name == "request"
            && let Some((ok, elapsed, generation)) = lock(&self.outcome).take()
        {
            // A timer emission may briefly keep the request span alive.
            traces::finish(&self.trace, ok, elapsed, generation);
        }
    }
}

impl Inner {
    /// The fields of the request span, for the `span_new` line the sinks
    /// attached to it cannot observe.
    pub(super) fn span_fields(
        &self,
        key: &GraphKey,
        request: Option<u64>,
        command: &str,
        tenant: Option<&str>,
    ) -> Fields {
        let mut fields = Fields::from([
            (fields::HOST, Field::U64(self.id)),
            (fields::GRAPH, Field::Str(key.location.name.clone())),
            (fields::COMMAND, Field::Str(command.to_owned())),
        ]);
        fields.extend(request.map(|id| (fields::REQUEST, Field::U64(id))));
        fields.extend(tenant.map(|name| (fields::TENANT, Field::Str(name.to_owned()))));
        fields
    }

    pub(super) fn capture_config(&self) -> CaptureConfig {
        self.capture.clone().unwrap_or_else(context_telemetry::capture)
    }

    pub(super) fn start_trace(
        &self,
        key: &GraphKey,
        request: Option<u64>,
        command: &str,
        tenant: Option<&str>,
        span: &Span,
        opened: SystemTime,
        stream: u64,
    ) -> Option<Arc<Trace>> {
        if span.is_disabled() || !traces::is_traced(command) {
            return None;
        }
        let CaptureConfig::On { level, retention } = self.capture_config() else {
            return None;
        };
        let graph = key.location.name.as_str();
        let header = traces::Header {
            graph,
            request,
            tenant,
            command,
            daemon_version: &self.daemon.version,
            trace: stream,
            generation_before: self.graphs.open_generation(&key.location),
        };
        let fields = self.span_fields(key, request, command, tenant);
        let trace = traces::start(&key.location.logs_dir(), retention, span, header, fields, opened)?;
        let trace = Arc::new(Trace { trace, outcome: Mutex::default() });
        let interest = Interest { targets: &[], names: &[], level, spans: true };
        attach(span, interest, trace.clone()).ok()?;
        Some(trace)
    }
}
