//! Tests of the client.

use context_api::{
    ErrorKind,
    ErrorResponse,
};

use super::errors::unreachable;

fn io(message: &str) -> ErrorResponse {
    ErrorResponse {
        kind: ErrorKind::Io,
        message: message.into(),
        hint: None,
        hints: Vec::new(),
        holder: None,
        eta_ms: None,
    }
}

#[test]
fn only_unreachable_requests_are_repeated() {
    assert!(unreachable(&io("cannot reach the store daemon at /s: refused")));
    assert!(!unreachable(&io(
        "cannot reach the store daemon at /s: reset; the request was sent, so its outcome is uncertain (it may or may not have run) and it was not retried"
    )));
    assert!(!unreachable(&io("disk full")));
}
