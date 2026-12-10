//! The graph store: `<store>/<name>.ctx` files and their locks.
//!
//! ```text
//! <store>/corpus.ctx              graph file (see [`file`])
//! <store>/corpus.ctx.lock         advisory lock: exclusive while open for writing
//! ```

pub mod file;
mod graphs;
mod lock;
#[cfg(test)]
mod tests;

pub use self::{
    graphs::GraphStore,
    lock::lock_holder,
};

use std::{
    fs::{
        self,
        File,
    },
    path::{
        Path,
        PathBuf,
    },
    time::Instant,
};

use context_telemetry::fields;

use context_trace::positioned::{
    GraphRead,
    NodeRef,
    PositionedGraphRef,
    VertexRead,
};
use fs2::FileExt;

use context_format::native::GraphMeta;
use context_api::{
    error::ApiError,
    types::{
        GraphSummary,
        SaveReport,
    },
};

/// File extension of graph files.
pub const EXTENSION: &str = "ctx";

/// Whether a graph reference is a path (ends in `.ctx`) rather than a name.
pub fn is_path_ref(graph: &str) -> bool {
    Path::new(graph).extension().is_some_and(|ext| ext == EXTENSION)
}

/// A resolved graph reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphLocation {
    /// Display name: the store name, or the file stem of a path.
    pub name: String,
    pub path: PathBuf,
}

impl GraphLocation {
    fn with_suffix(
        &self,
        suffix: &str,
    ) -> PathBuf {
        let mut name = self.path.file_name().unwrap_or_default().to_os_string();
        name.push(suffix);
        self.path.with_file_name(name)
    }

    pub fn lock_path(&self) -> PathBuf {
        self.with_suffix(".lock")
    }

    /// The retired discovery file; kept so tests can check none is written.
    pub fn server_path(&self) -> PathBuf {
        self.with_suffix(".server.json")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.with_suffix(".logs")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    /// Queries; other readers may hold the graph too.
    Shared,
    /// Mutations; no other process may open the graph.
    Exclusive,
}

fn summary(
    location: &GraphLocation,
    meta: &GraphMeta,
    file_size: Option<u64>,
    open: bool,
    dirty: bool,
) -> GraphSummary {
    GraphSummary {
        name: location.name.clone(),
        path: location.path.display().to_string(),
        vertex_count: meta.vertex_count,
        atom_count: meta.atom_count,
        composite_count: meta.vertex_count - meta.atom_count,
        input_count: meta.inputs.len(),
        pending_inputs: 0,
        total_input_chars: meta.total_input_chars(),
        generation: meta.generation,
        created_at: meta.created_at.clone(),
        modified_at: meta.modified_at.clone(),
        file_size,
        open,
        dirty,
    }
}

/// Identity of one saved version of a graph file: saves replace the file
/// (new inode, size or mtime), so a changed stamp means another process
/// saved meanwhile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64),
}

impl FileStamp {
    fn of(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            inode: (metadata.dev(), metadata.ino()),
        })
    }
}

/// A graph loaded in memory with its lock.
#[derive(Debug)]
pub struct OpenGraph {
    pub location: GraphLocation,
    pub meta: GraphMeta,
    pub graph: PositionedGraphRef,
    mode: OpenMode,
    /// Held for its lock (released on drop); `None` while released.
    lock: Option<File>,
    /// The file version the graph was loaded from or last saved as.
    stamp: Option<FileStamp>,
    dirty: bool,
}

impl OpenGraph {
    pub fn name(&self) -> &str {
        &self.location.name
    }

