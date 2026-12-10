//! The request span of a host and its temporary sink.
//!
//! The host opens `request{request, tenant, graph, command}` around
//! `Graphs::execute`; graph code and the reader report inside it. [`HostSink`]
//! is attached to the span and keeps today's behaviour: it takes the host
//! lock to update the tracker and sends the legacy `read_progress` events
//! (C2 replaces it by request-local progress).

use std::{
    sync::{
        Arc,
        Mutex,
    },
    time::Instant,
};

use context_api::{
    command::{
        Command,
        Request,
        Response,
    },
    error::ApiError,
    event::EventSink,
    progress::plan_read,
    util::sync::lock,
};
use context_telemetry::{
    Interest,
    Record,
    Sink,
    attach,
};
use tracing::Level;

use super::{
    ExecOptions,
    Inner,
    TenantId,
    read_progress::{
        ReadFeed,
        ReadProgress,
    },
    state::GraphKey,
    wait::emit,
};
use crate::work::Event as WorkEvent;

/// The admitted run of a request.
pub(super) struct RequestRun<'a> {
    pub(super) key: &'a GraphKey,
    pub(super) run: u64,
    pub(super) tenant: Option<TenantId>,
    pub(super) opts: &'a ExecOptions,
}

/// Read and request signals.
const INTEREST: Interest = Interest {
    targets: &["context::read", "context::request"],
    level: Level::TRACE,
    spans: false,
};

impl Inner {
    /// Run `request` in its span; with `progress`, the host's sink observes
    /// the span.
    pub(super) fn execute_in_span(
        self: &Arc<Self>,
        run: RequestRun<'_>,
        request: Request,
        progress: bool,
    ) -> Response {
        let tenant = run.tenant.and_then(|tenant| self.lock().sessions.get(&tenant).map(|session| session.name.clone()));
        let span = tracing::debug_span!(
            "request",
            request = request.id,
            tenant = tenant.as_deref(),
            graph = %run.key.location.name,
            command = request.command.name(),
        );
        if progress {
            let sink = HostSink::new(self.clone(), &run, &request);
            if let Err(error) = attach(&span, INTEREST, Arc::new(sink)) {
                return Response::from_result(request.id, Err(ApiError::Internal(format!("request telemetry: {error}"))));
            }
        }
        span.in_scope(|| self.graphs.execute(request))
    }
}

/// Feeds the signals of one request to its work tracker and to the legacy
/// `read_progress` events: the request's `on_event` (else its tenant's
/// channels) and the host's event sink.
struct HostSink {
    inner: Arc<Inner>,
    key: GraphKey,
    run: u64,
    tenant: Option<TenantId>,
    on_event: Option<EventSink>,
    state: Mutex<(ReadFeed, ReadProgress)>,
}

impl HostSink {
    fn new(
        inner: Arc<Inner>,
        run: &RequestRun<'_>,
        request: &Request,
    ) -> Self {
        let items = match &request.command {
            Command::Read { inputs, split, .. } | Command::Create { inputs, split, .. } =>
                plan_read(inputs, *split)
                    .map(|plan| plan.inputs.into_iter().map(|input| (input.label, input.chars)).collect())
                    .unwrap_or_default(),
            _ => Vec::new(),
        };
        Self {
            inner,
            key: run.key.clone(),
            run: run.run,
            tenant: run.tenant,
            on_event: run.opts.on_event.clone(),
            state: Mutex::new((
                ReadFeed::new(items),
                ReadProgress::new(run.key.location.name.clone(), request.id),
            )),
        }
    }
}

impl Sink for HostSink {
    fn record(
        &self,
        record: &Record,
    ) {
        let (event, legacy) = {
            let mut state = lock(&self.state);
            let Some(event) = state.0.decode(record, Instant::now()) else {
                return;
            };
            let legacy = state.1.update(&event);
            (event, legacy)
        };
        let inner = &self.inner;
        let now = inner.clock.now();
        inner.with_running(&self.key, self.run, |running| {
            running.work_tracker.update(WorkEvent::Read(&event), now);
        });
        if let Some(legacy) = legacy {
            inner.deliver(self.tenant, self.on_event.as_ref(), &legacy);
            if let Some(sink) = &inner.events {
                emit(sink, &legacy);
            }
        }
        inner.changed.notify_all();
    }
}
