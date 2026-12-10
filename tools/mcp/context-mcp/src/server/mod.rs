//! The rmcp server handler and its tools.

mod controls;
mod files;
mod progress;
mod results;
#[cfg(test)]
mod tests;
mod tools;

use std::sync::Arc;

use context_api::{
    Backend,
    Command,
    Control,
    ControlReply,
    ErrorKind,
    ErrorResponse,
    Request,
    Response,
};
use rmcp::{
    Peer,
    RoleServer,
    handler::server::router::tool::ToolRouter,
    model::{
        CallToolResult,
        ProgressToken,
    },
};

use self::{
    progress::{
        PROGRESS_INTERVAL,
        Progress,
        observe,
    },
    results::{
        error_response,
        plain_graph,
    },
};
use crate::{
    DaemonClient,
    McpConfig,
    params::*,
};

/// The backend of every tool call: [`DaemonClient`] in the stdio server, or
/// any other [`context_api::Backend`] passed to
/// [`ContextServer::with_backend`] (a proxy, or the daemon's own session
/// for `/v1/mcp`); the tool code stays unchanged.
type SharedBackend = Arc<dyn Backend>;

/// What `context_daemon`, `context_open_graph` and `context_close_graph`
/// need besides the graph [`Backend`]. [`DaemonClient`] implements it over
/// `context_api::connect`; a host of the tool handlers implements it over
/// its own daemon.
pub trait Controls: Send + Sync {
    /// `context_daemon`: the JSON of the result (`{"ok": …}`).
    fn daemon(
        &self,
        action: DaemonAction,
    ) -> Result<serde_json::Value, ErrorResponse>;

    /// A lease or close control of this server's tenant.
    fn control(
        &self,
        control: Control,
    ) -> Result<ControlReply, ErrorResponse>;

    fn control_observed(
        &self,
        control: Control,
        _on_event: context_api::EventSink,
    ) -> Result<ControlReply, ErrorResponse> {
        self.control(control)
    }

    /// Notes for the agent since the last call (a renewed registration,
    /// lost pinned leases); shown with the next tool result.
    fn take_notes(&self) -> Vec<String> {
        Vec::new()
    }

    /// The server ends: give up what it holds.
    fn shutdown(&self) {}
}

/// The MCP server handler. Serve it with any rmcp transport
/// (`server.serve(transport)`); [`crate::run_stdio`] uses stdio.
#[derive(Clone)]
pub struct ContextServer {
    backend: SharedBackend,
    controls: Option<Arc<dyn Controls>>,
    config: Arc<McpConfig>,
    tool_router: ToolRouter<Self>,
}


impl ContextServer {
    /// A client of the store's daemon (`config.daemon`): it connects
    /// before the first graph tool call, not now.
    pub fn new(config: McpConfig) -> Self {
        let client = Arc::new(DaemonClient::new(&config));
        Self::with_backend(client.clone(), config).with_controls(client)
    }

    /// Serve the tools over any backend (a daemon client, a remote server,
    /// or a host's own session). `config` still governs the MCP-side
    /// policies (output budget, delete, file paths, render cap). Without
    /// [`Self::with_controls`] the daemon tools report that they need a
    /// daemon.
    pub fn with_backend(
        backend: Arc<dyn Backend>,
        config: McpConfig,
    ) -> Self {
        let mut tool_router = Self::tool_router();
        if !config.allow_delete {
            tool_router.remove_route("context_delete_graph");
        }
        Self {
            backend,
            controls: None,
            config: Arc::new(config),
            tool_router,
        }
    }

    /// The same tools and policies over another backend, without building
    /// the tool router again (a host that serves many sessions).
    pub fn for_backend(
        &self,
        backend: Arc<dyn Backend>,
    ) -> Self {
        Self {
            backend,
            controls: None,
            config: self.config.clone(),
            tool_router: self.tool_router.clone(),
        }
    }

