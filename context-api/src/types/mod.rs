//! Serializable payload types of commands and results.
//!
//! Graph internals (`Token`, `VertexIndex`, compositions) never cross the
//! API: results carry plain indices, widths and (truncated) labels. All
//! offsets and widths are in atoms (chars).

pub mod logs;

use serde::{
    Deserialize,
    Serialize,
};

use crate::ts_export;

mod parse;

impl VertexRef {
    /// `"#123"` is an index, anything else a text.
    pub fn parse(text: impl Into<String>) -> Self {
        let text = text.into();
        match text.strip_prefix('#').and_then(|n| n.parse().ok()) {
            Some(index) => Self::Index(index),
            None => Self::Text(text),
        }
    }

    /// Digits only (`"123"`) are an index, anything else a text: for
    /// vertices in URL paths and query strings, where `#` starts a
    /// fragment.
    pub fn parse_digits(text: impl Into<String>) -> Self {
        let text = text.into();
        match text.parse() {
            Ok(index) if text.bytes().all(|b| b.is_ascii_digit()) => Self::Index(index),
            _ => Self::Text(text),
        }
    }
}

/// A graph: a name in the store (`<store>/<name>.ctx`) or a path ending in
/// `.ctx`.
pub type GraphRef = String;

ts_export! {
    /// A vertex by index or by its text.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum VertexRef {
        Index(usize),
        Text(String),
    }

    /// A vertex as seen by API clients.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct TokenInfo {
        pub index: usize,
        /// Width in atoms.
        pub width: usize,
        /// The vertex's text, truncated to the label width of the request
        /// (or the requested `span` of it).
        pub label: String,
        /// `label` is not the whole text.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pub label_truncated: bool,
    }

    /// Maximum label length: a number of chars, or `"full"` for the whole
    /// text.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(untagged)]
    pub enum LabelWidth {
        Chars(usize),
        Full(FullLabel),
    }

    /// The label width `"full"`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum FullLabel {
        Full,
    }

    /// Half-open atom range `[start, end)`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct Span {
        pub start: usize,
        pub end: usize,
    }

    // ---------------------------------------------------------------
    // Read inputs
    // ---------------------------------------------------------------

    /// A read input. Stdin is not a wire input: clients read it and send
    /// `Text` with label `"<stdin>"`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum Input {
        Text {
            text: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            label: Option<String>,
        },
        /// A file read by the executing process; refused unless the session
        /// allows file access below a directory.
        File { path: String },
    }

    /// How every input source is split into reader inputs.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum Split {
        /// The whole source is one input.
        #[default]
        None,
        /// One input per non-empty line.
        Lines,
        /// One input per blank-line separated paragraph.
        Paragraphs,
    }

    /// When a mutating command saves the graph.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum SavePolicy {
        /// The session's policy (one-shot CLI and default server: save now).
        #[default]
        Auto,
        Now,
        /// Keep the change in memory until `save`, `close` or shutdown.
        Defer,
    }

    /// One entry of a graph's input log (application metadata, not a graph
    /// mark).
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct InputRecord {
        pub id: u32,
        /// Text label, file path or `"<stdin>"`.
        pub label: String,
        /// Vertex index of the whole input.
        pub token: usize,
        /// Length in chars.
        pub width: usize,
        /// RFC 3339.
        pub read_at: String,
        /// The input's vertex, labelled with the requested label width;
        /// only when the request gives `label_width`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub vertex: Option<TokenInfo>,
    }

    // ---------------------------------------------------------------
    // Search
    // ---------------------------------------------------------------

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum SearchView {
        #[default]
        Summary,
        /// The search response: coverage, span and start/end paths.
        Path,
        /// Direct parents of the matched vertex.
        Parents,
    }

    /// Result size limits; `None` takes the session default. Unknown
    /// fields (limits of older clients) are ignored.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(default)]
    pub struct Limits {
        /// Maximum number of items (parents, inputs).
        pub limit: Option<usize>,
        /// Maximum label length: chars or `"full"` (default 80 chars).
        /// `inputs` labels each input's vertex only when this is given.
        pub label_width: Option<LabelWidth>,
        /// `vertex`: label the vertex with its chars `start..end` instead
        /// (must lie within the vertex width).
        pub span: Option<Span>,
    }

    /// Outcome of a search, included in every view.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum SearchOutcome {
        /// Some query chars were never read (or the query is empty).
        NotFound { unknown_chars: Vec<char> },
        /// The query is a vertex.
        Vertex { token: TokenInfo },
        /// The query occurs inside `host` (the narrowest vertex containing
        /// it) at `span`.
        InHost { host: TokenInfo, span: Span },
        /// Only the query prefix of `matched_chars` chars was found (inside
        /// `host` at `span`); the full query is not in the graph.
        Partial {
            host: TokenInfo,
            span: Span,
            matched_chars: usize,
            query_chars: usize,
        },
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct SearchResult {
        pub graph: String,
        pub query: String,
        pub outcome: SearchOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub path: Option<PathInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub parents: Option<Vec<ParentInfo>>,
        /// Number of distinct parents (`parents` keeps the first `limit`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub parents_total: Option<usize>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum Coverage {
        EntireRoot,
        Prefix,
        Postfix,
        Range,
    }

    /// One step of a search path: `child` occurs in `parent` at `offset`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct PathStep {
        pub parent: TokenInfo,
        pub offset: usize,
        pub child: TokenInfo,
    }

    /// The search response (`Response` of context-search) as data.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct PathInfo {
        pub root: TokenInfo,
        pub coverage: Coverage,
        /// Matched atoms in offsets of the root.
        pub span: Span,
        /// Query position of the match start.
        pub query_start: usize,
        /// Query position of the match end.
        pub checkpoint_position: usize,
        pub query_exhausted: bool,
        /// Top-down, root entry first.
        pub start_path: Vec<PathStep>,
        pub end_path: Vec<PathStep>,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub generation: u64,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct ParentInfo {
        pub parent: TokenInfo,
        pub offsets: Vec<usize>,
    }

    // ---------------------------------------------------------------
    // Graph information
    // ---------------------------------------------------------------

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct GraphSummary {
        pub name: String,
        pub path: String,
        pub vertex_count: usize,
        pub atom_count: usize,
        pub composite_count: usize,
        pub input_count: usize,
        /// Roots of finished sequences of a running read that are not
        /// recorded as inputs yet.
        #[serde(default)]
        pub pending_inputs: usize,
        pub total_input_chars: usize,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub generation: u64,
        pub created_at: String,
        pub modified_at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
        pub file_size: Option<u64>,
        /// Open in this session.
        pub open: bool,
        /// Unsaved changes in this session.
        pub dirty: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct OccurrenceInfo {
        pub offset: usize,
        pub child: TokenInfo,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct VertexInfo {
        /// Labelled with the chars `span` if the request gave one.
        pub token: TokenInfo,
        /// The requested span: `token.label` is these chars of the vertex.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub span: Option<Span>,
        pub is_atom: bool,
        /// Maximal child occurrences by offset (empty for atoms).
        pub composition: Vec<OccurrenceInfo>,
        /// The first `limit` parents by width, index.
        pub parents: Vec<ParentInfo>,
        /// Number of distinct parents.
        pub parents_total: usize,
        /// Ids of the inputs this vertex is the whole of.
        pub inputs: Vec<u32>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct InputList {
        pub total: usize,
        pub items: Vec<InputRecord>,
        /// Vertices of finished sequences of a running read that are not
        /// recorded as inputs yet.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub pending: Vec<usize>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct ValidationReport {
        pub valid: bool,
        /// Structural errors (`PositionedGraph::validate`).
        pub errors: Vec<String>,
        /// Composites that are not inputs and have fewer than two parent
        /// occurrences (retention invariant G6).
        pub retention_violations: Vec<TokenInfo>,
        /// Vertices of finished sequences of a running read, which count as
        /// inputs in the retention check but are not recorded yet.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub pending_inputs: Vec<usize>,
    }

    // ---------------------------------------------------------------
    // Read
    // ---------------------------------------------------------------

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum StepKind {
        Unknown,
        Forward { width: usize },
        Expansion { postfix: usize, expansion: usize },
    }

    /// One committed reader step (`context_read::Step`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct StepInfo {
        pub kind: StepKind,
        /// Root width after the step.
        pub root_width: usize,
        pub dissolved: usize,
        pub discarded: usize,
        pub stabilized: usize,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct ReadInputReport {
        pub id: u32,
        pub label: String,
        pub token: TokenInfo,
        pub chars: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub steps: Option<Vec<StepInfo>>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct SaveReport {
        pub path: String,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub bytes: u64,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub generation: u64,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct ReadReport {
        pub graph: String,
        pub inputs: Vec<ReadInputReport>,
        /// Labels of empty inputs that were skipped.
        pub skipped: Vec<String>,
        pub vertex_count_before: usize,
        pub vertex_count_after: usize,
        /// `None` if the save was deferred.
        pub saved: Option<SaveReport>,
    }

    // ---------------------------------------------------------------
    // Render, export, import
    // ---------------------------------------------------------------

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum RenderFormat {
        #[default]
        Ascii,
        AsciiDag,
        Dot,
        Mermaid,
        /// Vertices and edges as data, for viewers.
        Json,
    }

    /// Size gate of render and content-keyed export; `None` takes the
    /// default (64 vertices, 4 096 label chars). `force` lifts the defaults
    /// but not the session's hard cap.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(default)]
    pub struct Gate {
        pub max_vertices: Option<usize>,
        pub max_label_chars: Option<usize>,
        pub force: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct RenderEdge {
        pub parent: usize,
        pub child: usize,
        pub offset: usize,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct RenderGraph {
        pub vertices: Vec<TokenInfo>,
        pub edges: Vec<RenderEdge>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct RenderOutput {
        pub format: RenderFormat,
        /// Text output (all formats except `json`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        /// Data output (`json`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub graph: Option<RenderGraph>,
        pub vertices: usize,
        pub edges: usize,
    }

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum ExportFormat {
        /// Content-keyed v3 interchange document (oracle format); gated.
        #[default]
        InterchangeV3,
        /// The `.ctx` file bytes, base64 encoded.
        Native,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct ExportOutput {
        pub format: ExportFormat,
        /// JSON text (`interchange_v3`) or base64 (`native`).
        pub data: String,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub bytes: u64,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(tag = "format", rename_all = "snake_case")]
    pub enum ImportData {
        /// A v3 interchange JSON document.
        InterchangeV3 { document: String },
        /// `.ctx` file bytes, base64 encoded.
        Native { base64: String },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertex_refs() {
        assert_eq!(VertexRef::parse("#12"), VertexRef::Index(12));
        assert_eq!(VertexRef::parse("#x"), VertexRef::Text("#x".into()));
        assert_eq!(VertexRef::parse("abc"), VertexRef::Text("abc".into()));
        assert_eq!(VertexRef::parse("12"), VertexRef::Text("12".into()));
    }

    #[test]
    fn vertex_refs_from_digits() {
        assert_eq!(VertexRef::parse_digits("12"), VertexRef::Index(12));
        assert_eq!(VertexRef::parse_digits("+12"), VertexRef::Text("+12".into()));
        assert_eq!(VertexRef::parse_digits("#12"), VertexRef::Text("#12".into()));
    }
}
