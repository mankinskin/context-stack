//! The errors of the client that are told apart or made up here.

use context_api::{
    ApiError,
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

pub(super) fn unexpected(what: &str) -> ErrorResponse {
    ErrorResponse::from(&ApiError::Internal(format!(
        "unexpected reply to {what}"
    )))
}
