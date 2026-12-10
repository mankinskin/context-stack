//! Open the request span and attach its progress observers.

use std::{
    sync::Arc,
    time::Instant,
};

use context_api::{
    command::{
        Command,
        Request,
        Response,
    },
    error::ApiError,
};
use context_telemetry::{
    CaptureConfig,
    Field,
    Fields,
    Interest,
    attach,
    emit,
    fields,
    layers::RequestTrace,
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
    read_progress::LegacyProgress,
    state::GraphKey,
};

pub(super) struct RequestRun<'a> {
    pub(super) key: &'a GraphKey,
    pub(super) admitted: &'a Admitted,
    pub(super) tenant: Option<TenantId>,
    pub(super) request: Option<u64>,
    pub(super) opts: &'a ExecOptions,
}

const INTEREST: Interest = Interest {
    targets: &["context::read", "context::request"],
    level: Level::TRACE,
    spans: false,
};

impl Inner {
    pub(super) fn execute_in_span(
        &self,
        run: &RequestRun<'_>,
        request: Request,
    ) -> Response {
        let span = match self.request_span(run, &request) {
            Ok(span) => span,
            Err(error) => return Response::from_result(request.id, Err(error)),
        };
        let trace = self.start_trace(run, &request, &span);
        let started = Instant::now();
        let response = span.in_scope(|| {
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
        });
        // The span's close is the last record of the trace.
        drop(span);
        if let Some(trace) = trace {
            let generation = self.graphs.open_generation(&run.key.location);
            traces::finish(&trace, response.is_ok(), started.elapsed(), generation);
        }
        response
    }

    pub(super) fn request_span(
        &self,
        run: &RequestRun<'_>,
        request: &Request,
    ) -> Result<Span, ApiError> {
        let (tenant, channels) = run.tenant.and_then(|tenant| {
            self.lock().sessions.get(&tenant).map(|session| {
                (Some(session.name.clone()), Some(session.channels.clone()))
            })
        }).unwrap_or_default();
        let span = tracing::debug_span!(
            "request",
            { fields::HOST } = self.id,
            { fields::REQUEST } = request.id,
            { fields::TENANT } = tenant.as_deref(),
            { fields::GRAPH } = %run.key.location.name,
            { fields::COMMAND } = request.command.name(),
        );
        span.follows_from(&self.span);
        let telemetry_error = |error| ApiError::Internal(format!("request telemetry: {error}"));
        attach(&span, INTEREST, Arc::new(run.admitted.progress.clone())).map_err(telemetry_error)?;
        if matches!(&request.command, Command::Read { .. } | Command::Create { .. }) {
            let legacy = LegacyProgress::new(run, request, channels, self.events.clone());
            attach(&span, INTEREST, Arc::new(legacy)).map_err(telemetry_error)?;
        }
        Ok(span)
    }

    /// The request-trace sink on `span`, if the process or host setting asks for one.
    fn start_trace(
        &self,
        run: &RequestRun<'_>,
        request: &Request,
        span: &Span,
    ) -> Option<Arc<RequestTrace>> {
        let CaptureConfig::On { level, retention } = self.capture.clone().unwrap_or_else(context_telemetry::capture) else {
            return None;
        };
        let command = request.command.name();
        if !traces::is_traced(command) {
            return None;
        }
        let tenant = run.tenant.and_then(|tenant| self.lock().sessions.get(&tenant).map(|session| session.name.clone()));
        let tenant = tenant.as_deref();
        let graph = run.key.location.name.as_str();
        let header = traces::Header {
            graph,
            request: request.id,
            tenant,
            command,
            daemon_version: &self.daemon.version,
            generation_before: self.graphs.open_generation(&run.key.location),
        };
        let mut fields = Fields::from([
            (fields::HOST, Field::U64(self.id)),
            (fields::GRAPH, Field::Str(graph.to_owned())),
            (fields::COMMAND, Field::Str(command.to_owned())),
        ]);
        fields.extend(request.id.map(|id| (fields::REQUEST, Field::U64(id))));
        fields.extend(tenant.map(|name| (fields::TENANT, Field::Str(name.to_owned()))));
        let trace = traces::start(&run.key.location.logs_dir(), retention, span, header, fields)?;
        let interest = Interest { targets: &[], level, spans: true };
        attach(span, interest, trace.clone()).ok()?;
        Some(trace)
    }
}
