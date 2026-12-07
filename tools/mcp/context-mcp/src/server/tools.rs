//! The tools of the server and its rmcp handler.

use context_api::{
    Command,
    Control,
    ErrorKind,
    LeaseMode,
    Request,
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
    handler::server::wrapper::Parameters,
    model::{
        CallToolResult,
        ContentBlock,
        Implementation,
        RequestMetaObject,
        ServerCapabilities,
        ServerConfig,
    },
    tool,
    tool_handler,
    tool_router,
};

use super::{
    ContextServer,
    files::text_inputs,
    progress::ProgressTarget,
    results::{
        error_response,
        join_error,
        no_daemon,
        plain_graph,
    },
};
use crate::params::*;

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

#[tool_router(vis = "pub(super)")]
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
            vertex: VertexRef::parse(p.vertex),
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
            root: p.root.map(VertexRef::parse),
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
