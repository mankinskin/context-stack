//! The `.ctx` graph file on disk. The codec is `context_format::native`.
//!
//! Files are replaced atomically (temporary file, fsync, rename, fsync of
//! the directory), so a crash leaves either the old or the new file.

use std::{
    fs::{
        self,
        File,
    },
    io::BufReader,
    path::Path,
    time::Instant,
};

use context_telemetry::fields;
use tracing::field::Empty;

use context_format::native::{
    decode,
    read_meta_from,
};
use context_trace::positioned::PositionedGraph;

use context_api::error::ApiError;

pub use context_api::util::file::write_atomic;
pub use context_format::native::GraphMeta; // until E3

/// Read only the header and metadata (no checksum or graph decode).
pub fn read_meta(path: &Path) -> Result<GraphMeta, ApiError> {
    read_meta_from(path, BufReader::new(File::open(path)?))
}

/// Read and decode the file of graph `graph` (`load` span, `graph loaded`).
pub fn read(
    graph: &str,
    path: &Path,
) -> Result<(GraphMeta, PositionedGraph), ApiError> {
    let span = tracing::debug_span!("load", { fields::GRAPH } = graph, { fields::BYTES } = Empty);
    let _load = span.enter();
    let started = Instant::now();
    let bytes = fs::read(path)?;
    span.record(fields::BYTES, bytes.len() as u64);
    let loaded = decode(path, &bytes)?;
    tracing::info!(
        { fields::GRAPH } = graph,
        { fields::BYTES } = bytes.len() as u64,
        { fields::MS } = started.elapsed().as_millis() as u64,
        "graph loaded"
    );
    Ok(loaded)
}

#[cfg(test)]
pub(crate) mod tests {
    use context_api::util::file::testing::fail_before_rename;
    use context_format::native::encode;

    use super::*;

    fn sample() -> (GraphMeta, PositionedGraph) {
        let graph = context_trace::positioned::PositionedGraphRef::new(
            PositionedGraph::default(),
        );
        context_read::read(&graph, "abcabca".chars());
        context_read::read(&graph, "bcab".chars());
        let graph = graph.read().clone();
        let mut meta = GraphMeta::new("sample");
        meta.vertex_count = graph.vertex_count();
        (meta, graph)
    }

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.ctx");
        let (meta, graph) = sample();
        write_atomic(&path, &encode(&meta, &graph).unwrap()).unwrap();
        let (meta2, graph2) = read("sample", &path).unwrap();
        assert_eq!(meta, meta2);
        assert_eq!(encode(&meta2, &graph2).unwrap(), encode(&meta, &graph).unwrap());
        assert_eq!(read_meta(&path).unwrap(), meta);
    }

    #[test]
    fn crash_before_rename_keeps_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.ctx");
        let (meta, graph) = sample();
        let old = encode(&GraphMeta::new("sample"), &PositionedGraph::default()).unwrap();
        write_atomic(&path, &old).unwrap();
        fail_before_rename(true);
        assert!(write_atomic(&path, &encode(&meta, &graph).unwrap()).is_err());
        fail_before_rename(false);
        assert_eq!(fs::read(&path).unwrap(), old);
        assert!(read("sample", &path).is_ok());
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty());
    }
}
