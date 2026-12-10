//! Export of a graph as interchange or native data.

use context_trace::positioned::{
    GraphRead,
    interchange::PositionedGraphSnapshot,
};

use context_api::{
    error::ApiError,
    types::{
        ExportFormat,
        ExportOutput,
        Gate,
    },
};
use context_render::{
    GraphView,
    render::{
        check_gate,
        subgraph,
    },
    text,
};

use crate::{
    base64::base64_encode,
    native::{
        self,
        GraphMeta,
    },
};

pub fn export(
    view: &GraphView<'_>,
    meta: &GraphMeta,
    format: ExportFormat,
    gate: &Gate,
    render_cap: Option<usize>,
) -> Result<ExportOutput, ApiError> {
    match format {
        ExportFormat::InterchangeV3 => {
            let graph = view.graph;
            let vertices = graph.vertices().count();
            // Content keys spell out every vertex: Θ(Σ widths).
            let label_chars = subgraph(graph, None, None).label_chars(graph);
            check_gate(vertices, label_chars, gate, render_cap)?;
            // Not validated: a graph without inputs has an empty corpus.
            let corpus = view
                .inputs
                .iter()
                .map(|input| text::text(graph, context_trace::VertexIndex(input.token)))
                .collect();
            let snapshot = PositionedGraphSnapshot::new(corpus, graph.to_interchange());
            let data = serde_json::to_string(&snapshot)
                .map_err(|e| ApiError::Internal(format!("encode interchange: {e}")))?;
            Ok(ExportOutput {
                format,
                bytes: data.len() as u64,
                data,
            })
        },
        ExportFormat::Native => {
            let bytes = native::encode(meta, view.graph)?;
            Ok(ExportOutput {
                format,
                bytes: bytes.len() as u64,
                data: base64_encode(&bytes),
            })
        },
    }
}
