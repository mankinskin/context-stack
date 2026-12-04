//! The rmcp server handler and its tools.

use std::{
    fs,
    future::Future,
    path::{
        Path,
        PathBuf,
    },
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
    ApiError,
    Backend,
    Command,
    Control,
    ControlReply,
    ErrorKind,
    ErrorResponse,
    Eta,
    Event,
    EventSink,
    LeaseMode,
    Outcome,
    ProgressPhase,
    ProgressSnapshot,
    ProgressTracker,
    Request,
    Response,
    WaitHolder,
    WaitReason,
    TenantKind,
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
        ContentBlock,
        Implementation,
        RequestMetaObject,
        ProgressNotificationParam,
        ProgressToken,
        ServerCapabilities,
        ServerConfig,
    },
    tool,
    tool_handler,
    tool_router,
};

use crate::{
    DaemonClient,
    McpConfig,
    budget,
    params::*,
};

const SEARCH_LIMIT: usize = 20;

const HELP: &str = "\
context tools index text into a graph of shared substrings and answer \
exact-substring questions about it.

Workflow:
1. context_create_graph {graph, texts?}   create (and read texts into) a graph
   context_read {graph, texts|files}       add more inputs later (the only mutation)
2. context_search {graph, query, view}     find a string:
   - summary (default): is it in the graph, and where (vertex / inside a host)
   - parents: direct parent vertices; path: raw search path
3. context_vertex {graph, vertex}           inspect one vertex (\"#index\" or exact text);
     label_width: \"full\" for its whole text, span {start, end} for a part
   context_render {graph, root?, depth?}    draw a small (sub)graph as mermaid/dot/ascii
Also: context_list_graphs, context_graph_info, context_execute (raw Request).

The graphs live in the store's daemon, shared with other agents; the first graph tool \
call connects to it (and may start it). A busy graph is reported as progress while \
the call waits. context_daemon {action: status} shows whether it runs and who uses \
which graph; context_open_graph keeps a graph loaded for this server, \
context_close_graph {graph, unload} gives it up (unload: save it and release its file).

Results are context-api Response JSON: {\"ok\": {...}} or {\"error\": {kind, message, hint}}.
Large results are shortened item-wise and marked \"truncated_output\": true; \
narrow them with limit, label_width or root/depth.";

const INSTRUCTIONS: &str = "Index text into named graphs and search it. Start with \
context_create_graph (texts) or context_read, then context_search (view summary or \
parents), context_vertex and context_render. Call context_help for a short guide.";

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

    /// The server ends: release its leases and save an in-process session.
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
        progress: Option<ProgressTarget>,
    ) -> Response {
        match progress {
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

    /// A lease or close control of this server's tenant.
    async fn control_call(
        &self,
        control: Control,
    ) -> CallToolResult {
        let Some(controls) = self.controls.clone() else {
            return self.result(no_daemon());
        };
        let result =
            tokio::task::spawn_blocking(move || controls.control(control))
                .await;
        let result = result.map_err(join_error).and_then(|r| r).and_then(
            |reply| {
                serde_json::to_value(&reply)
                    .map(|reply| serde_json::json!({ "ok": reply }))
                    .map_err(|err| {
                        error_text(ErrorKind::Internal, err.to_string())
                    })
            },
        );
        self.control_result(result)
    }

    /// The JSON of a control (`{"ok": …}`), or its error with hints.
    fn control_result(
        &self,
        result: Result<serde_json::Value, ErrorResponse>,
    ) -> CallToolResult {
        match result {
            Ok(value) => {
                let mut content = vec![ContentBlock::text(value.to_string())];
                if let Some(controls) = &self.controls {
                    content.extend(controls.take_notes().into_iter().map(
                        |note| ContentBlock::text(format!("note: {note}")),
                    ));
                }
                CallToolResult::success(content)
            },
            Err(error) => self.result(Response {
                id: None,
                outcome: Outcome::Error(error),
            }),
        }
    }

    /// `files` inputs become text inputs, read here under `--allow-fs` (the
    /// daemon has no file access of its own, and a daemon started by
    /// another client would apply that client's).
    async fn with_file_texts(
        &self,
        command: Command,
    ) -> Result<Command, Box<Response>> {
        let has_files = match &command {
            Command::Read { inputs, .. } | Command::Create { inputs, .. } =>
                inputs.iter().any(|input| matches!(input, Input::File { .. })),
            _ => false,
        };
        if !has_files {
            return Ok(command);
        }
        let allow_fs = self.config.allow_fs.clone();
        tokio::task::spawn_blocking(move || read_files(command, allow_fs))
            .await
            .unwrap_or_else(|err| {
                Err(error_text(
                    ErrorKind::Internal,
                    format!("reading files failed: {err}"),
                ))
            })
            .map_err(|error| {
                Box::new(Response {
                    id: None,
                    outcome: Outcome::Error(error),
                })
            })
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
            ErrorKind::Locked if error.hints.is_empty() =>
                Some("another process holds this graph".into()),
            _ => return,
        };
        match (hint, error.hints.first_mut()) {
            (Some(hint), Some(first)) => {
                *first = hint;
                error.hint = None;
            },
            (hint, None) => error.hint = hint,
            (None, Some(_)) => {},
        }
    }

    /// The response JSON as text content, within the output budget.
    fn result(
        &self,
        mut response: Response,
    ) -> CallToolResult {
        // `hint` is the wire's compatibility copy of `hints[0]`; the model
        // needs it once.
        if let Outcome::Error(error) = &mut response.outcome
            && error.hints.first().is_some_and(|first| error.hint.as_ref() == Some(first))
        {
            error.hint = None;
        }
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
        let mut content = vec![ContentBlock::text(fitted.text)];
        if let Some(controls) = &self.controls {
            content.extend(
                controls
                    .take_notes()
                    .into_iter()
                    .map(|note| ContentBlock::text(format!("note: {note}"))),
            );
        }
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
            hints: Vec::new(),
            holder: None,
            eta_ms: None,
        }),
    }
}

