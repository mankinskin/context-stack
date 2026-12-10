//! Loading, locking and summaries of loaded graphs.

use std::{
    fs,
    sync::{
        Arc,
        Mutex,
        TryLockError,
        atomic::Ordering,
    },
    time::Instant,
};

use context_trace::positioned::{
    GraphRead,
    NodeRef,
    VertexRead,
};

use super::{
    LoadedGraph,
    Graphs,
    PendingInputs,
    PendingSource,
    WriteAccess,
};
use context_render::GraphView;
use context_telemetry::fields;

use context_api::{
    error::ApiError,
    types::{
        GraphSummary,
        SavePolicy,
        SaveReport,
    },
    util::sync::lock,
};
use context_format::native::GraphMeta;

use crate::{
    store::{
        GraphLocation,
        OpenGraph,
        OpenMode,
    },
};

impl Graphs {
    /// Save a graph outside a mutating command (shutdown, close): a leased
    /// graph is locked for the save only.
    pub(super) fn save_open(
        &self,
        open: &mut OpenGraph,
    ) -> Result<SaveReport, ApiError> {
        if !self.leased() {
            return open.save();
        }
        open.acquire(&self.store)?;
        let report = open.save();
        open.release();
        report
    }

    pub(super) fn find_loaded(
        &self,
        location: &GraphLocation,
    ) -> Option<Arc<LoadedGraph>> {
        lock(&self.loaded).get(&location.path).cloned()
    }

    /// The open graph, opening it (shared or exclusive by `mode`; always
    /// exclusive when graphs are kept open, unlocked in lease mode, where
    /// [`Self::write_access`] locks it per mutation).
    pub(super) fn loaded(
        &self,
        graph: &str,
        mode: OpenMode,
    ) -> Result<Arc<LoadedGraph>, ApiError> {
        let location = self.store.resolve(graph)?;
        if let Some(slot) = self.find_loaded(&location) {
            slot.touch();
            if self.leased() {
                self.refresh(&slot)?;
            } else if mode == OpenMode::Exclusive {
                // Not under the `graphs` lock: a running read holds `open`.
                lock(&slot.open).upgrade(&self.store)?;
            }
            return Ok(slot);
        }
        let path_lock = self.path_lock(&location);
        let _loading = lock(&path_lock);
        if let Some(slot) = self.find_loaded(&location) {
            // Opened concurrently; kept-open loaded graphs are exclusive.
            return Ok(slot);
        }
        let started = Instant::now();
        let open = if self.leased() {
            self.store.load(graph)?
        } else if self.config.keep_open {
            self.store.open(graph, OpenMode::Exclusive)?
        } else {
            self.store.open(graph, mode)?
        };
        let took = started.elapsed();
        let mut longest = lock(&self.load_time);
        if longest.as_ref().is_none_or(|(_, longest)| took > *longest) {
            *longest = Some((location.name.clone(), took));
        }
        drop(longest);
        let slot = Arc::new(LoadedGraph::new(open));
        if self.config.keep_open {
            lock(&self.loaded).insert(location.path, slot.clone());
        }
        Ok(slot)
    }

    /// The lock serializing loads and creations of one graph.
    fn path_lock(
        &self,
        location: &GraphLocation,
    ) -> Arc<Mutex<()>> {
        lock(&self.loading).entry(location.path.clone()).or_default().clone()
    }

    /// Lease mode: reload a cached graph that another process saved. Skipped
    /// while a command of this session holds the writer slot (it holds the
    /// file lock, so the file cannot have changed).
    fn refresh(
        &self,
        slot: &Arc<LoadedGraph>,
    ) -> Result<(), ApiError> {
        let mut open = match slot.open.try_lock() {
            Ok(open) => open,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return Ok(()),
        };
        match open.refresh() {
            Ok(true) => slot.publish(&open),
            Ok(false) => {},
            Err(err) => {
                drop(open);
                self.drop_loaded(slot);
                return Err(err);
            },
        }
        Ok(())
    }

    /// Remove `slot` from the open graphs unless it was replaced meanwhile.
    pub(super) fn drop_loaded(
        &self,
        slot: &Arc<LoadedGraph>,
    ) {
        let mut graphs = lock(&self.loaded);
        if graphs.get(&slot.location.path).is_some_and(|open| Arc::ptr_eq(open, slot)) {
            graphs.remove(&slot.location.path);
            tracing::info!({ fields::GRAPH } = %slot.location.name, "graph unloaded");
        }
    }

