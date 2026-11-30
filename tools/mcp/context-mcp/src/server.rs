//! The rmcp server handler and its tools.

use std::{
    future::Future,
    path::Path,
    sync::{
        Arc,
        Mutex,
    },
    time::{
        Duration,
        Instant,
    },
};

use context_api::{
    Backend,
    Command,
    ErrorKind,
    ErrorResponse,
    Eta,
    EventSink,
    Outcome,
    ProgressPhase,
    ProgressSnapshot,
    ProgressTracker,
    Request,
    Response,
    types::{
        Gate,
        Input,
        Limits,
        RenderFormat,
        SavePolicy,
        SearchView,
        VertexRef,
    },
};
use rmcp::{
    ErrorData as McpError,
    Peer,
    RoleServer,
    ServerHandler,
    handler::server::{
        router::tool::ToolRouter,
        wrapper::Parameters,
    },
    model::{
        CallToolResult,
        Content,
        Implementation,
        Meta,
        ProgressNotificationParam,
        ProgressToken,
        ServerCapabilities,
        ServerInfo,
    },
    tool,
    tool_handler,
    tool_router,
};

use crate::{
    McpConfig,
    budget,
    params::*,
};

const SEARCH_LIMIT: usize = 20;
const SEARCH_WIDTH: usize = 40;

const HELP: &str = "\
context tools index text into a graph of shared substrings and answer \
exact-substring questions about it.

Workflow:
1. context_create_graph {graph, texts?}   create (and read texts into) a graph
   context_read {graph, texts|files}       add more inputs later (the only mutation)
2. context_search {graph, query, view}     find a string:
   - summary (default): is it in the graph, and where (vertex / inside a host)
   - occurrences: every position in the inputs, with line, column and snippet
   - contexts: distinct larger vertices containing it, narrowest first
   - parents: direct parent vertices; path: raw search path