    /// The controls behind `context_daemon`, `context_open_graph` and
    /// `context_close_graph`.
    pub fn with_controls(
        mut self,
        controls: Arc<dyn Controls>,
    ) -> Self {
        self.controls = Some(controls);
        self
    }

    /// Stop offering the `files` parameter in the tool schemas, for a host
    /// that never reads client-supplied paths (the daemon's `/v1/mcp`).
    /// Files passed anyway are refused, as without `allow_fs`.
    pub fn without_files(mut self) -> Self {
        for route in self.tool_router.map.values_mut() {
            let mut schema = (*route.attr.input_schema).clone();
            if let Some(properties) =
                schema.get_mut("properties").and_then(|p| p.as_object_mut())
            {
                properties.remove("files");
            }
            route.attr.input_schema = Arc::new(schema);
        }
        self
    }

    /// The server ends: release its leases and end its tenant.
    pub async fn shutdown(&self) {
        if let Some(controls) = self.controls.clone() {
            let _ = tokio::task::spawn_blocking(move || controls.shutdown()).await;
        }
    }

    pub fn config(&self) -> &McpConfig {
        &self.config
    }

    /// Run a request on the backend in a blocking task.
    async fn run(
        &self,
        request: Request,
    ) -> Response {
        let backend = self.backend.clone();
        let id = request.id;
        tokio::task::spawn_blocking(move || {
            backend.execute(request)
        })
        .await
        .unwrap_or_else(|err| {
            error_response(
                id,
                ErrorKind::Internal,
                format!("tool task failed: {err}"),
                None,
            )
        })
    }

    /// Run a request, with progress notifications when the client asked
    /// for them (a progress token): read progress, and waits (the daemon
    /// starting, a graph loading or busy) for every command.
    async fn run_with(
        &self,
        request: Request,
        progress: Progress,
    ) -> Response {
        match progress.0 {
            Some(target) =>
                self.run_observed(request, target.token, target.peer).await,
            None => self.run(request).await,
        }
    }

    /// [`Self::run`] with `notifications/progress` for `token` sent to
    /// `peer`. Returns only after the last notification was sent.
    async fn run_observed(
        &self,
        request: Request,
        token: ProgressToken,
        peer: Peer<RoleServer>,
    ) -> Response {
        observe(self.backend.clone(), request, token, PROGRESS_INTERVAL, move |param| {
            let peer = peer.clone();
            async move {
                if let Err(err) = peer.notify_progress(param).await {
                    tracing::debug!("progress notification failed: {err}");
                }
            }
        })
        .await
    }

    /// Run a typed tool's command, forwarding its progress, and convert
    /// the response.
    async fn typed(
        &self,
        command: Command,
        progress: Progress,
    ) -> CallToolResult {
        if let Err(response) = self.check(&command) {
            return self.result(*response);
        }
        let command = match self.with_file_texts(command).await {
            Ok(command) => command,
            Err(response) => return self.result(*response),
        };
        let mut response =
            self.run_with(Request::new(command), progress).await;
        self.rewrite_hint(&mut response);
        self.result(response)
    }

    /// MCP-side policies: graphs are store names (no paths), destructive
    /// commands need `--allow-delete`.
    fn check(
        &self,
        command: &Command,
    ) -> Result<(), Box<Response>> {
        if let Some(graph) = command.graph() {
            plain_graph(graph)?;
        }
        let destructive = match command {
            Command::Delete { .. } => true,
            Command::New { overwrite, .. }
            | Command::Create { overwrite, .. }
            | Command::Import { overwrite, .. } => *overwrite,
            #[allow(unreachable_patterns)]
            other => matches!(other.name(), "delete_log" | "delete_logs"),
        };
        if destructive && !self.config.allow_delete {
            return Err(Box::new(error_response(
                None,
                ErrorKind::Forbidden,
                format!(
                    "'{}' deletes or replaces data; this MCP server was started without --allow-delete",
                    command.name()
                ),
                Some("use a new graph name instead".into()),
            )));
        }
        Ok(())
    }
}
