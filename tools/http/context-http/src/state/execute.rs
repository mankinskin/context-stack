//! Executing graph commands of a caller: permission checks, the log line
//! and the host call.

use context_telemetry::fields;
use context_api::{
    types::Input,
    ApiError,
    Command,
    ErrorKind,
    ErrorResponse,
    Request,
    Response,
};
use context_daemon::{
    Caller,
    ExecOptions,
};

use super::{
    access::{
        command_permission,
        is_log_command,
        Access,
        Scope,
    },
    AppState,
};
use crate::routes::error;

/// Lines of the daemon log shown to socket clients in error hints.
const LOG_TAIL_LINES: usize = 8;

/// Bytes of the texts a command carries, the size the daemon log records
/// instead of the text.
fn input_bytes(command: &Command) -> usize {
    match command {
        Command::Read { inputs, .. } | Command::Create { inputs, .. } => inputs
            .iter()
            .map(|input| match input {
                Input::Text { text, .. } => text.len(),
                Input::File { .. } => 0,
            })
            .sum(),
        _ => 0,
    }
}

impl AppState {
    /// Execute a request anonymously on the socket (an implicit lease for
    /// the request).
    pub async fn execute(
        &self,
        request: Request,
    ) -> Response {
        self.execute_as(Caller::Anonymous, &Access::admin(), request, None).await
    }

    /// Execute a request of `caller` on the blocking pool; `wait_ms` bounds
    /// its waits for locks held by others. A client token needs the
    /// permission of the command.
    pub async fn execute_as(
        &self,
        caller: Caller,
        access: &Access,
        request: Request,
        wait_ms: Option<u64>,
    ) -> Response {
        let opts = ExecOptions { wait_ms, ..ExecOptions::default() };
        self.execute_with(caller, access, request, opts).await
    }

    /// [`Self::execute_as`] with all options of the request.
    pub(crate) async fn execute_with(
        &self,
        caller: Caller,
        access: &Access,
        request: Request,
        opts: ExecOptions,
    ) -> Response {
        let id = request.id;
        let state = self.clone();
        let access = access.clone();
        tokio::task::spawn_blocking(move || state.execute_blocking(caller, &access, request, &opts))
            .await
            .unwrap_or_else(|err| {
                Response::from_result(id, Err(ApiError::Internal(format!("execution task failed: {err}"))))
            })
    }

    /// [`Self::execute_as`] on the calling thread, which may block: the
    /// permission checks, the log line and the host call, shared with the
    /// tools of `/v1/mcp`.
    pub(crate) fn execute_blocking(
        &self,
        caller: Caller,
        access: &Access,
        request: Request,
        opts: &ExecOptions,
    ) -> Response {
        let id = request.id;
        if access.scope == Scope::Client && is_log_command(&request.command) {
            tracing::info!(
                { fields::TENANT } = %self.caller_label(caller),
                { fields::COMMAND } = request.command.name(),
                "request refused: trace-log commands are served on the store socket only"
            );
            return Response {
                id,
                outcome: context_api::Outcome::Error(error(
                    ErrorKind::Forbidden,
                    "trace-log commands are served on the store socket only (not on public listeners)",
                )),
            };
        }
        if let Err(error) = access.check(Some(command_permission(&request.command))) {
            tracing::info!(
                { fields::TENANT } = %self.caller_label(caller),
                { fields::COMMAND } = request.command.name(),
                "request refused: the token lacks the permission"
            );
            return Response {
                id,
                outcome: context_api::Outcome::Error(error),
            };
        }
        let label = self.caller_label(caller);
        let command = request.command.name();
        tracing::info!(
            { fields::TENANT } = %label,
            { fields::COMMAND } = command,
            { fields::GRAPH } = request.command.graph().unwrap_or("-"),
            { fields::BYTES } = input_bytes(&request.command),
            "request"
        );
        let mut response = self.inner.host.execute(caller, request, opts);
        if let context_api::Outcome::Error(error) = &mut response.outcome {
            tracing::info!(
                { fields::TENANT } = %label,
                { fields::COMMAND } = command,
                kind = ?error.kind,
                "request failed"
            );
            self.add_log_tail(access, error);
        }
        response
    }

    /// For failures of the daemon itself, a socket client gets the end of
    /// the daemon log in the hints; a public client does not (it may be
    /// anyone with a token). The log holds no input text, token or secret.
    pub(super) fn add_log_tail(
        &self,
        access: &Access,
        error: &mut ErrorResponse,
    ) {
        if access.scope != Scope::Admin || !matches!(error.kind, ErrorKind::Internal | ErrorKind::Io | ErrorKind::Corrupt)
        {
            return;
        }
        let path = self.inner.daemon.log.clone();
        let Some(tail) = read_tail(&path, LOG_TAIL_LINES) else { return };
        error.hints.push(format!("the end of the daemon log {}:\n{tail}", path.display()));
    }

    /// Names of the open graphs.
    pub async fn open_graphs(&self) -> Vec<String> {
        let host = self.inner.host.clone();
        tokio::task::spawn_blocking(move || host.graphs().open_graphs())
            .await
            .unwrap_or_default()
    }
}

/// The last `lines` lines of a file (its last 4 KiB at most).
fn read_tail(
    path: &std::path::Path,
    lines: usize,
) -> Option<String> {
    use std::io::{
        Read,
        Seek,
        SeekFrom,
    };
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(4096))).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let tail: Vec<&str> = text.lines().rev().take(lines).collect();
    (!tail.is_empty()).then(|| tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
}