fn error_text(
    kind: ErrorKind,
    message: String,
) -> ErrorResponse {
    ErrorResponse {
        kind,
        message,
        hint: None,
        hints: Vec::new(),
        holder: None,
        eta_ms: None,
    }
}

/// Graphs are store names, not paths.
fn plain_graph(graph: &str) -> Result<(), Box<Response>> {
    if graph.contains(['/', '\\']) || graph.ends_with(".ctx") {
        return Err(Box::new(error_response(
            None,
            ErrorKind::Forbidden,
            format!(
                "graph '{graph}': the MCP server only addresses graphs by name in its store"
            ),
            Some("use a plain name (letters, digits, '.', '_', '-')".into()),
        )));
    }
    Ok(())
}

fn no_daemon() -> Response {
    error_response(
        None,
        ErrorKind::Unsupported,
        "this server has no store daemon to ask".into(),
        None,
    )
}

fn join_error(err: tokio::task::JoinError) -> ErrorResponse {
    error_text(ErrorKind::Internal, format!("tool task failed: {err}"))
}

/// Replace the `Input::File`s of a reading command by their text, labelled
/// with the path. Files must lie below `allow_fs`; nothing is read from
/// anywhere else.
fn read_files(
    mut command: Command,
    allow_fs: Option<PathBuf>,
) -> Result<Command, ErrorResponse> {
    let (Command::Read { inputs, .. } | Command::Create { inputs, .. }) =
        &mut command
    else {
        return Ok(command);
    };
    for input in inputs.iter_mut() {
        if let Input::File { path } = input {
            let text = read_file(path, allow_fs.as_deref())
                .map_err(|err| ErrorResponse::from(&err))?;
            *input = Input::Text {
                text,
                label: Some(std::mem::take(path)),
            };
        }
    }
    Ok(command)
}