3. context_vertex {graph, vertex}           inspect one vertex (\"#index\" or exact text)
   context_render {graph, root?, depth?}    draw a small (sub)graph as mermaid/dot/ascii
Also: context_list_graphs, context_graph_info, context_execute (raw Request).

Results are context-api Response JSON: {\"ok\": {...}} or {\"error\": {kind, message, hint}}.
Large results are shortened item-wise and marked \"truncated_output\": true; \
narrow them with limit, width or root/depth.";

const INSTRUCTIONS: &str = "Index text into named graphs and search it. Start with \
context_create_graph (texts) or context_read, then context_search (view summary, occurrences, \
contexts or parents), context_vertex and context_render. Call context_help for a short guide.";

/// The backend of every tool call.
///
/// Extension point for proxy mode (stage 4): a `RemoteBackend` forwarding
/// requests to a running context server implements
/// [`context_api::Backend`] and is passed to
/// [`ContextServer::with_backend`]; the tool code stays unchanged.
type SharedBackend = Arc<dyn Backend>;

/// The MCP server handler. Serve it with any rmcp transport
/// (`server.serve(transport)`); [`crate::run_stdio`] uses stdio.
#[derive(Clone)]
pub struct ContextServer {
    backend: SharedBackend,
    config: Arc<McpConfig>,
    tool_router: ToolRouter<Self>,
}

impl ContextServer {
    /// Local mode: an in-process [`context_api::Session`] over the
    /// configured store.
    pub fn new(config: McpConfig) -> Self {
        let session = config.local_session();
        Self::with_backend(Arc::new(session), config)
    }

    /// Serve the tools over any backend (local session or, later, a remote
    /// server). `config` still governs the MCP-side policies (output budget,
    /// delete, file paths, render cap).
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
            config: Arc::new(config),
            tool_router,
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
    /// for them (a progress token) and the command reads.
    async fn run_with(
        &self,
        request: Request,
        progress: Option<ProgressTarget>,
    ) -> Response {
        match progress {
            Some(target) if reads(&request.command) =>
                self.run_observed(request, target.token, target.peer).await,
            _ => self.run(request).await,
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

    /// Run a typed tool's command and convert the response.
    async fn typed(
        &self,
        command: Command,
    ) -> CallToolResult {
        self.typed_with(command, None).await
    }

    async fn typed_with(
        &self,
        command: Command,
        progress: Option<ProgressTarget>,
    ) -> CallToolResult {
        if let Err(response) = self.check(&command) {
            return self.result(*response);
        }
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
        if let Some(graph) = command.graph()
            && (graph.contains(['/', '\\']) || graph.ends_with(".ctx"))
        {
            return Err(Box::new(error_response(
                None,
                ErrorKind::Forbidden,
                format!(
                    "graph '{graph}': the MCP server only addresses graphs by name in its store"
                ),
                Some(
                    "use a plain name (letters, digits, '.', '_', '-')".into(),
                ),
            )));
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

    /// Replace CLI-oriented hints by tool-oriented ones.
    fn rewrite_hint(
        &self,
        response: &mut Response,
    ) {
        let Outcome::Error(error) = &mut response.outcome else {
            return;
        };
        let hint = match error.kind {
            ErrorKind::TooLarge => Some(format!(
                "render a subgraph: pass root (\"#index\" or a vertex text) and a small depth (1-2){}",
                self.config
                    .render_cap
                    .map(|cap| format!("; this server renders at most {cap} vertices"))
                    .unwrap_or_default()
            )),
            ErrorKind::NotFound if error.message.starts_with("graph '") => Some(
                "create it with context_create_graph, or call context_read with create: true"
                    .into(),
            ),
            ErrorKind::NotFound if error.message.contains("is not a vertex") => Some(
                "use context_search to find where the text occurs, or pass \"#index\"".into(),
            ),
            ErrorKind::Locked =>
                Some("another process (e.g. a context-cli server) holds this graph".into()),
            _ => return,
        };
        error.hint = hint;
    }

    /// The response JSON as text content, within the output budget.
    fn result(
        &self,
        response: Response,
    ) -> CallToolResult {
        let ok = response.is_ok();
        let text =
            serde_json::to_string(&response).expect("responses serialize");
        // Within budget: the exact `Response` serialization (field order as
        // in context-api, identical to every other transport).
        let fitted = if text.len() <= self.config.max_output {
            budget::Fitted {
                text,
                overflow: false,
            }
        } else {
            let value =
                serde_json::to_value(&response).expect("responses serialize");
            budget::fit(value, self.config.max_output)
        };
        let content = vec![Content::text(fitted.text)];
        if ok && !fitted.overflow {
            CallToolResult::success(content)
        } else {
            CallToolResult::error(content)
        }
    }

    /// `files` inputs: relative paths resolve below `--allow-fs`.
    fn file_input(
        &self,
        path: String,
    ) -> Input {
        let path = match &self.config.allow_fs {
            Some(root) if Path::new(&path).is_relative() =>
                root.join(&path).to_string_lossy().into_owned(),
            _ => path,
        };
        Input::File { path }
    }
}

fn error_response(
    id: Option<u64>,
    kind: ErrorKind,
    message: String,
    hint: Option<String>,
) -> Response {
    Response {
        id,
        outcome: Outcome::Error(ErrorResponse {
            kind,
            message,
            hint,
        }),
    }
}

/// Minimum time between two progress notifications of one request.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// Where the progress of a tool call goes: the client's progress token.
struct ProgressTarget {
    token: ProgressToken,
    peer: Peer<RoleServer>,
}

impl ProgressTarget {
    fn new(
        meta: &Meta,
        peer: Peer<RoleServer>,
    ) -> Option<Self> {
        meta.get_progress_token()
            .map(|token| Self { token, peer })
    }
}

/// Commands with read progress.
fn reads(command: &Command) -> bool {
    matches!(command, Command::Read { .. } | Command::Create { .. })
}

/// Execute `request` on `backend` in a blocking task while forwarding its
/// read progress through `send` (see [`forward_progress`]). Returns only
/// after the forwarder finished, so `send` is never called afterwards.
async fn observe<S, Fut>(
    backend: SharedBackend,
    request: Request,
    token: ProgressToken,
    interval: Duration,
    send: S,
) -> Response
where
    S: FnMut(ProgressNotificationParam) -> Fut,
    Fut: Future<Output = ()>,
{
    let tracker = Arc::new(Mutex::new(ProgressTracker::new(Instant::now())));
    let (changed, changes) = tokio::sync::watch::channel(());
    let sink: EventSink = {
        let tracker = tracker.clone();
        Arc::new(move |event| {
            lock(&tracker).update(event, Instant::now());
            changed.send_modify(|_| ());
        })
    };
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let id = request.id;
    let execute = async move {
        let response = tokio::task::spawn_blocking(move || {
            backend.execute_observed(request, sink)
        })
        .await
        .unwrap_or_else(|err| {
            error_response(
                id,
                ErrorKind::Internal,
                format!("tool task failed: {err}"),
                None,
            )
        });
        let _ = stop.send(());
        response
    };
    let forward =
        forward_progress(tracker, changes, stopped, token, interval, send);
    let (response, ()) = tokio::join!(execute, forward);
    response
}

fn lock(tracker: &Mutex<ProgressTracker>) -> std::sync::MutexGuard<'_, ProgressTracker> {
    tracker.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Send the tracker's state whenever `changes` signals an update, at most
/// once per `interval` (updates in between are coalesced into the latest
/// state) and only when the progress value increased. On `stop` the latest
/// state is sent once more if it is new, then the function returns.
async fn forward_progress<S, Fut>(
    tracker: Arc<Mutex<ProgressTracker>>,
    mut changes: tokio::sync::watch::Receiver<()>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
    token: ProgressToken,
    interval: Duration,
    mut send: S,
) where
    S: FnMut(ProgressNotificationParam) -> Fut,
    Fut: Future<Output = ()>,
{
    let mut last: Option<f64> = None;
    let mut sent_at: Option<tokio::time::Instant> = None;
    loop {
        let mut stopping = tokio::select! {
            biased;
            _ = &mut stop => true,
            changed = changes.changed() => changed.is_err(),
        };
        if !stopping && let Some(at) = sent_at {
            tokio::select! {
                biased;
                _ = &mut stop => stopping = true,
                () = tokio::time::sleep_until(at + interval) => {},
            }
        }
        let snapshot = lock(&tracker).snapshot(Instant::now());
        if let Some(param) = notification(&snapshot, &token, last) {
            last = Some(param.progress);
            send(param).await;
            sent_at = Some(tokio::time::Instant::now());
        }
        if stopping {
            return;
        }
    }
}

/// The notification for `snapshot`, unless its progress is not above
/// `last`. Units are chars plus one final unit for saving the graph.
fn notification(
    snapshot: &ProgressSnapshot,
    token: &ProgressToken,
    last: Option<f64>,
) -> Option<ProgressNotificationParam> {
    let progress = match snapshot.phase {
        ProgressPhase::Saving => snapshot.total + 1,
        ProgressPhase::Reading | ProgressPhase::Finishing => snapshot.done,
    } as f64;
    if last.is_some_and(|last| progress <= last) {
        return None;
    }
    Some(ProgressNotificationParam {
        progress_token: token.clone(),
        progress,
        total: Some((snapshot.total + 1) as f64),
        message: Some(progress_message(snapshot)),
    })
}

/// `input 2/5 chapter-02.txt · ETA ~4m 10s`, `saving graph` or `finishing`.
fn progress_message(snapshot: &ProgressSnapshot) -> String {
    match snapshot.phase {
        ProgressPhase::Saving => "saving graph".into(),
        ProgressPhase::Finishing => "finishing".into(),
        ProgressPhase::Reading => {
            let mut message = String::from("input");
            if snapshot.inputs > 1
                && let Some(input) = snapshot.input
            {
                message += &format!(" {}/{}", input + 1, snapshot.inputs);
            }
            if let Some(label) = &snapshot.label {
                message += " ";
                message += label;
            }
            message += " · ETA ";
            message += &eta_text(snapshot.eta);
            message
        },
    }
}

fn eta_text(eta: Eta) -> String {
    match eta {
        Eta::Estimating => "estimating…".into(),
        Eta::Stalled => "?".into(),
        Eta::Remaining(remaining) => {
            let secs = remaining.as_secs();
            match (secs / 3600, secs / 60 % 60, secs % 60) {
                (0, 0, s) => format!("~{s}s"),
                (0, m, s) => format!("~{m}m {s:02}s"),
                (h, m, _) => format!("~{h}h {m:02}m"),
            }
        },
    }
}

fn text_inputs(texts: Vec<String>) -> impl Iterator<Item = Input> {
    texts
        .into_iter()
        .map(|text| Input::Text { text, label: None })
}

/// `"#123"` is an index, anything else a text.
fn vertex_ref(vertex: String) -> VertexRef {
    match vertex.strip_prefix('#').and_then(|n| n.parse().ok()) {
        Some(index) => VertexRef::Index(index),
        None => VertexRef::Text(vertex),
    }
}

#[tool_router]
impl ContextServer {
    #[tool(
        description = "List the graphs in the store with their sizes (vertices, inputs, chars). Returns ok.graphs.graphs[].",
        annotations(read_only_hint = true)
    )]
    async fn context_list_graphs(&self) -> Result<CallToolResult, McpError> {
        Ok(self.typed(Command::List).await)
    }

    #[tool(
        description = "Size and shape of one graph: summary (vertex, atom and input counts, chars, generation) plus width and parent-count histograms. Returns ok.stats.",
        annotations(read_only_hint = true)
    )]
    async fn context_graph_info(
        &self,
        Parameters(p): Parameters<GraphParams>,
    ) -> Result<CallToolResult, McpError> {
        Ok(self.typed(Command::Stats { graph: p.graph }).await)
    }

    #[tool(
        description = "Create a graph. With texts, every string is read as one input and the graph is saved (returns ok.read: input ids, vertices, chars); without texts an empty graph is created (returns ok.graph). Fails if the graph exists.",
        annotations(destructive_hint = false, idempotent_hint = false)
    )]
    async fn context_create_graph(
        &self,
        meta: Meta,
        peer: Peer<RoleServer>,
        Parameters(p): Parameters<CreateGraphParams>,
    ) -> Result<CallToolResult, McpError> {
        let command = if p.texts.is_empty() {
            Command::New {
                graph: p.graph,
                overwrite: p.overwrite,
            }
        } else {
            Command::Create {
                graph: p.graph,
                inputs: text_inputs(p.texts).collect(),
                split: p.split.unwrap_or_default(),
                overwrite: p.overwrite,
            }
        };
        let progress = ProgressTarget::new(&meta, peer);
        Ok(self.typed_with(command, progress).await)
    }

    #[tool(
        description = "Read more text into a graph (the only way to add content); saved immediately. Pass texts and/or files (files only if the server runs with --allow-fs; relative paths resolve below it). Returns ok.read: per input its id, label, vertex and char count.",
        annotations(destructive_hint = false, idempotent_hint = false)
    )]
    async fn context_read(
        &self,
        meta: Meta,
        peer: Peer<RoleServer>,
        Parameters(p): Parameters<ReadParams>,
    ) -> Result<CallToolResult, McpError> {
        let mut inputs: Vec<Input> = text_inputs(p.texts).collect();
        inputs.extend(p.files.into_iter().map(|path| self.file_input(path)));
        if inputs.is_empty() {
            return Ok(self.result(error_response(
                None,
                ErrorKind::InvalidInput,
                "nothing to read: pass texts and/or files".into(),
                None,
            )));
        }
        let command = Command::Read {
            graph: p.graph,
            inputs,
            split: p.split.unwrap_or_default(),
            create: p.create,
            save: SavePolicy::Auto,
            steps: false,
            dry_run: false,
        };
        let progress = ProgressTarget::new(&meta, peer);
        Ok(self.typed_with(command, progress).await)
    }

    #[tool(
        description = "Search a graph for an exact string. view: summary (default; found as a vertex, inside a host vertex, partially, or not), occurrences (every position in the read inputs with line, column and snippet: use for concordance/grep), contexts (distinct larger vertices containing it, narrowest first, with snippet: use to explore surroundings), parents (direct parent vertices), path (raw search path). Lists honour limit (default 20); width = snippet chars per side (default 40). Returns ok.search.",
        annotations(read_only_hint = true)
    )]
    async fn context_search(
        &self,
        Parameters(p): Parameters<SearchParams>,
    ) -> Result<CallToolResult, McpError> {
        let command = Command::Search {
            graph: p.graph,
            query: p.query,
            view: p.view.unwrap_or(SearchView::Summary),
            limits: Limits {
                limit: Some(p.limit.unwrap_or(SEARCH_LIMIT)),
                context_width: Some(p.width.unwrap_or(SEARCH_WIDTH)),
                label_width: p.label_width,
                ..Limits::default()
            },
        };
        Ok(self.typed(command).await)
    }

    #[tool(
        description = "Inspect one vertex: label, width, child composition and parents (with offsets), and the inputs it is the whole of. vertex: \"#123\" for an index, else its exact text (must be a vertex; use context_search first if unsure). Returns ok.vertex.",
        annotations(read_only_hint = true)
    )]
    async fn context_vertex(
        &self,
        Parameters(p): Parameters<VertexParams>,
    ) -> Result<CallToolResult, McpError> {
        let command = Command::Vertex {
            graph: p.graph,
            vertex: vertex_ref(p.vertex),
            limits: Limits {
                limit: p.limit,
                label_width: p.label_width,
                ..Limits::default()
            },
        };
        Ok(self.typed(command).await)
    }

    #[tool(
        description = "Draw a small graph, or the subgraph below root down to depth. format: mermaid (default), dot, ascii, ascii_dag, json. Graphs over the server's vertex cap (default 200) are refused with kind too_large: then pass root and a small depth. Returns ok.render.text (or ok.render.graph for json).",
        annotations(read_only_hint = true)
    )]
    async fn context_render(
        &self,
        Parameters(p): Parameters<RenderParams>,
    ) -> Result<CallToolResult, McpError> {
        let command = Command::Render {
            graph: p.graph,
            format: p.format.unwrap_or(RenderFormat::Mermaid),
            root: p.root.map(vertex_ref),
            depth: p.depth,
            gate: Gate {
                max_vertices: self.config.render_cap,
                max_label_chars: None,
                force: false,
            },
            limits: Limits::default(),
        };
        Ok(self.typed(command).await)
    }

    #[tool(
        description = "Escape hatch: run a raw context-api Request ({\"command\": \"search\", \"graph\": ..., ...}) and get the raw Response JSON. Prefer the typed tools.",
        annotations(destructive_hint = true, open_world_hint = false)
    )]
    async fn context_execute(
        &self,
        meta: Meta,
        peer: Peer<RoleServer>,
        Parameters(request): Parameters<Request>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(mut response) = self.check(&request.command) {
            response.id = request.id;
            return Ok(self.result(*response));
        }
        let progress = ProgressTarget::new(&meta, peer);
        let response = self.run_with(request, progress).await;
        Ok(self.result(response))
    }

    #[tool(
        description = "Delete a graph file permanently. Returns ok.deleted.",
        annotations(destructive_hint = true)
    )]
    async fn context_delete_graph(
        &self,
        Parameters(p): Parameters<GraphParams>,
    ) -> Result<CallToolResult, McpError> {
        Ok(self.typed(Command::Delete { graph: p.graph }).await)
    }

    #[tool(
        description = "Short usage guide: workflow and which search view to use.",
        annotations(read_only_hint = true)
    )]
    async fn context_help(&self) -> Result<CallToolResult, McpError> {
        Ok(CallToolResult::success(vec![Content::text(HELP)]))
    }
}