    /// Write access to a graph for one mutating command; in lease mode
    /// it takes the exclusive file lock (reloading a graph saved by another
    /// process) until the returned guard drops.
    pub(super) fn write_access<'a>(
        &self,
        slot: &'a Arc<LoadedGraph>,
    ) -> Result<WriteAccess<'a>, ApiError> {
        let mut open = lock(&slot.open);
        if self.leased() {
            match open.acquire(&self.store) {
                Ok(true) => slot.publish(&open),
                Ok(false) => {},
                Err(err) => {
                    drop(open);
                    if matches!(err, ApiError::GraphNotFound { .. }) {
                        self.drop_loaded(slot);
                    }
                    return Err(err);
                },
            }
        }
        Ok(WriteAccess {
            open,
            lease: self.leased(),
        })
    }

    /// Close this registry's loaded graph that is about to be replaced or
    /// deleted; `Busy` (and the loaded graph kept) while another command uses it.
    pub(super) fn release(
        &self,
        location: &GraphLocation,
    ) -> Result<(), ApiError> {
        let mut graphs = lock(&self.loaded);
        if let Some(slot) = graphs.get(&location.path) {
            // Clones are only made under `graphs`, so the count cannot grow here.
            if Arc::strong_count(slot) > 1 {
                return Err(ApiError::Busy {
                    graph: location.name.clone(),
                    holder: None,
                    eta_ms: None,
                    reason: None,
                });
            }
            graphs.remove(&location.path);
        }
        Ok(())
    }

    /// Graph references that are paths must be allowed by the config.
    pub fn check_graph_ref(
        &self,
        graph: &str,
    ) -> Result<(), ApiError> {
        let location = self.store.resolve(graph)?;
        if !crate::store::is_path_ref(graph) || self.config.allow_graph_paths {
            return Ok(());
        }
        let refused = || {
            ApiError::FileAccess(format!(
                "graph paths are not allowed here; use a graph name instead of '{graph}'"
            ))
        };
        let root = self.config.allow_fs.as_ref().ok_or_else(refused)?.canonicalize()?;
        let parent = location
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        let parent = parent.canonicalize().map_err(|_| refused())?;
        if parent.starts_with(&root) {
            Ok(())
        } else {
            Err(refused())
        }
    }

    /// Create a graph (empty, saved) and open it.
    pub(super) fn create(
        &self,
        graph: &str,
        overwrite: bool,
    ) -> Result<Arc<LoadedGraph>, ApiError> {
        self.create_with(graph, overwrite, true)
    }

    /// [`Self::create`]; with `save` false the file is written by the
    /// command's first save (atomic `create`).
    pub(super) fn create_with(
        &self,
        graph: &str,
        overwrite: bool,
        save: bool,
    ) -> Result<Arc<LoadedGraph>, ApiError> {
        let location = self.store.resolve(graph)?;
        let path_lock = self.path_lock(&location);
        let _creating = lock(&path_lock);
        if self.find_loaded(&location).is_some() {
            if !overwrite {
                return Err(ApiError::GraphExists {
                    graph: location.name,
                });
            }
            self.release(&location)?;
        }
        let mut open = if save {
            self.store.create(graph, overwrite)?
        } else {
            self.store.create_unsaved(graph, overwrite)?
        };
        if save && self.leased() {
            open.release();
        }
        let slot = Arc::new(LoadedGraph::new(open));
        if self.config.keep_open {
            lock(&self.loaded).insert(location.path, slot.clone());
        }
        Ok(slot)
    }

    /// Summary of a loaded graph this command already holds.
    pub(super) fn summary_of(slot: &LoadedGraph) -> GraphSummary {
        let meta = slot.meta();
        let guard = slot.graph.read();
        let view = GraphView {
            name: &slot.location.name,
            graph: &guard,
            inputs: &meta.inputs,
        };
        Self::live_summary(&view, &meta, slot, &[])
    }

    pub(super) fn with_view<T>(
        &self,
        graph: &str,
        f: impl FnOnce(&GraphView<'_>, &GraphMeta, &LoadedGraph) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        self.with_view_pending(graph, &PendingInputs::none(), |view, meta, slot, _| f(view, meta, slot))
    }

    /// Like [`Self::with_view`], with the pending inputs of running reads.
    /// Order: graph guard, pending inputs, metadata. The reader emits
    /// `read.done` of a root under the write lock of its commit, so a root
    /// in the graph is pending, or recorded in the metadata read after it.
    /// The host lock is taken under the graph guard; nothing takes a graph
    /// while holding the host lock.
    pub(super) fn with_view_pending<T>(
        &self,
        graph: &str,
        source: &PendingSource,
        f: impl FnOnce(&GraphView<'_>, &GraphMeta, &LoadedGraph, &PendingInputs) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let slot = self.loaded(graph, OpenMode::Shared)?;
        let guard = slot.graph.read();
        let pending = source();
        let meta = slot.meta();
        let view = GraphView {
            name: &slot.location.name,
            graph: &guard,
            inputs: &meta.inputs,
        };
        f(&view, &meta, &slot, &pending)
    }

    fn live_summary(
        view: &GraphView<'_>,
        meta: &GraphMeta,
        slot: &LoadedGraph,
        pending: &[usize],
    ) -> GraphSummary {
        let vertex_count = view.graph.vertex_count();
        let atom_count = view
            .graph
            .vertices()
            .filter(|vertex| matches!(vertex.node(), NodeRef::Atom(_)))
            .count();
        GraphSummary {
            name: slot.location.name.clone(),
            path: slot.location.path.display().to_string(),
            vertex_count,
            atom_count,
            composite_count: vertex_count - atom_count,
            input_count: meta.inputs.len(),
            pending_inputs: context_render::info::unrecorded(view, pending).len(),
            total_input_chars: meta.total_input_chars(),
            generation: view.graph.generation().base,
            created_at: meta.created_at.clone(),
            modified_at: meta.modified_at.clone(),
            file_size: fs::metadata(&slot.location.path).ok().map(|m| m.len()),
            open: true,
            dirty: slot.dirty.load(Ordering::SeqCst),
        }
    }

    pub(super) fn summary(
        &self,
        graph: &str,
        pending: &PendingSource,
    ) -> Result<GraphSummary, ApiError> {
        let location = self.store.resolve(graph)?;
        match self.find_loaded(&location) {
            Some(_) => self.with_view_pending(graph, pending, |view, meta, slot, pending| {
                let pending = pending.of(&slot.location.path);
                Ok(Self::live_summary(view, meta, slot, pending))
            }),
            None => self.store.summary(graph),
        }
    }

    pub(super) fn should_save(
        &self,
        policy: SavePolicy,
    ) -> bool {
        // A leased graph must be saved before its lock is released.
        self.leased()
            || match policy {
                SavePolicy::Now => true,
                SavePolicy::Defer => false,
                SavePolicy::Auto => self.save_on_write.load(Ordering::SeqCst),
            }
    }
}
