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
    Interest,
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
        match self.request_span(run, &request) {
            Ok(span) => span.in_scope(|| {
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
            }),
            Err(error) => Response::from_result(request.id, Err(error)),
        }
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
}