#[tool_handler]
impl ServerHandler for ContextServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            capabilities: ServerCapabilities::builder().enable_tools().build(),
            server_info: Implementation {
                name: "context-mcp".into(),
                title: Some("context engine".into()),
                version: env!("CARGO_PKG_VERSION").into(),
                icons: None,
                website_url: None,
            },
            instructions: Some(INSTRUCTIONS.into()),
            ..ServerInfo::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use rmcp::model::NumberOrString;

    use super::*;

    fn read(text: &str) -> Request {
        Request::new(Command::Read {
            graph: "g".into(),
            inputs: text_inputs(vec![text.into()]).collect(),
            split: Default::default(),
            create: true,
            save: SavePolicy::Auto,
            steps: false,
            dry_run: false,
        })
    }

    #[tokio::test]
    async fn observe_forwards_progress_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        let backend: SharedBackend =
            Arc::new(McpConfig::new(dir.path()).local_session());
        let text = "the quick brown fox jumps over the lazy dog. ".repeat(100);
        let chars = text.chars().count();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let recorder = sent.clone();
        let token = ProgressToken(NumberOrString::Number(7));
        let response = observe(
            backend,
            read(&text),
            token.clone(),
            Duration::from_millis(10),
            move |param| {
                let recorder = recorder.clone();
                // A slow client: sends must still finish before the result.
                async move {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    recorder.lock().unwrap().push(param);
                }
            },
        )
        .await;
        assert!(response.is_ok(), "{response:?}");
        assert_eq!(response.id, None);
        let count = sent.lock().unwrap().len();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), count, "no notification after the result");
        assert!(!sent.is_empty());
        for pair in sent.windows(2) {
            assert!(pair[0].progress < pair[1].progress, "{sent:?}");
        }
        let last = sent.last().unwrap();
        assert_eq!(last.progress_token, token);
        assert_eq!(last.total, Some((chars + 1) as f64));
        assert_eq!(last.progress, (chars + 1) as f64);
        assert_eq!(last.message.as_deref(), Some("saving graph"));
    }

    #[test]
    fn messages() {
        let mut snapshot = ProgressSnapshot {
            phase: ProgressPhase::Reading,
            input: Some(1),
            inputs: 5,
            label: Some("chapter-02.txt".into()),
            done: 10,
            total: 100,
            elapsed: Duration::from_secs(3),
            eta: Eta::Remaining(Duration::from_secs(250)),
        };
        assert_eq!(
            progress_message(&snapshot),
            "input 2/5 chapter-02.txt · ETA ~4m 10s"
        );
        snapshot.inputs = 1;
        snapshot.eta = Eta::Estimating;
        assert_eq!(
            progress_message(&snapshot),
            "input chapter-02.txt · ETA estimating…"
        );
        snapshot.eta = Eta::Stalled;
        assert_eq!(progress_message(&snapshot), "input chapter-02.txt · ETA ?");
        let token = ProgressToken(NumberOrString::Number(1));
        assert!(notification(&snapshot, &token, Some(10.0)).is_none());
        snapshot.phase = ProgressPhase::Saving;
        let saving = notification(&snapshot, &token, Some(10.0)).unwrap();
        assert_eq!((saving.progress, saving.total), (101.0, Some(101.0)));
        assert_eq!(saving.message.as_deref(), Some("saving graph"));
    }
}
