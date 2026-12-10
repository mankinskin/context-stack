//! Error model of the context API.
//!
//! [`ApiError`] is the single error type of the daemon's
//! `context_daemon::Graphs::execute`.
//! Transports never inspect the variants: they serialize an
//! [`ErrorResponse`] whose [`ErrorKind`] maps to exit codes (CLI) and status
//! codes (HTTP).

use std::{
    fmt,
    time::Duration,
};

use serde::{
    Deserialize,
    Serialize,
};

use crate::{
    control::{
        WaitHolder,
        WaitReason,
    },
    display::duration_text,
    ts_export,
};

/// The message of [`ApiError::Busy`].
fn busy_message(
    graph: &str,
    holder: &Option<WaitHolder>,
    eta_ms: &Option<u64>,
    reason: &Option<WaitReason>,
) -> String {
    match reason {
        Some(WaitReason::ExclusiveLease) => {
            let tenant = holder
                .as_ref()
                .and_then(|holder| holder.tenant.as_deref())
                .unwrap_or("another client");
            let end = match eta_ms {
                Some(ms) => format!("releases it or after {}", duration_text(Duration::from_millis(*ms))),
                None => "releases it".to_string(),
            };
            format!("graph '{graph}' is held by an exclusive lease of {tenant}; it ends when the holder {end}")
        },
        Some(WaitReason::WriterQueue) => format!("too many queued requests of this client on '{graph}'"),
        _ => format!("graph '{graph}' is in use by another command; retry when it finishes"),
    }
}

/// Errors of every command.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("graph '{graph}' not found")]
    GraphNotFound { graph: String },

    #[error("graph '{graph}' already exists")]
    GraphExists { graph: String },

    /// Another process holds the graph's lock; `pid` is the holding process
    /// if the kernel names it. `eta_ms` is absent when the wait cannot be
    /// estimated.
    #[error("graph '{graph}' is locked by another process")]
    Locked {
        graph: String,
        pid: Option<u32>,
        eta_ms: Option<u64>,
    },

    /// Another command or tenant uses the graph. `reason` names what the
    /// request waited for, if known; it selects the message.
    #[error("{}", busy_message(.graph, .holder, .eta_ms, .reason))]
    Busy {
        graph: String,
        holder: Option<WaitHolder>,
        eta_ms: Option<u64>,
        reason: Option<WaitReason>,
    },

    /// The graph is being closed (daemon); the next request loads it again.
    #[error("graph '{graph}' is being closed; retry to load it again")]
    Closed { graph: String, eta_ms: Option<u64> },

    /// The requested store daemon cannot be reached or started.
    #[error("daemon unavailable for store {store}: {reason}")]
    DaemonUnavailable {
        store: String,
        reason: String,
        hints: Vec<String>,
    },

    /// The daemon speaks another protocol version than the client.
    #[error("daemon incompatible: daemon {daemon}, client {client}")]
    DaemonIncompatible {
        daemon: String,
        client: String,
        hints: Vec<String>,
    },

    /// The tenant secret is unknown or its tenant has ended.
    #[error("unknown tenant: it has ended or never registered")]
    UnknownTenant,

    /// A row-model workspace directory from before the positioned stack.
    #[error("'{graph}' is a legacy workspace; re-create the graph from its source text with `context-cli create`")]
    LegacyWorkspace { graph: String },

    #[error("vertex {vertex} not found")]
    VertexNotFound { vertex: String },

    /// A text vertex reference that is not a vertex; `host` is the narrowest
    /// vertex containing it, if any.
    #[error("'{text}' is not a vertex{}", host.as_ref().map(|h| format!("; it occurs inside {h}")).unwrap_or_default())]
    NotAVertex { text: String, host: Option<String> },

    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// A file input was refused (no file access configured, or outside the
    /// allowed directory).
    #[error("file access refused: {0}")]
    FileAccess(String),

    /// The render or export gate refused the request.
    #[error("graph too large to render: {vertices} vertices, {label_chars} label chars (limit {max_vertices} vertices / {max_label_chars} chars)")]
    TooLarge {
        vertices: usize,
        label_chars: usize,
        max_vertices: usize,
        max_label_chars: usize,
    },

    /// A graph file is unreadable (bad magic, version, checksum or content).
    #[error("corrupt graph file '{path}': {reason}")]
    Corrupt { path: String, reason: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("log error: {0}")]
    Log(#[from] LogError),

    #[error("unsupported: {0}")]
    Unsupported(String),

    /// A bug: an invariant failed or an algorithm panicked.
    #[error("internal error: {0}")]
    Internal(String),
}

ts_export! {
    /// Error category, stable across transports.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum ErrorKind {
        NotFound,
        AlreadyExists,
        Locked,
        InvalidInput,
        Forbidden,
        TooLarge,
        Corrupt,
        Io,
        Unsupported,
        Internal,
        /// The graph is being closed by the daemon.
        Closed,
        DaemonUnavailable,
        DaemonIncompatible,
        UnknownTenant,
        /// The token already has its limit of live tenants.
        TooManyTenants,
        /// A kind this version does not know (a newer peer).
        #[serde(other)]
        Unknown,
    }
}

