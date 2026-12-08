//! The errors of the client that are told apart or made up here.

use context_api::{
    ApiError,
    DaemonMode,
    ErrorKind,
    ErrorResponse,
};

/// A failure to reach the daemon (not an error the daemon answered), which
/// the client did not mark as having an uncertain outcome: the request did
/// not run, or is a query.
pub(super) fn unreachable(error: &ErrorResponse) -> bool {
    error.kind == ErrorKind::Io
        && error.message.starts_with("cannot reach ")
        && !error.message.contains("outcome is uncertain")
}

pub(super) fn not_a_daemon(mode: DaemonMode) -> ErrorResponse {
    let mut error = ErrorResponse::from(&ApiError::Unsupported(match mode {
        DaemonMode::Off => "this MCP server runs with --daemon off and uses no daemon".into(),
        _ => "this MCP server runs its graphs in process (no daemon runs, and mode auto starts none)".into(),
    }));
    error.hint = Some("call context_daemon with action start, or run the server with --daemon start".into());
    error
}

pub(super) fn unexpected(what: &str) -> ErrorResponse {
    ErrorResponse::from(&ApiError::Internal(format!(
        "unexpected reply to {what}"
    )))
}
