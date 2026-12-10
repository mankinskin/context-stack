//! Presentation of a graph as protocol types: labels and token text, the
//! ascii/dot/mermaid/json renderings with their size gate, vertex and input
//! info, and the search result of a [`context_search::Lookup`].
//!
//! ```text
//! context-daemon ──► context-render ──► context-search · context-trace · context-api (types)
//!                         ▲
//!                  context-format (`.ctx` codec, export, import)
//! ```
//!
//! Every function reads a [`GraphView`]; nothing here opens, locks or
//! writes a graph.

pub mod ascii;
pub mod info;
pub mod render;
pub mod search;
pub mod text;

#[cfg(any(test, feature = "test-api"))]
pub mod testing;

use context_api::types::InputRecord;
use context_trace::positioned::PositionedGraph;

/// Read-only view of an open graph for queries.
pub struct GraphView<'a> {
    pub name: &'a str,
    pub graph: &'a PositionedGraph,
    /// The input log of the graph.
    pub inputs: &'a [InputRecord],
}
