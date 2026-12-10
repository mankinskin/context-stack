//! Import of interchange and native data.

use std::path::Path;

use context_trace::positioned::{
    PositionedGraph,
    interchange::PositionedGraphSnapshot,
};

use context_api::{
    error::ApiError,
    types::{
        ImportData,
        InputRecord,
        VertexRef,
    },
};
use context_render::text;

use crate::{
    base64::base64_decode,
    native::{
        self,
        GraphMeta,
    },
};

/// Decode import data into a validated graph and its metadata (input log;
/// `name` is the target graph name).
pub fn import(
    name: &str,
    data: ImportData,
) -> Result<(GraphMeta, PositionedGraph), ApiError> {
    let invalid = |what: &str, e: String| ApiError::InvalidInput(format!("{what}: {e}"));
    match data {
        ImportData::InterchangeV3 { document } => {
            let snapshot: PositionedGraphSnapshot = serde_json::from_str(&document)
                .map_err(|e| invalid("invalid interchange document", e.to_string()))?;
            snapshot
                .validate()
                .map_err(|e| invalid("invalid interchange document", e))?;
            let graph = PositionedGraph::from_interchange(&snapshot.graph)
                .map_err(|e| invalid("invalid interchange graph", e))?;
            let mut meta = GraphMeta::new(name);
            let read_at = native::now();
            for (i, corpus_text) in snapshot.corpus.iter().enumerate() {
                let token = text::resolve_vertex(&graph, &VertexRef::Text(corpus_text.clone()))
                    .map_err(|e| invalid(&format!("corpus text {i}"), e.to_string()))?;
                meta.inputs.push(InputRecord {
                    id: i as u32,
                    label: format!("corpus[{i}]"),
                    token: token.0,
                    width: corpus_text.chars().count(),
                    read_at: read_at.clone(),
                    vertex: None,
                });
            }
            Ok((meta, graph))
        },
        ImportData::Native { base64 } => {
            let bytes = base64_decode(&base64).map_err(|e| invalid("invalid base64", e))?;
            let (stored, graph) = native::decode(Path::new("<import>"), &bytes)?;
            let mut meta = GraphMeta::new(name);
            meta.inputs = stored.inputs;
            Ok((meta, graph))
        },
    }
}
