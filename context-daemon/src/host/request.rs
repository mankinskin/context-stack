//! Open the request span and attach its progress observers.

use std::{
    sync::{
        Arc,
        Weak,
        atomic::Ordering,
    },
    time::{
        Instant,
        SystemTime,
    },
};

use context_api::{
    command::{Request, Response},
    error::ApiError,
    types::Input,
};
use context_telemetry::{
    Interest,
    Signal,
    attach,
    emit,
    fields,
};
use tracing::{
    Level,
    Span,
};

use crate::{
    graphs::PendingInputs,
    signals::RequestFinished,
    traces,
};

use super::{
    ExecOptions,
    Inner,
    TenantId,
    access::Access,
    admission::Admitted,
    delivery::{Registration, Route},
    state::GraphKey,
};

pub(super) struct RequestRun<'a> {
    pub(super) key: &'a GraphKey,
    pub(super) admitted: &'a Admitted,
    pub(super) request: Option<u64>,
    pub(super) opts: &'a ExecOptions,
}

#[derive(Clone)]
pub(super) struct RequestEvents {
    pub(super) span: Weak<Span>,
    pub(super) id: u64,
    pub(super) route: Arc<Route>,
    pub(super) request: Option<u64>,
    pub(super) graph: String,
}

pub(super) fn labels(inputs: &[Input]) -> Vec<String> {
    inputs.iter().enumerate().map(|(index, input)| match input {
        Input::Text { label: Some(label), .. } => label.clone(),
        _ => format!("input {}", index + 1),
    }).collect()
}

const INTEREST: Interest = Interest {
    targets: &["context::read", "context::request"],
    names: &[
        context_read::ReadSet::NAME,
        context_read::ReadSequence::NAME,
        context_read::ReadStep::NAME,
        context_read::ReadDone::NAME,
        crate::signals::RequestCreated::NAME,
        crate::signals::RequestSaving::NAME,
    ],
    level: Level::TRACE,
    spans: false,
};

impl Inner {
    pub(super) fn with_request<T>(
        &self,
        key: &GraphKey,
        tenant: Option<TenantId>,
        id: Option<u64>,
        command: &str,
        labels: Vec<String>,
        opts: &ExecOptions,
        received: Instant,
        trace_result: Option<fn(&T) -> bool>,
        f: impl FnOnce() -> T,
    ) -> T {
        let session = self.session_channels(tenant);
        let span = Arc::new(self.new_request_span(key, id, command, session.as_ref().map(|(name, _)| name.as_str())));
        let started = Instant::now();
        let opened = SystemTime::now();
        let stream = self.next_trace.fetch_add(1, Ordering::Relaxed);
        let trace = trace_result.and_then(|outcome| {
            let tenant = session.as_ref().map(|(name, _)| name.as_str());
            self.start_trace(key, id, command, tenant, &span, opened, stream).map(|trace| (outcome, trace))
        });
        if trace_result.is_some() && traces::is_traced(command) {
            self.start_live_trace(key, id, command, session.as_ref().map(|(name, _)| name.as_str()), &span, opened, stream);
        }
        // A reentrant call from another tracing subscriber may not create
        // spans, but its functional result does not depend on telemetry.
        let _registration: Option<Registration<'_>> = span.id().map(|_| {
            self.delivery.register(
                &span,
                opts.on_event.clone(),
                session.as_ref().map(|(_, channels)| channels),
                received,
                labels,
                opts.observe.clone(),
            )
        });
        let result = span.in_scope(f);
        if let Some((success, trace)) = trace {
            trace.end(success(&result), started.elapsed(), self.graphs.open_generation(&key.location));
        }
        result
    }

    pub(super) fn public_graph(
        &self,
        key: &GraphKey,
    ) -> bool {
        self.graphs.store().resolve(&key.location.name)
            .is_ok_and(|location| location.path == key.location.path)
    }

    pub(super) fn in_host<T>(
        &self,
        f: impl FnOnce() -> T,
    ) -> T {
        let dispatch = self.span.with_subscriber(|(_, dispatch)| dispatch.clone())
            .expect("an enabled host span");
        tracing::dispatcher::with_default(&dispatch, || self.span.in_scope(f))
    }

    fn new_request_span(
        &self,
        key: &GraphKey,
        id: Option<u64>,
        command: &str,
        tenant: Option<&str>,
    ) -> Span {
        tracing::debug_span!(
            parent: &self.span,
            "request",
            { fields::HOST } = self.id,
            { fields::REQUEST } = id,
            { fields::TENANT } = tenant,
            { fields::GRAPH } = %key.location.name,
            { fields::COMMAND } = command,
        )
    }

    fn session_channels(
        &self,
        tenant: Option<TenantId>,
    ) -> Option<(String, super::state::Channels)> {
        self.lock().sessions.get(&tenant?).map(|session| {
            (session.name.clone(), session.channels.clone())
        })
    }

    pub(super) fn request_events(
        &self,
        key: &GraphKey,
        request: Option<u64>,
    ) -> Option<RequestEvents> {
        let id = Span::current().id()?.into_u64();
        let route = self.delivery.route(Some(id))?;
        Some(RequestEvents { span: route.span.clone(), id, route, request, graph: key.location.name.clone() })
    }

    pub(super) fn execute_in_span(
        &self,
        run: &RequestRun<'_>,
        request: Request,
    ) -> Response {
        let span = Span::current();
        if self.delivery.route(span.id().map(|id| id.into_u64())).is_some()
            && let Err(error) = self.attach_request_sinks(&span, run)
        {
            return Response::from_result(request.id, Err(error));
        }
        let started = Instant::now();
        let pending = match Access::of(&request.command) {
            Access::Query => self.pending_source(),
            _ => PendingInputs::none(),
        };
        let response = self.graphs.execute_with(request, pending);
        emit!(RequestFinished {
            ok: response.is_ok(),
            ms: started.elapsed().as_millis() as u64,
        });
        run.admitted.progress.flush_transitions();
        response
    }

    #[cfg(test)]
    pub(super) fn request_span(
        &self,
        run: &RequestRun<'_>,
        request: &Request,
    ) -> Result<Span, ApiError> {
        let span = self.new_request_span(
            run.key,
            request.id,
            request.command.name(),
            None,
        );
        self.attach_request_sinks(&span, run)?;
        Ok(span)
    }

    fn attach_request_sinks(
        &self,
        span: &Span,
        run: &RequestRun<'_>,
    ) -> Result<(), ApiError> {
        let telemetry_error = |error| ApiError::Internal(format!("request telemetry: {error}"));
        self.attach_progress(span, &run.admitted).map_err(telemetry_error)
    }

    pub(super) fn attach_progress(
        &self,
        span: &Span,
        admitted: &Admitted,
    ) -> Result<(), ApiError> {
        attach(span, INTEREST, Arc::new(admitted.progress.clone()))
            .map_err(|error| ApiError::Internal(format!("request telemetry: {error}")))
    }
}
