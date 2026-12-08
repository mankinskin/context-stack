//! A minimal client of the store socket: one control per connection, with
//! the admin scope. It serves `serve` attaching to a running daemon and
//! `context-cli daemon token …`; the general client path is `connect`
//! (plan task D4).

use std::{
    path::Path,
    time::Duration,
};

use context_api::{
    Control,
    ControlOutcome,
    ControlReply,
    ControlRequest,
    ControlResponse,
    ErrorKind,
    ErrorResponse,
};
use tokio::{
    io::{
        AsyncReadExt,
        AsyncWriteExt,
    },
    net::UnixStream,
};

use crate::routes::error;

/// How long one control may take (a forced `shutdown` waits for graphs
/// to save).
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

fn unavailable(
    socket: &Path,
    reason: impl std::fmt::Display,
) -> ErrorResponse {
    let mut response = error(
        ErrorKind::DaemonUnavailable,
        format!("cannot reach the daemon at {}: {reason}", socket.display()),
    );
    response.hints = vec![
        "is a daemon running for this store? start one with `context-cli daemon start` or `context-http daemon run`".into(),
    ];
    response
}

/// Send `control` to the daemon at `socket` and return its reply.
pub async fn call(
    socket: &Path,
    control: Control,
) -> Result<ControlReply, ErrorResponse> {
    let body = serde_json::to_vec(&ControlRequest::new(control))
        .map_err(|err| error(ErrorKind::Internal, format!("cannot encode the control: {err}")))?;
    let exchange = async {
        let mut stream = UnixStream::connect(socket).await.map_err(|err| unavailable(socket, err))?;
        let head = format!(
            "POST /v1/execute HTTP/1.1\r\nHost: daemon\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.map_err(|err| unavailable(socket, err))?;
        stream.write_all(&body).await.map_err(|err| unavailable(socket, err))?;
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).await.map_err(|err| unavailable(socket, err))?;
        Ok::<_, ErrorResponse>(reply)
    };
    let raw = tokio::time::timeout(CALL_TIMEOUT, exchange)
        .await
        .map_err(|_| unavailable(socket, "no answer in time"))??;
    let body = http_body(&raw).ok_or_else(|| unavailable(socket, "an invalid HTTP reply"))?;
    let response: ControlResponse = serde_json::from_slice(&body).map_err(|err| {
        error(ErrorKind::Internal, format!("the daemon sent an unreadable reply: {err}"))
    })?;
    match response.outcome {
        ControlOutcome::Ok(reply) => Ok(reply),
        ControlOutcome::Error(error) => Err(error),
    }
}

/// The body of an HTTP/1.1 reply that was read to the end of the
/// connection (`Content-Length`, chunked or until the close).
fn http_body(raw: &[u8]) -> Option<Vec<u8>> {
    let split = raw.windows(4).position(|window| window == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..split]).ok()?.to_ascii_lowercase();
    let body = &raw[split + 4..];
    if !head.starts_with("http/1.1 ") && !head.starts_with("http/1.0 ") {
        return None;
    }
    if !head.contains("transfer-encoding: chunked") {
        return Some(body.to_vec());
    }
    let mut decoded = Vec::new();
    let mut rest = body;
    loop {
        let line_end = rest.windows(2).position(|window| window == b"\r\n")?;
        let size = usize::from_str_radix(std::str::from_utf8(&rest[..line_end]).ok()?.split(';').next()?.trim(), 16).ok()?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            return Some(decoded);
        }
        decoded.extend_from_slice(rest.get(..size)?);
        rest = rest.get(size + 2..)?;
    }
}