impl ApiError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            ApiError::GraphNotFound { .. }
            | ApiError::VertexNotFound { .. }
            | ApiError::NotAVertex { .. } => ErrorKind::NotFound,
            ApiError::GraphExists { .. } => ErrorKind::AlreadyExists,
            ApiError::Locked { .. } | ApiError::Busy { .. } => ErrorKind::Locked,
            ApiError::LegacyWorkspace { .. } | ApiError::InvalidInput(_) =>
                ErrorKind::InvalidInput,
            ApiError::FileAccess(_) => ErrorKind::Forbidden,
            ApiError::TooLarge { .. } => ErrorKind::TooLarge,
            ApiError::Corrupt { .. } => ErrorKind::Corrupt,
            ApiError::Io(_) => ErrorKind::Io,
            ApiError::Log(LogError::FileNotFound { .. }) => ErrorKind::NotFound,
            ApiError::Log(LogError::QueryError(_) | LogError::InvalidFilename { .. }) =>
                ErrorKind::InvalidInput,
            ApiError::Log(_) => ErrorKind::Io,
            ApiError::Unsupported(_) => ErrorKind::Unsupported,
            ApiError::Internal(_) => ErrorKind::Internal,
            ApiError::Closed { .. } => ErrorKind::Closed,
            ApiError::DaemonUnavailable { .. } => ErrorKind::DaemonUnavailable,
            ApiError::DaemonIncompatible { .. } => ErrorKind::DaemonIncompatible,
            ApiError::UnknownTenant => ErrorKind::UnknownTenant,
        }
    }

    /// A suggestion for the user, if there is a standard one.
    pub fn hint(&self) -> Option<String> {
        match self {
            ApiError::GraphNotFound { graph } => Some(format!(
                "create it with `context-cli new {graph}` or pass --create to read"
            )),
            ApiError::TooLarge { .. } => Some(
                "render a subgraph with --root \"<text>\" [--depth N], or pass --force"
                    .into(),
            ),
            _ => self.hints().into_iter().next(),
        }
    }

    /// All instructions for the user (empty if there are none).
    pub fn hints(&self) -> Vec<String> {
        match self {
            ApiError::DaemonUnavailable { hints, .. }
            | ApiError::DaemonIncompatible { hints, .. } => hints.clone(),
            ApiError::UnknownTenant =>
                vec!["register again with `hello`".into()],
            _ => Vec::new(),
        }
    }

    /// The estimated wait in milliseconds, if known.
    pub fn eta_ms(&self) -> Option<u64> {
        match self {
            ApiError::Locked { eta_ms, .. }
            | ApiError::Busy { eta_ms, .. }
            | ApiError::Closed { eta_ms, .. } => *eta_ms,
            _ => None,
        }
    }

    /// Who the request waits for, if known.
    pub fn holder(&self) -> Option<WaitHolder> {
        match self {
            ApiError::Busy { holder, .. } => holder.clone(),
            ApiError::Locked { pid: Some(pid), .. } => Some(WaitHolder {
                pid: Some(*pid),
                ..WaitHolder::default()
            }),
            _ => None,
        }
    }
}

ts_export! {
    /// Serializable error of a [`crate::Response`].
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct ErrorResponse {
        pub kind: ErrorKind,
        pub message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hint: Option<String>,
        /// All instructions; `hint` is the first. Absent from older peers.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[cfg_attr(feature = "ts-gen", ts(as = "Option<Vec<String>>", optional))]
        pub hints: Vec<String>,
        /// Who the request waits for (`Busy`, `Locked`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub holder: Option<WaitHolder>,
        /// Estimated wait in milliseconds; absent when unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
        pub eta_ms: Option<u64>,
    }
}

impl ErrorResponse {
    /// An error of `kind` without hints, holder or estimate.
    pub fn new(
        kind: ErrorKind,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            message: message.into(),
            hint: None,
            hints: Vec::new(),
            holder: None,
            eta_ms: None,
        }
    }

    /// Sets the hint (`None` keeps the error without one).
    pub fn with_hint(
        mut self,
        hint: impl Into<Option<String>>,
    ) -> Self {
        self.hint = hint.into();
        self
    }
}

impl From<&ApiError> for ErrorResponse {
    fn from(err: &ApiError) -> Self {
        Self {
            kind: err.kind(),
            message: err.to_string(),
            hint: err.hint(),
            hints: err.hints(),
            holder: err.holder(),
            eta_ms: err.eta_ms(),
        }
    }
}

impl fmt::Display for ErrorResponse {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        write!(f, "{}", self.message)?;
        if self.hints.is_empty() {
            if let Some(hint) = &self.hint {
                write!(f, "\nhint: {hint}")?;
            }
        } else {
            for hint in &self.hints {
                write!(f, "\nhint: {hint}")?;
            }
        }
        Ok(())
    }
}

/// Errors of log operations.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    #[error("log file not found: '{filename}'")]
    FileNotFound { filename: String },

    #[error("invalid log file name '{filename}': {reason}")]
    InvalidFilename { filename: String, reason: String },

    #[error("log I/O error: {0}")]
    IoError(#[from] std::io::Error),

    #[error("'{filename}' is not a trace/v1 file (line {line}): {reason}")]
    InvalidTrace {
        filename: String,
        line: usize,
        reason: String,
    },

    #[error("JQ query error: {0}")]
    QueryError(String),

    #[error("log directory error: {0}")]
    DirectoryError(String),
}
