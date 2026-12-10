//! The graph backend and the controls of a session's tools.

use std::sync::Arc;

use context_api::{
    ApiError,
    Backend,
    Control,
    ControlReply,
    ControlRequest,
    ErrorKind,
    ErrorResponse,
    EventSink,
    Request,
    Response,
};
use context_daemon::ExecOptions;
use context_mcp::{
    Controls,
    DaemonAction,
};
use serde_json::{
    json,
    Value,
};

use super::Slot;
use crate::routes::error;

/// The graph backend of a session's tools.
pub(super) struct SlotBackend(pub(super) Arc<Slot>);

impl Backend for SlotBackend {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        self.0
            .state
            .execute_blocking(self.0.caller(), &self.0.access, request, &ExecOptions::default())
    }

    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        let opts = ExecOptions {
            on_event: Some(on_event),
            ..ExecOptions::default()
        };
        self.0
            .state
            .execute_blocking(self.0.caller(), &self.0.access, request, &opts)
    }
}

/// `context_daemon`, `context_open_graph` and `context_close_graph` of a
/// session: its own tenant's controls, within the token's permissions.
pub(super) struct SlotControls(pub(super) Arc<Slot>);

impl Controls for SlotControls {
    fn daemon(
        &self,
        action: DaemonAction,
    ) -> Result<Value, ErrorResponse> {
        match action {
            DaemonAction::Status | DaemonAction::Start => {
                let reply = self.control(Control::Status {})?;
                let ControlReply::Status { status } = reply else {
                    return Err(error(ErrorKind::Internal, "unexpected reply to status"));
                };
                Ok(json!({ "ok": { "daemon": {
                    "running": true,
                    "mode": "http",
                    "connected": true,
                    "status": status,
                } } }))
            },
            DaemonAction::Stop => Err(error(
                ErrorKind::Forbidden,
                "the daemon is stopped from its store socket (`context-cli daemon stop`), not over /v1/mcp",
            )),
        }
    }

    fn control(
        &self,
        control: Control,
    ) -> Result<ControlReply, ErrorResponse> {
        // Runs on a blocking thread of the runtime (the tools' control path).
        let slot = &self.0;
        tokio::runtime::Handle::current()
            .block_on(slot.state.control(slot.caller(), &slot.access, ControlRequest::new(control)))
            .into_result()
    }

    fn control_observed(
        &self,
        control: Control,
        on_event: EventSink,
    ) -> Result<ControlReply, ErrorResponse> {
        let slot = &self.0;
        let opts = ExecOptions { on_event: Some(on_event), ..Default::default() };
        tokio::runtime::Handle::current()
            .block_on(slot.state.control_with(slot.caller(), &slot.access, ControlRequest::new(control), opts))
            .into_result()
    }
}

/// The backend of the template: never used, every session has its own.
pub(super) struct Unbound;

impl Backend for Unbound {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        Response::from_result(request.id, Err(ApiError::Internal("no session".into())))
    }
}