    pub fn mode(&self) -> OpenMode {
        self.mode
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Upgrade a shared open to exclusive (no reload needed: writers need
    /// the exclusive lock, so the file did not change meanwhile).
    pub fn upgrade(
        &mut self,
        store: &GraphStore,
    ) -> Result<(), ApiError> {
        if self.mode == OpenMode::Shared {
            let Some(lock) = &self.lock else {
                return self.acquire(store).map(|_| ());
            };
            let mut lost = false;
            let upgraded = store.lock_polling(&self.location, || {
                if FileExt::try_lock_exclusive(lock).is_ok() {
                    return true;
                }
                // A failed flock conversion drops the shared lock; take it again.
                lost = FileExt::try_lock_shared(lock).is_err();
                lost
            });
            if lost {
                return Err(ApiError::Internal(format!(
                    "lost the shared lock of graph '{}'; reopen it",
                    self.name()
                )));
            }
            upgraded?;
            self.mode = OpenMode::Exclusive;
        }
        Ok(())
    }

    /// Drop the file lock but keep the graph in memory, so other processes
    /// can open the graph between commands. Unsaved changes may be lost:
    /// the next [`Self::refresh`] replaces them by a newer file version.
    pub fn release(&mut self) {
        self.lock = None;
        self.mode = OpenMode::Shared;
    }

    /// Take the exclusive lock of a released graph and reload it if
    /// another process saved meanwhile. Returns whether it reloaded.
    pub fn acquire(
        &mut self,
        store: &GraphStore,
    ) -> Result<bool, ApiError> {
        if self.lock.is_some() {
            self.upgrade(store)?;
            return Ok(false);
        }
        self.lock = Some(store.lock(&self.location, OpenMode::Exclusive)?);
        self.mode = OpenMode::Exclusive;
        self.refresh().inspect_err(|_| self.release())
    }

    /// Reload the graph if its file changed since it was loaded or saved.
    /// Returns whether it reloaded; `GraphNotFound` if the file was deleted.
    pub fn refresh(&mut self) -> Result<bool, ApiError> {
        let stamp = FileStamp::of(&self.location.path);
        if stamp == self.stamp {
            return Ok(false);
        }
        if stamp.is_none() {
            return Err(ApiError::GraphNotFound {
                graph: self.location.name.clone(),
            });
        }
        let (meta, graph) = file::read(&self.location.name, &self.location.path)?;
        *self.graph.write() = graph;
        self.meta = meta;
        self.stamp = stamp;
        self.dirty = false;
        Ok(true)
    }

    /// Refresh the metadata counts from the graph.
    fn update_counts(&mut self) {
        let graph = self.graph.read();
        self.meta.vertex_count = graph.vertex_count();
        self.meta.atom_count = graph
            .vertices()
            .filter(|vertex| matches!(vertex.node(), NodeRef::Atom(_)))
            .count();
        self.meta.generation = graph.generation().base;
    }

    /// Atomically write the graph and its metadata.
    pub fn save(&mut self) -> Result<SaveReport, ApiError> {
        if self.mode != OpenMode::Exclusive {
            return Err(ApiError::Internal(format!(
                "graph '{}' is not open for writing",
                self.name()
            )));
        }
        let span = tracing::debug_span!("save", { fields::GRAPH } = %self.location.name);
        let _save = span.enter();
        let started = Instant::now();
        self.update_counts();
        self.meta.modified_at = context_format::native::now();
        let bytes = {
            let graph = self.graph.read();
            context_format::native::encode(&self.meta, &graph)?
        };
        file::write_atomic(&self.location.path, &bytes)?;
        self.stamp = FileStamp::of(&self.location.path);
        self.dirty = false;
        tracing::info!(
            { fields::GRAPH } = %self.location.name,
            { fields::BYTES } = bytes.len() as u64,
            { fields::GENERATION } = self.meta.generation,
            { fields::MS } = started.elapsed().as_millis() as u64,
            "graph saved"
        );
        Ok(SaveReport {
            path: self.location.path.display().to_string(),
            bytes: bytes.len() as u64,
            generation: self.meta.generation,
        })
    }

    /// Summary of the in-memory state.
    pub fn summary(&mut self) -> GraphSummary {
        self.update_counts();
        let file_size = fs::metadata(&self.location.path).ok().map(|m| m.len());
        summary(&self.location, &self.meta, file_size, true, self.dirty)
    }
}
