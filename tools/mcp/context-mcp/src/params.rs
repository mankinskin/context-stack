//! Tool parameters. Doc comments become the JSON schema descriptions the
//! agent sees.

use context_api::{
    LeaseMode,
    types::{
        LabelWidth,
        RenderFormat,
        SearchView,
        Span,
        Split,
    },
};
use schemars::JsonSchema;
use serde::{
    Deserialize,
    Serialize,
};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct GraphParams {
    /// Graph name in the store (letters, digits, '.', '_', '-').
    pub graph: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CreateGraphParams {
    /// Name of the new graph (letters, digits, '.', '_', '-').
    pub graph: String,
    /// Texts to read; each string is one input. Empty: create an empty graph.
    #[serde(default)]
    pub texts: Vec<String>,
    /// Split every text into several inputs: `none` (default), `lines`,
    /// `paragraphs`.
    #[serde(default)]
    pub split: Option<Split>,
    /// Replace an existing graph (needs a server started with
    /// --allow-delete).
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ReadParams {
    /// Graph to read into.
    pub graph: String,
    /// Texts to read; each string is one input.
    #[serde(default)]
    pub texts: Vec<String>,
    /// Files to read (only if the server allows file access); relative
    /// paths are resolved below the allowed directory.
    #[serde(default)]
    pub files: Vec<String>,
    /// Split every text/file into several inputs: `none` (default), `lines`,
    /// `paragraphs`.
    #[serde(default)]
    pub split: Option<Split>,
    /// Create the graph if it does not exist.
    #[serde(default)]
    pub create: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SearchParams {
    /// Graph to search.
    pub graph: String,
    /// The exact string to find (case-sensitive).
    pub query: String,
    /// `summary` (default): where the query is. `parents`: direct parent
    /// vertices. `path`: the raw search path.
    #[serde(default)]
    pub view: Option<SearchView>,
    /// Maximum number of listed items (default 20).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Maximum label length of vertices: chars (default 80) or `"full"`.
    #[serde(default)]
    pub label_width: Option<LabelWidth>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct VertexParams {
    /// Graph of the vertex.
    pub graph: String,
    /// `"#123"` for vertex index 123, otherwise the vertex's exact text.
    pub vertex: String,
    /// Maximum number of listed parents.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Maximum label length of vertices: chars (default 80) or `"full"`
    /// for the whole text.
    #[serde(default)]
    pub label_width: Option<LabelWidth>,
    /// Label the vertex with its chars `start..end` (end exclusive) instead,
    /// to read a long text in pieces; must lie within the vertex width.
    #[serde(default)]
    pub span: Option<Span>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RenderParams {
    /// Graph to draw.
    pub graph: String,
    /// `mermaid` (default), `dot`, `ascii`, `ascii_dag` or `json`
    /// (vertices and edges as data).
    #[serde(default)]
    pub format: Option<RenderFormat>,
    /// Draw only the descendants of this vertex: `"#123"` or its exact text.
    #[serde(default)]
    pub root: Option<String>,
    /// Maximum child steps below `root`.
    #[serde(default)]
    pub depth: Option<usize>,
    /// Maximum label length of vertices: chars (default 80) or `"full"`.
    #[serde(default)]
    pub label_width: Option<LabelWidth>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DaemonAction {
    /// Report whether the store's daemon runs, and its clients, leases and
    /// loaded graphs. Never starts a daemon.
    Status,
    /// Connect now, starting the daemon if none runs.
    Start,
    /// Stop the daemon; refused while other clients hold leases.
    Stop,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DaemonParams {
    /// `status` (default), `start` or `stop`.
    #[serde(default = "default_action")]
    pub action: DaemonAction,
}

fn default_action() -> DaemonAction {
    DaemonAction::Status
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct OpenParams {
    /// Graph to load and keep loaded for this server.
    pub graph: String,
    /// `shared` (default): other clients keep using the graph. `exclusive`:
    /// others get `busy` until it is released (it also expires when idle).
    #[serde(default)]
    pub mode: Option<LeaseMode>,
    /// Release the graph automatically after this many seconds.
    #[serde(default)]
    pub ttl: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CloseParams {
    /// Graph to give up.
    pub graph: String,
    /// Also save and unload the graph from the daemon (waits for requests
    /// that are running), so that another tool can use its file.
    #[serde(default)]
    pub unload: bool,
}
