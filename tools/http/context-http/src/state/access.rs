//! Who a request is (its scope and token) and what each scope and token
//! permission allows.

use std::sync::Arc;

use context_api::{
    Command,
    Control,
    ErrorResponse,
    TokenPermission,
};
use tokio_util::sync::CancellationToken;

use crate::tokens::Grant;

/// Which operations a listener allows (plan §5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The store socket (same user): every command and control; requests
    /// are identified by the tenant secret in `Authorization`.
    Admin,
    /// A public TCP listener: graph commands, `hello`, `lease`, `release`,
    /// `close` and `status`, limited by the permissions of the client's
    /// token; the daemon-wide controls are refused.
    Client,
}

/// Who a request on a listener is: its scope and, on a public listener, the
/// token that authenticated it.
#[derive(Clone)]
pub struct Access {
    pub(super) scope: Scope,
    pub(super) grant: Option<Arc<Grant>>,
    /// Cancelled when the listener that accepted the request stops.
    stop: Option<CancellationToken>,
}

impl Access {
    /// Access through the store socket.
    pub fn admin() -> Self {
        Self {
            scope: Scope::Admin,
            grant: None,
            stop: None,
        }
    }

    pub(crate) fn client(
        grant: Arc<Grant>,
        stop: CancellationToken,
    ) -> Self {
        Self {
            scope: Scope::Client,
            grant: Some(grant),
            stop: Some(stop),
        }
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// The token behind the request (none on the socket).
    pub(crate) fn grant(&self) -> Option<&Arc<Grant>> {
        self.grant.as_ref()
    }

    /// Resolves when the request's token is revoked or its listener stops
    /// (never on the socket).
    pub(crate) async fn ended(&self) {
        let stopped = async {
            match &self.stop {
                Some(stop) => stop.cancelled().await,
                None => std::future::pending().await,
            }
        };
        let revoked = async {
            match &self.grant {
                Some(grant) => grant.revoked().cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = stopped => {},
            _ = revoked => {},
        }
    }

    /// Whether the token (if any) allows `needed`; `None` needs only a
    /// valid token.
    pub(super) fn check(
        &self,
        needed: Option<TokenPermission>,
    ) -> Result<(), ErrorResponse> {
        match &self.grant {
            Some(grant) => grant.require(needed),
            None => Ok(()),
        }
    }
}

/// Whether `command` is one of the trace-log commands, which read and
/// delete files in the daemon's store and are admin-scope only.
pub(super) fn is_log_command(command: &Command) -> bool {
    matches!(
        command.name(),
        "list_logs" | "get_log" | "query_log" | "analyze_log" | "search_logs" | "delete_log" | "delete_logs"
    )
}

/// The permission a client token needs for a graph command.
pub(super) fn command_permission(command: &Command) -> TokenPermission {
    match command {
        Command::Delete { .. }
        | Command::New { overwrite: true, .. }
        | Command::Create { overwrite: true, .. }
        | Command::Import { overwrite: true, .. } => TokenPermission::Delete,
        Command::New { .. }
        | Command::Create { .. }
        | Command::Import { .. }
        | Command::Read { .. }
        | Command::Save { .. }
        | Command::Close { .. } => TokenPermission::Write,
        Command::List
        | Command::Info { .. }
        | Command::Search { .. }
        | Command::Vertex { .. }
        | Command::Inputs { .. }
        | Command::Validate { .. }
        | Command::Render { .. }
        | Command::Export { .. } => TokenPermission::Query,
        // The trace-log commands: only their deletions change anything.
        other => match other.name() {
            "delete_log" | "delete_logs" => TokenPermission::Delete,
            _ => TokenPermission::Query,
        },
    }
}

/// What a client of a public listener needs for a control; `None` (outer):
/// the control is admin-only.
pub(super) fn control_permission(control: &Control) -> Option<Option<TokenPermission>> {
    match control {
        Control::Hello { .. } | Control::Release { .. } | Control::End {} => Some(None),
        Control::Lease { .. } | Control::Load { .. } | Control::Status {} => Some(Some(TokenPermission::Query)),
        Control::Close { .. } => Some(Some(TokenPermission::Write)),
        Control::Shutdown { .. }
        | Control::Configure { .. }
        | Control::Listen { .. }
        | Control::Unlisten { .. }
        | Control::TokenIssue { .. }
        | Control::TokenRevoke { .. }
        | Control::TokenList {} => None,
    }
}
