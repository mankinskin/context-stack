//! `context-mcp` — MCP server for context-engine graphs.
//!
//! Exposes the `context-api` command surface to agents as typed MCP tools
//! (`context_search`, `context_read`, …) plus a raw `context_execute`
//! escape hatch. Every tool returns the `context_api::Response` JSON
//! unchanged (compact), subject to an output budget.
//!
//! ```text
//! MCP client ──stdio──► ContextServer (rmcp tools)
//!                           │ spawn_blocking
//!                           ▼
//!                  Arc<dyn Backend>   ← DaemonClient: `context_api::connect`,
//!                                       lazily, on the first graph tool call
//!                                     ← any other Backend (`with_backend`)
//! ```
//!
//! The server is only a client of the store daemon (`--daemon`, default
//! `start`; plan §5.5): it holds no graph unless it runs with
//! `--daemon off`, and it hosts no daemon. stdout is reserved for MCP
//! JSON-RPC; log to stderr only.
//!
//! Plan: `context-api/agents/plans/20261126_PLAN_CONTEXT_TOOLS/05_MCP.md`.

mod backend;
mod budget;
mod params;
mod server;

use std::{
    path::PathBuf,
    time::Duration,
};

use context_api::DaemonMode;
use rmcp::{
    ServiceExt,
    transport::stdio,
};

pub use self::{
    backend::DaemonClient,
    params::*,
    server::{
        Controls,
        ContextServer,
    },
};

/// Default output budget of one tool result in bytes.
pub const DEFAULT_MAX_OUTPUT: usize = 32 * 1024;
/// Default hard vertex cap of `context_render`.
pub const DEFAULT_RENDER_CAP: usize = 200;

/// Configuration of the MCP server.
#[derive(Debug, Clone)]
pub struct McpConfig {
    /// Directory of `<name>.ctx` graphs.
    pub store_dir: PathBuf,
    /// How the server uses the store daemon (`--daemon`).
    pub daemon: DaemonMode,
    /// How long a first call waits for a daemon to start or answer.
    pub start_timeout: Duration,
    /// Name this server registers with at the daemon (`None`: `pid-<pid>`).
    pub tenant_name: Option<String>,
    /// `files` inputs are read by this server below this directory (relative
    /// paths are resolved against it) and sent as text; `None` refuses file
    /// inputs.
    pub allow_fs: Option<PathBuf>,
    /// Maximum size of one tool result in bytes; larger results are
    /// truncated item-wise.
    pub max_output: usize,
    /// Register `context_delete_graph` and allow destructive overwrites.
    pub allow_delete: bool,
    /// Hard vertex cap of rendering (`None`: the API default gate only).
    pub render_cap: Option<usize>,
}

impl McpConfig {
    pub fn new(store_dir: impl Into<PathBuf>) -> Self {
        Self {
            store_dir: store_dir.into(),
            daemon: DaemonMode::Start,
            start_timeout: context_api::connect::DEFAULT_START_TIMEOUT,
            tenant_name: None,
            allow_fs: None,
            max_output: DEFAULT_MAX_OUTPUT,
            allow_delete: false,
            render_cap: Some(DEFAULT_RENDER_CAP),
        }
    }
}

impl Default for McpConfig {
    fn default() -> Self {
        Self::new(".context-engine")
    }
}

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Serve the tools over stdio until the client disconnects. Nothing is
/// connected before the first graph tool call.
pub async fn run_stdio(config: McpConfig) -> Result<(), BoxError> {
    tracing::info!(
        store = %config.store_dir.display(),
        daemon = %config.daemon,
        "context-mcp serving on stdio"
    );
    serve_stdio(ContextServer::new(config)).await
}

/// Serve a configured server (e.g. [`ContextServer::with_backend`] over a
/// remote backend: proxy mode) over stdio until the client disconnects,
/// then release its leases ([`ContextServer::shutdown`]).
pub async fn serve_stdio(server: ContextServer) -> Result<(), BoxError> {
    let service = server.clone().serve(stdio()).await?;
    let waited = service.waiting().await;
    server.shutdown().await;
    waited?;
    Ok(())
}

/// A byte size for `--max-output`: `32768`, `64KiB`, `1MiB` (K/KB/KiB and
/// M/MB/MiB are binary).
pub fn parse_size(text: &str) -> Result<usize, String> {
    let text = text.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: usize = number
        .parse()
        .map_err(|_| format!("invalid size '{text}'"))?;
    let factor = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        _ =>
            return Err(format!(
                "invalid size unit in '{text}' (use B, KiB or MiB)"
            )),
    };
    number
        .checked_mul(factor)
        .ok_or_else(|| format!("size '{text}' is too large"))
}
