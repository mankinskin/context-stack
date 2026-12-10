//! Replies and errors: transport failures, explanations and foreign
//! replies.

use std::io::{
    self,
    Read,
};

use super::{
    RemoteBackend,
    transport::Endpoint,
};
use crate::{
    ErrorKind,
    ErrorResponse,
    Outcome,
    PROTOCOL_VERSION,
    Response,
};

pub(super) fn error(
    kind: ErrorKind,
    message: impl Into<String>,
    hint: Option<String>,
) -> ErrorResponse {
    ErrorResponse::new(kind, message).with_hint(hint)
}

/// Whether a failed HTTP request was certainly not sent (it failed while
/// connecting), so it did not run.
fn not_sent(err: &ureq::Error) -> bool {
    match err {
        ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed
        | ureq::Error::BadUri(_)
        | ureq::Error::Http(_) => true,
        ureq::Error::Timeout(timeout) =>
            matches!(timeout, ureq::Timeout::Resolve | ureq::Timeout::Connect),
        ureq::Error::Io(err) => matches!(
            err.kind(),
            io::ErrorKind::ConnectionRefused
                | io::ErrorKind::NotFound
                | io::ErrorKind::PermissionDenied
                | io::ErrorKind::AddrNotAvailable
        ),
        _ => false,
    }
}

impl RemoteBackend {
    /// A transport failure. A request that may change state and was
    /// (perhaps) sent has an uncertain outcome: it is not retried, and the
    /// error says so.
    fn failed(
        &self,
        err: impl std::fmt::Display,
        sent: bool,
        write: bool,
    ) -> ErrorResponse {
        let mut error = self.unreachable(err);
        if sent && write {
            error.message.push_str(
                "; the request was sent, so its outcome is uncertain (it may or may not have run) and it was not retried",
            );
            error.hint = Some(
                "check the graph (or `context-cli daemon status`) before running the request again".into(),
            );
        }
        error
    }

    pub(super) fn unreachable(
        &self,
        err: impl std::fmt::Display,
    ) -> ErrorResponse {
        match &self.endpoint {
            Endpoint::Tcp => error(
                ErrorKind::Io,
                format!("cannot reach server {}: {err}", self.url),
                Some(
                    "is `context-http serve` running? check --server / CONTEXT_SERVER"
                        .into(),
                ),
            ),
            #[cfg(unix)]
            Endpoint::Unix { socket, .. } => error(
                ErrorKind::Io,
                format!("cannot reach the store daemon at {}: {err}", socket.display()),
                Some(
                    "check it with `context-cli daemon status` and the daemon log (`.daemon.log` in the store, or `<name>.log` next to the socket)"
                        .into(),
                ),
            ),
        }
    }

    /// Adds a version hint to the rejection of a field or command the
    /// daemon does not know: requests reject unknown fields, so an older
    /// daemon refuses an option it does not have instead of ignoring it.
    pub(super) fn explain(
        &self,
        error: &mut ErrorResponse,
    ) {
        if error.kind != ErrorKind::InvalidInput
            || !(error.message.contains("unknown field") || error.message.contains("unknown variant"))
        {
            return;
        }
        let peer = match &self.peer {
            Some(peer) => format!("version {}, protocol {}", peer.version, peer.protocol),
            None => "an older version".into(),
        };
        let hints = [
            format!(
                "the daemon ({peer}) does not know a field or command that this client (version {}, protocol {PROTOCOL_VERSION}) sent: it is probably older",
                env!("CARGO_PKG_VERSION")
            ),
            "restart it with this version: `context-cli daemon stop`, then run the command again (see `context-cli daemon status`)".into(),
        ];
        error.hint = Some(hints[0].clone());
        error.hints.splice(0..0, hints);
    }

    /// Adds the `--token` hint to the rejection of a missing or invalid
    /// bearer token (status 401).
    pub(super) fn token_hint(
        &self,
        status: u16,
        error: &mut ErrorResponse,
    ) {
        if status == 401 && error.hint.is_none() {
            error.hint = Some(format!(
                "the server {} requires a bearer token: pass --token or set CONTEXT_TOKEN",
                self.url
            ));
        }
    }

    /// Decode a reply: a `Response` body for any status; transport errors
    /// and foreign bodies become `Io` errors naming the URL.
    pub(super) fn reply(
        &self,
        id: Option<u64>,
        result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
        write: bool,
    ) -> Response {
        let (status, body) = match self.read_reply(result, write) {
            Ok(reply) => reply,
            Err(err) => return Response::error(id, err),
        };
        match serde_json::from_str::<Response>(&body) {
            Ok(mut response) => {
                if let Outcome::Error(error) = &mut response.outcome {
                    self.token_hint(status, error);
                    self.explain(error);
                }
                response.id = response.id.or(id);
                response
            },
            Err(err) => Response::error(id, self.foreign(status, &body, err)),
        }
    }

    /// The status and body of a reply; `write`: the request may change
    /// state (see [`Self::failed`]).
    pub(super) fn read_reply(
        &self,
        result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
        write: bool,
    ) -> Result<(u16, String), ErrorResponse> {
        let response = result.map_err(|err| {
            let sent = !not_sent(&err);
            self.failed(err, sent, write)
        })?;
        let status = response.status().as_u16();
        let mut body = String::new();
        response
            .into_body()
            .into_reader()
            .read_to_string(&mut body)
            .map_err(|err| self.failed(err, true, write))?;
        Ok((status, body))
    }

    pub(super) fn foreign(
        &self,
        status: u16,
        body: &str,
        err: impl std::fmt::Display,
    ) -> ErrorResponse {
        let excerpt: String = body.chars().take(200).collect();
        error(
            ErrorKind::Io,
            format!(
                "unexpected reply from {} (HTTP {status}, {err}): {}",
                self.url,
                excerpt.trim()
            ),
            Some("is this URL a context server?".into()),
        )
    }
}