fn read_file(
    path: &str,
    allow_fs: Option<&Path>,
) -> Result<String, ApiError> {
    let Some(root) = allow_fs else {
        return Err(ApiError::FileAccess(format!(
            "file inputs are disabled; '{path}' was not read"
        )));
    };
    let root = root.canonicalize()?;
    let full = Path::new(path).canonicalize().map_err(|e| {
        ApiError::InvalidInput(format!("cannot read '{path}': {e}"))
    })?;
    if !full.starts_with(&root) {
        return Err(ApiError::FileAccess(format!(
            "'{path}' is outside the allowed directory {}",
            root.display()
        )));
    }
    let bytes = fs::read(&full)?;
    String::from_utf8(bytes).map_err(|_| {
        ApiError::InvalidInput(format!("'{path}' is not valid UTF-8"))
    })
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
        meta: &RequestMetaObject,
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

/// What the events of one request amount to.
struct Observed {
    tracker: ProgressTracker,
    /// Reads send progress even before their first event.
    reading: bool,
    /// The latest wait, until it is sent.
    wait: Option<String>,
}

/// Execute `request` on `backend` in a blocking task while forwarding its
/// read progress and waits through `send` (see [`forward_progress`]).
/// Returns only after the forwarder finished, so `send` is never called
/// afterwards.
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
    let observed = Arc::new(Mutex::new(Observed {
        tracker: ProgressTracker::new(Instant::now()),
        reading: reads(&request.command),
        wait: None,
    }));
    let (changed, changes) = tokio::sync::watch::channel(());
    let sink: EventSink = {
        let observed = observed.clone();
        Arc::new(move |event| {
            {
                let mut observed = lock(&observed);
                match event {
                    Event::ReadProgress { .. } => {
                        observed.reading = true;
                        observed.tracker.update(event, Instant::now());
                    },
                    Event::Wait { .. } => observed.wait = wait_text(event),
                    Event::WaitEnd { .. } => observed.wait = None,
                    _ => return,
                }
            }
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
        forward_progress(observed, changes, stopped, token, interval, send);
    let (response, ()) = tokio::join!(execute, forward);
    response
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Send the observed state whenever `changes` signals an update, at most
/// once per `interval` (updates in between are coalesced into the latest
/// state). A wait is sent as a message with the number of waits sent so far
/// as its progress (no total); read progress follows, counted after them, so
/// the values only increase. Read progress is sent only when it increased.
/// On `stop` the latest state is sent once more if it is new, then the
/// function returns.
async fn forward_progress<S, Fut>(
    observed: Arc<Mutex<Observed>>,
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
    let mut waits = 0usize;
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
        let (wait, snapshot, reading) = {
            let mut observed = lock(&observed);
            (
                observed.wait.take(),
                observed.tracker.snapshot(Instant::now()),
                observed.reading,
            )
        };
        if let Some(text) = wait {
            let param = ProgressNotificationParam::new(
                token.clone(),
                waits as f64,
            )
            .with_message(text);
            waits += 1;
            send(param).await;
            sent_at = Some(tokio::time::Instant::now());
        }
        if reading
            && let Some(param) =
                notification(&snapshot, &token, last, waits as f64)
        {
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
/// `last`. Units are chars plus one final unit for saving the graph, after
/// `offset` units for the waits sent before.
fn notification(
    snapshot: &ProgressSnapshot,
    token: &ProgressToken,
    last: Option<f64>,
    offset: f64,
) -> Option<ProgressNotificationParam> {
    let progress = offset
        + match snapshot.phase {
            ProgressPhase::Saving => snapshot.total + 1,
            ProgressPhase::Reading | ProgressPhase::Finishing => snapshot.done,
        } as f64;
    if last.is_some_and(|last| progress <= last) {
        return None;
    }
    Some(
        ProgressNotificationParam::new(token.clone(), progress)
            .with_total(offset + (snapshot.total + 1) as f64)
            .with_message(progress_message(snapshot)),
    )
}

/// The text of a `wait` event: `waiting for test: write by mcp:chat-2
/// (~1m 10s left), 1 ahead`; without an estimate the time is omitted.
fn wait_text(event: &Event) -> Option<String> {
    let Event::Wait {
        graph,
        reason,
        holder,
        position,
        eta_ms,
        ..
    } = event
    else {
        return None;
    };
    let eta = eta_ms
        .map(|ms| {
            format!(
                " ({} left)",
                eta_text(Eta::Remaining(Duration::from_millis(ms)))
            )
        })
        .unwrap_or_default();
    let by = |prefix: &str| {
        holder
            .as_ref()
            .map(|holder| format!(" {prefix} {}", holder_text(holder)))
            .unwrap_or_default()
    };
    let what = match reason {
        WaitReason::DaemonStart =>
            return Some(format!("waiting for the daemon to start{eta}")),
        WaitReason::WriterQueue => format!("write{}", by("by")),
        WaitReason::ExclusiveLease => format!("exclusive lease{}", by("of")),
        WaitReason::LeaseUpgrade => "running requests".into(),
        WaitReason::Loading => "loading".into(),
        WaitReason::Closing => "closing".into(),
        WaitReason::FileLock => format!("file lock{}", by("held by")),
        WaitReason::Unknown => "busy".into(),
    };
    let ahead = if *position > 0 {
        format!(", {position} ahead")
    } else {
        String::new()
    };
    Some(format!("waiting for {graph}: {what}{eta}{ahead}"))
}

/// Who a request waits for: `mcp:chat-2`, `pid 4711`, or `an anonymous
/// client`.
fn holder_text(holder: &WaitHolder) -> String {
    let kind = match holder.kind {
        Some(TenantKind::Mcp) => "mcp",
        Some(TenantKind::McpHttp) => "mcp-http",
        Some(TenantKind::Cli) => "cli",
        Some(TenantKind::Shell) => "shell",
        Some(TenantKind::Viewer) => "viewer",
        Some(TenantKind::Unknown) | None => "client",
    };
    match (&holder.tenant, holder.pid) {
        (Some(name), _) => format!("{kind}:{name}"),
        (None, Some(pid)) => format!("pid {pid}"),
        (None, None) => "an anonymous client".into(),
    }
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
        description = "Summary of one graph: vertex, atom and composite counts, input count and chars, generation. Returns ok.graph.",
        annotations(read_only_hint = true)
    )]
    async fn context_graph_info(
        &self,
        Parameters(p): Parameters<GraphParams>,
    ) -> Result<CallToolResult, McpError> {
        Ok(self.typed(Command::Info { graph: p.graph }).await)
    }

    #[tool(
        description = "Create a graph. With texts, every string is read as one input and the graph is saved (returns ok.read: input ids, vertices, chars); without texts an empty graph is created (returns ok.graph). Fails if the graph exists.",
        annotations(destructive_hint = false, idempotent_hint = false)
    )]
    async fn context_create_graph(
        &self,
        meta: RequestMetaObject,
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
        meta: RequestMetaObject,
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
        };
        let progress = ProgressTarget::new(&meta, peer);
        Ok(self.typed_with(command, progress).await)
    }

    #[tool(
        description = "Search a graph for an exact string. view: summary (default; found as a vertex, inside a host vertex, partially, or not), parents (direct parent vertices), path (raw search path). Lists honour limit (default 20). Returns ok.search.",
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
                label_width: p.label_width,
                ..Limits::default()
            },
        };
        Ok(self.typed(command).await)
    }

    #[tool(
        description = "Inspect one vertex: label, width, child composition and parents (with offsets), and the inputs it is the whole of. vertex: \"#123\" for an index, else its exact text (must be a vertex; use context_search first if unsure). Labels are cut at 80 chars: label_width: \"full\" (or a number) for longer labels, span: {start, end} for chars start..end of the vertex. Returns ok.vertex.",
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
                span: p.span,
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
            limits: Limits {
                label_width: p.label_width,
                ..Limits::default()
            },
        };
        Ok(self.typed(command).await)
    }

    #[tool(
        description = "Escape hatch: run a raw context-api Request ({\"command\": \"search\", \"graph\": ..., ...}) and get the raw Response JSON. Prefer the typed tools.",
        annotations(destructive_hint = true, open_world_hint = false)
    )]
    async fn context_execute(
        &self,
        meta: RequestMetaObject,
        peer: Peer<RoleServer>,
        Parameters(request): Parameters<Request>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(mut response) = self.check(&request.command) {
            response.id = request.id;
            return Ok(self.result(*response));
        }
        let id = request.id;
        let Request { command, .. } = request;
        let command = match self.with_file_texts(command).await {
            Ok(command) => command,
            Err(mut response) => {
                response.id = id;
                return Ok(self.result(*response));
            },
        };
        let progress = ProgressTarget::new(&meta, peer);
        let response = self.run_with(Request { id, command }, progress).await;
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
        description = "The store's graph daemon, which holds the graphs shared by all agents. action: status (default; whether it runs, its clients, leases and loaded graphs; never starts it), start (connect now, starting it if needed), stop (refused while other clients hold graphs). Returns ok.daemon.",
        annotations(destructive_hint = false, open_world_hint = false)
    )]
    async fn context_daemon(
        &self,
        Parameters(p): Parameters<DaemonParams>,
    ) -> Result<CallToolResult, McpError> {
        let Some(controls) = self.controls.clone() else {
            return Ok(self.result(no_daemon()));
        };
        let result =
            tokio::task::spawn_blocking(move || controls.daemon(p.action))
                .await;
        Ok(self.control_result(result.map_err(join_error).and_then(|r| r)))
    }

    #[tool(
        description = "Load a graph and keep it loaded for this server (a pinned lease) while the server runs, until context_close_graph or ttl seconds. mode: shared (default) or exclusive (others get busy while you hold it; it expires when idle). Returns the lease.",
        annotations(read_only_hint = false, idempotent_hint = true)
    )]
    async fn context_open_graph(
        &self,
        Parameters(p): Parameters<OpenParams>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(response) = plain_graph(&p.graph) {
            return Ok(self.result(*response));
        }
        let control = Control::Lease {
            graph: p.graph,
            mode: p.mode.unwrap_or(LeaseMode::Shared),
            wait_ms: None,
            ttl_ms: p.ttl.map(|seconds| seconds.saturating_mul(1000)),
        };
        Ok(self.control_call(control).await)
    }

    #[tool(
        description = "Give up this server's lease on a graph. With unload, also save the graph and unload it from the daemon (waits for requests that are running there), so that another tool can use the file. Using the graph again loads it again.",
        annotations(destructive_hint = false)
    )]
    async fn context_close_graph(
        &self,
        Parameters(p): Parameters<CloseParams>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(response) = plain_graph(&p.graph) {
            return Ok(self.result(*response));
        }
        let control = if p.unload {
            Control::Close {
                graph: p.graph,
                save: true,
                wait_ms: None,
                force: false,
            }
        } else {
            Control::Release { graph: p.graph }
        };
        Ok(self.control_call(control).await)
    }

    #[tool(
        description = "Short usage guide: workflow and which search view to use.",
        annotations(read_only_hint = true)
    )]
    async fn context_help(&self) -> Result<CallToolResult, McpError> {
        Ok(CallToolResult::success(vec![ContentBlock::text(HELP)]))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for ContextServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new("context-mcp", env!("CARGO_PKG_VERSION"))
                    .with_title("context engine"),
            )
            .with_instructions(INSTRUCTIONS)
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
        })
    }

    #[tokio::test]
    async fn observe_forwards_progress_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = context_api::SessionConfig::new(dir.path());
        config.keep_open = true;
        let backend: SharedBackend = Arc::new(context_api::Session::new(config));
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

    /// A tool-specific hint replaces `hints[0]` (and `hint` is left out of
    /// the result) when the error has hints, else it is the `hint`.
    #[test]
    fn a_rewritten_hint_is_not_repeated_beside_hints() {
        let dir = tempfile::tempdir().unwrap();
        let backend: SharedBackend =
            Arc::new(context_api::Session::new(context_api::SessionConfig::new(dir.path())));
        let server = ContextServer::with_backend(backend, McpConfig::new(dir.path()));
        let missing = |hints: Vec<String>| {
            let mut error = error_text(ErrorKind::NotFound, "graph 'g' not found".into());
            error.hint = hints.first().cloned();
            error.hints = hints;
            Response {
                id: None,
                outcome: Outcome::Error(error),
            }
        };
        let text = |response: Response| {
            let result = server.result(response);
            let content = serde_json::to_value(&result.content[0]).unwrap();
            serde_json::from_str::<serde_json::Value>(content["text"].as_str().unwrap()).unwrap()["error"].clone()
        };
        let mut with_hints = missing(vec!["cli hint".into(), "second".into()]);
        server.rewrite_hint(&mut with_hints);
        let error = text(with_hints);
        assert!(error.get("hint").is_none(), "{error}");
        assert!(error["hints"][0].as_str().unwrap().contains("context_create_graph"), "{error}");
        assert_eq!(error["hints"][1], "second");

        let mut without = missing(Vec::new());
        server.rewrite_hint(&mut without);
        let error = text(without);
        assert!(error["hint"].as_str().unwrap().contains("context_create_graph"), "{error}");
        assert!(error.get("hints").is_none(), "{error}");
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
        assert!(notification(&snapshot, &token, Some(10.0), 0.0).is_none());
        snapshot.phase = ProgressPhase::Saving;
        let saving = notification(&snapshot, &token, Some(10.0), 0.0).unwrap();
        assert_eq!((saving.progress, saving.total), (101.0, Some(101.0)));
        assert_eq!(saving.message.as_deref(), Some("saving graph"));
    }

    #[test]
    fn wait_lines() {
        let wait = |reason, holder, position, eta_ms| Event::Wait {
            request_id: None,
            graph: "test".into(),
            reason,
            holder,
            position,
            eta_ms,
            since: 0,
        };
        let holder = WaitHolder {
            tenant: Some("chat-2".into()),
            kind: Some(TenantKind::Mcp),
            ..WaitHolder::default()
        };
        assert_eq!(
            wait_text(&wait(
                WaitReason::WriterQueue,
                Some(holder.clone()),
                1,
                Some(70_000)
            ))
            .as_deref(),
            Some("waiting for test: write by mcp:chat-2 (~1m 10s left), 1 ahead")
        );
        assert_eq!(
            wait_text(&wait(WaitReason::WriterQueue, Some(holder), 0, None))
                .as_deref(),
            Some("waiting for test: write by mcp:chat-2")
        );
        assert_eq!(
            wait_text(&wait(WaitReason::DaemonStart, None, 0, Some(9_000)))
                .as_deref(),
            Some("waiting for the daemon to start (~9s left)")
        );
    }
}
