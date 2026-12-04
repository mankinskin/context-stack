//! The in-process executor shared by every transport.

use std::{
    collections::HashMap,
    fs,
    ops::{
        Deref,
        DerefMut,
    },
    path::PathBuf,
    sync::{
        Arc,
        Mutex,
        MutexGuard,
        RwLock,
        TryLockError,
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
    thread,
    time::{
        Duration,
        Instant,
    },
};

/// Stack of the thread every command runs on.
const COMMAND_STACK_SIZE: usize = 256 << 20;

use context_trace::positioned::{
    GraphRead,
    NodeRef,
    PositionedGraphRef,
    VertexRead,
};

use crate::{
    command::{
        Command,
        CommandResult,
        Request,
        Response,
    },
    error::ApiError,
    event::{
        Event,
        EventSink,
    },
    ops::{
        self,
        View,
        read::Item,
    },
    store::{
        GraphLocation,
        GraphStore,
        OpenGraph,
        OpenMode,
        file::GraphMeta,
    },
    types::{
        GraphSummary,
        ReadReport,
        SavePolicy,
        SaveReport,
    },
};

/// When `SavePolicy::Auto` saves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SaveMode {
    /// Save after every mutating command (one-shot CLI, default server).
    #[default]
    OnWrite,
    /// Save only on `save`, `close` and [`Session::shutdown`].
    Manual,
}

#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// Directory of `<name>.ctx` graphs.
    pub store_dir: PathBuf,
    pub save: SaveMode,
    /// Keep graphs open (exclusively locked) between commands (server,
    /// shell). When false, every command opens and closes the graphs it
    /// uses (one-shot CLI).
    pub keep_open: bool,
    /// With `keep_open`: keep graphs in memory but hold no file lock
    /// between commands, so several processes can share a graph (one MCP
    /// server per agent session). Queries take no lock and reload the
    /// graph when another process saved it; mutations hold the exclusive
    /// lock only while they run, reload a stale graph first and always
    /// save before releasing it.
    pub lease: bool,
    /// Lease mode: unload a graph that no command used for this long (it is
    /// saved first if dirty), checked when a command starts and by
    /// [`Session::evict_idle`]. `None` keeps graphs for the life of the
    /// session.
    pub idle_evict: Option<Duration>,
    /// Wait up to this long for a file lock held by another process,
    /// reporting the holder pid in a `Wait` event, instead of failing with
    /// `Locked` at once (`--wait`).
    pub lock_wait: Option<Duration>,
    /// `Input::File` paths are allowed below this directory; `None` refuses
    /// file inputs.
    pub allow_fs: Option<PathBuf>,
    /// Hard vertex cap of render/export that `Gate::force` cannot lift.
    pub render_cap: Option<usize>,
    /// Accept graph references that are paths (`*.ctx`) anywhere. When false,
    /// paths are accepted only below `allow_fs`; names always work.
    pub allow_graph_paths: bool,
}

impl SessionConfig {
    pub fn new(store_dir: impl Into<PathBuf>) -> Self {
        Self {
            store_dir: store_dir.into(),
            save: SaveMode::OnWrite,
            keep_open: false,
            lease: false,
            idle_evict: None,
            lock_wait: None,
            allow_fs: None,
            render_cap: None,
            allow_graph_paths: false,
        }
    }
}

/// An open graph shared by concurrent commands.
///
/// Mutations hold `open` (the writer slot) for their whole duration;
/// queries never take it: they read `graph` (the reader commits per step
/// under its write lock) and the metadata snapshot published after every
/// mutation.
struct GraphSlot {
    location: GraphLocation,
    graph: PositionedGraphRef,
    meta: RwLock<Arc<GraphMeta>>,
    dirty: AtomicBool,
    open: Mutex<OpenGraph>,
    /// When a command last started or ended on this graph.
    used: Mutex<Instant>,
}

impl GraphSlot {
    fn new(open: OpenGraph) -> Self {
        Self {
            location: open.location.clone(),
            graph: open.graph.clone(),
            meta: RwLock::new(Arc::new(open.meta.clone())),
            dirty: AtomicBool::new(open.is_dirty()),
            open: Mutex::new(open),
            used: Mutex::new(Instant::now()),
        }
    }

    fn touch(&self) {
        *lock(&self.used) = Instant::now();
    }

    fn meta(&self) -> Arc<GraphMeta> {
        self.meta.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn publish(
        &self,
        open: &OpenGraph,
    ) {
        *self.meta.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(open.meta.clone());
        self.dirty.store(open.is_dirty(), Ordering::SeqCst);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The writer slot of a graph, exclusively locked for one mutating command.
/// In lease mode the file lock is released when the command ends.
struct Writer<'a> {
    open: MutexGuard<'a, OpenGraph>,
    lease: bool,
}

impl Deref for Writer<'_> {
    type Target = OpenGraph;

    fn deref(&self) -> &OpenGraph {
        &self.open
    }
}

impl DerefMut for Writer<'_> {
    fn deref_mut(&mut self) -> &mut OpenGraph {
        &mut self.open
    }
}

impl Drop for Writer<'_> {
    fn drop(&mut self) {
        if self.lease {
            self.open.release();
        }
    }
}

/// Executes [`Request`]s against the graphs of one store.
///
/// `execute` takes `&self`, so a server can run queries concurrently.
pub struct Session {
    config: SessionConfig,
    store: GraphStore,
    events: Option<EventSink>,
    graphs: Mutex<HashMap<PathBuf, Arc<GraphSlot>>>,
    /// One lock per graph path, held while the graph is loaded or created,
    /// so `graphs` is not held during a load (other graphs stay usable).
    loading: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
    /// `config.save`, changeable while the session runs.
    save_on_write: AtomicBool,
    /// The longest graph load since [`Session::take_load_time`].
    load_time: Mutex<Option<(String, Duration)>>,
}

impl Session {
    pub fn new(config: SessionConfig) -> Self {
        Self {
            store: GraphStore::new(config.store_dir.clone()).with_lock_wait(config.lock_wait),
            events: None,
            graphs: Mutex::new(HashMap::new()),
            loading: Mutex::new(HashMap::new()),
            save_on_write: AtomicBool::new(config.save == SaveMode::OnWrite),
            load_time: Mutex::new(None),
            config,
        }
    }

    /// The longest graph load (name and duration) since the last call, if
    /// a graph was loaded from its file (the load-time hint of the CLI).
    pub fn take_load_time(&self) -> Option<(String, Duration)> {
        lock(&self.load_time).take()
    }

    /// Change when `SavePolicy::Auto` saves (the daemon's `configure`).
    pub fn set_save_mode(
        &self,
        mode: SaveMode,
    ) {
        self.save_on_write.store(mode == SaveMode::OnWrite, Ordering::SeqCst);
    }

    pub fn config(&self) -> &SessionConfig {
        &self.config
    }

    /// Whether graphs are cached without holding their file locks.
    fn leased(&self) -> bool {
        self.config.keep_open && self.config.lease
    }

    pub fn store(&self) -> &GraphStore {
        &self.store
    }

    /// Receive events of mutating commands (read progress, graph changed,
    /// saved).
    pub fn set_event_sink(
        &mut self,
        sink: EventSink,
    ) {
        self.store.set_wait_sink(sink.clone());
        self.events = Some(sink);
    }

    fn emit(
        &self,
        event: Event,
    ) {
        if let Some(sink) = &self.events {
            sink(&event);
        }
    }

    /// Run a request. Panics of the algorithms are caught: the in-memory
    /// state of the affected graph is dropped (the next command reloads its
    /// last save) and an internal error is returned.
    pub fn execute(
        &self,
        request: Request,
    ) -> Response {
        self.execute_with(request, None)
    }

    /// [`Self::execute`], additionally sending the `ReadProgress` events of
    /// this request (and only those) to `on_event`. The session's global
    /// sink still receives every event.
    pub fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        self.execute_with(request, Some(on_event))
    }

    fn execute_with(
        &self,
        request: Request,
        observed: Option<EventSink>,
    ) -> Response {
        let Request { id, command } = request;
        self.evict_idle();
        let graph = command.graph().map(str::to_string);
        let checked = match &graph {
            Some(graph) => self.check_graph_ref(graph),
            None => Ok(()),
        };
        if let Err(err) = checked {
            return Response::from_result(id, Err(err));
        }
        // The algorithms recurse over the nesting depth of the graph, which
        // grows with repetitive input, so commands run on a thread with a
        // large (lazily committed) stack; a panic there is caught by `join`.
        let joined = thread::scope(|scope| {
            thread::Builder::new()
                .name("context-command".into())
                .stack_size(COMMAND_STACK_SIZE)
                .spawn_scoped(scope, || self.run(id, command, observed.as_ref()))
                .map(|handle| handle.join())
        });
        let result = match joined {
            Ok(Ok(result)) => result,
            Ok(Err(payload)) => {
                let message = payload
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".into());
                if let Some(graph) = &graph {
                    self.forget(graph);
                }
                Err(ApiError::Internal(format!(
                    "command panicked: {message}; unsaved changes of the graph were dropped"
                )))
            },
            Err(err) => Err(ApiError::Internal(format!("cannot start command thread: {err}"))),
        };
        if let Some(slot) = graph.as_deref().and_then(|g| self.store.resolve(g).ok()).and_then(|l| self.open_slot(&l)) {
            slot.touch();
        }
        Response::from_result(id, result)
    }

    /// Lease mode with `idle_evict`: unload the graphs no command used for
    /// that long, saving dirty ones first (a failed save keeps the graph).
    /// Graphs a command is using stay. Returns the names unloaded.
    pub fn evict_idle(&self) -> Vec<String> {
        let Some(idle) = self.config.idle_evict.filter(|_| self.leased()) else {
            return Vec::new();
        };
        let now = Instant::now();
        let candidates: Vec<_> = {
            let mut graphs = lock(&self.graphs);
            let paths: Vec<_> = graphs
                .iter()
                .filter(|(_, slot)| {
                    // Clones are only made under `graphs`: a count of one means no command uses it.
                    Arc::strong_count(slot) == 1 && now.duration_since(*lock(&slot.used)) >= idle
                })
                .map(|(path, _)| path.clone())
                .collect();
            paths.iter().filter_map(|path| graphs.remove(path)).collect()
        };
        let mut evicted = Vec::new();
        for slot in candidates {
            let kept = {
                let mut open = lock(&slot.open);
                if open.is_dirty() {
                    match self.save_open(&mut open) {
                        Ok(_) => false,
                        Err(_) => true,
                    }
                } else {
                    false
                }
            };
            if kept {
                // Unless a load replaced it meanwhile.
                lock(&self.graphs).entry(slot.location.path.clone()).or_insert(slot);
            } else {
                evicted.push(slot.location.name.clone());
            }
        }
        evicted.sort();
        evicted
    }

    /// Save every dirty open graph and close all graphs. A graph that fails
    /// to save stays open with its changes; the first error is returned.
    pub fn shutdown(&self) -> Result<(), ApiError> {
        self.close_all().into_iter().next().map_or(Ok(()), |(_, err)| Err(err))
    }

    /// Save every dirty open graph and close all graphs. Graphs that fail
    /// to save stay open with their changes; they are returned by name with
    /// their errors.
    pub fn close_all(&self) -> Vec<(String, ApiError)> {
        let slots: Vec<_> = lock(&self.graphs).values().cloned().collect();
        let mut failed = Vec::new();
        for slot in slots {
            let saved = {
                let mut open = lock(&slot.open);
                if open.is_dirty() {
                    let saved = self.save_open(&mut open);
                    if saved.is_ok() {
                        slot.publish(&open);
                        self.emit(Event::Saved {
                            graph: slot.location.name.clone(),
                            generation: open.meta.generation,
                        });
                    }
                    saved.map(drop)
                } else {
                    Ok(())
                }
            };
            match saved {
                Ok(()) => self.drop_slot(&slot),
                Err(err) => failed.push((slot.location.name.clone(), err)),
            }
        }
        failed
    }

    /// Save the open graphs with unsaved changes (`--save interval`),
    /// without counting as their use. Clean graphs are skipped, and so are
    /// graphs a mutating command holds (it saves them by its policy, or the
    /// next call does). Returns the graphs saved or failing to save.
    pub fn save_dirty(&self) -> Vec<(String, Result<SaveReport, ApiError>)> {
        let slots: Vec<_> = lock(&self.graphs)
            .values()
            .filter(|slot| slot.dirty.load(Ordering::SeqCst))
            .cloned()
            .collect();
        let mut saved = Vec::new();
        for slot in slots {
            let mut open = match slot.open.try_lock() {
                Ok(open) => open,
                Err(TryLockError::Poisoned(e)) => e.into_inner(),
                Err(TryLockError::WouldBlock) => continue,
            };
            if !open.is_dirty() {
                continue;
            }
            let report = self.save_open(&mut open);
            if let Ok(report) = &report {
                slot.publish(&open);
                self.emit(Event::Saved {
                    graph: slot.location.name.clone(),
                    generation: report.generation,
                });
            }
            saved.push((slot.location.name.clone(), report));
        }
        saved
    }

    /// Names of the graphs open in this session.
    pub fn open_graphs(&self) -> Vec<String> {
        let mut names: Vec<_> = lock(&self.graphs)
            .values()
            .map(|slot| slot.location.name.clone())
            .collect();
        names.sort();
        names
    }

    /// Locations of the graphs open in this session.
    pub fn open_locations(&self) -> Vec<GraphLocation> {
        let mut locations: Vec<_> = lock(&self.graphs)
            .values()
            .map(|slot| slot.location.clone())
            .collect();
        locations.sort_by(|a, b| a.path.cmp(&b.path));
        locations
    }

    /// Whether this session holds the graph in memory.
    pub fn is_open(
        &self,
        location: &GraphLocation,
    ) -> bool {
        // No clone of the slot: a clone would make `release_slot` see it as busy.
        lock(&self.graphs).contains_key(&location.path)
    }

    /// Vertices of a graph held in memory.
    pub fn open_vertex_count(
        &self,
        location: &GraphLocation,
    ) -> Option<usize> {
        let graphs = lock(&self.graphs);
        graphs.get(&location.path).map(|slot| slot.graph.read().vertex_count())
    }

    /// Load a graph into memory (a kept-open session keeps it).
    pub fn load(
        &self,
        graph: &str,
    ) -> Result<(), ApiError> {
        self.slot(graph, OpenMode::Shared).map(drop)
    }

    /// Save a graph held in memory if `save` and dirty, then drop it and
    /// its file lock (once running commands release it). A failed save
    /// keeps the graph. Not held: nothing to do.
    pub fn unload(
        &self,
        graph: &str,
        save: bool,
    ) -> Result<Option<SaveReport>, ApiError> {
        let location = self.store.resolve(graph)?;
        let Some(slot) = self.open_slot(&location) else {
            return Ok(None);
        };
        let mut saved = None;
        {
            let mut open = lock(&slot.open);
            if save && open.is_dirty() {
                saved = Some(self.save_open(&mut open)?);
                slot.publish(&open);
            }
        }
        self.drop_slot(&slot);
        Ok(saved)
    }

    fn forget(
        &self,
        graph: &str,
    ) {
        if let Ok(location) = self.store.resolve(graph) {
            lock(&self.graphs).remove(&location.path);
        }
    }

    // ── slots ───────────────────────────────────────────────────────

    /// Save a graph outside a mutating command (shutdown, close): a leased
    /// graph is locked for the save only.
    fn save_open(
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

    fn open_slot(
        &self,
        location: &GraphLocation,
    ) -> Option<Arc<GraphSlot>> {
        lock(&self.graphs).get(&location.path).cloned()
    }

    /// The open graph, opening it (shared or exclusive by `mode`; always
    /// exclusive when graphs are kept open, unlocked in lease mode, where
    /// [`Self::writer`] locks it per mutation).
    fn slot(
        &self,
        graph: &str,
        mode: OpenMode,
    ) -> Result<Arc<GraphSlot>, ApiError> {
        let location = self.store.resolve(graph)?;
        if let Some(slot) = self.open_slot(&location) {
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
        if let Some(slot) = self.open_slot(&location) {
            // Opened concurrently; kept-open slots are exclusive.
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
        let slot = Arc::new(GraphSlot::new(open));
        if self.config.keep_open {
            lock(&self.graphs).insert(location.path, slot.clone());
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
        slot: &Arc<GraphSlot>,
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
                self.drop_slot(slot);
                return Err(err);
            },
        }
        Ok(())
    }

    /// Remove `slot` from the open graphs unless it was replaced meanwhile.
    fn drop_slot(
        &self,
        slot: &Arc<GraphSlot>,
    ) {
        let mut graphs = lock(&self.graphs);
        if graphs.get(&slot.location.path).is_some_and(|open| Arc::ptr_eq(open, slot)) {
            graphs.remove(&slot.location.path);
        }
    }

    /// The writer slot of a graph for one mutating command; in lease mode
    /// it takes the exclusive file lock (reloading a graph saved by another
    /// process) until the returned guard drops.
    fn writer<'a>(
        &self,
        slot: &'a Arc<GraphSlot>,
    ) -> Result<Writer<'a>, ApiError> {
        let mut open = lock(&slot.open);
        if self.leased() {
            match open.acquire(&self.store) {
                Ok(true) => slot.publish(&open),
                Ok(false) => {},
                Err(err) => {
                    drop(open);
                    if matches!(err, ApiError::GraphNotFound { .. }) {
                        self.drop_slot(slot);
                    }
                    return Err(err);
                },
            }
        }
        Ok(Writer {
            open,
            lease: self.leased(),
        })
    }

    /// Close this session's slot of a graph that is about to be replaced or
    /// deleted; `Busy` (and the slot kept) while another command uses it.
    fn release_slot(
        &self,
        location: &GraphLocation,
    ) -> Result<(), ApiError> {
        let mut graphs = lock(&self.graphs);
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
    pub(crate) fn check_graph_ref(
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
    fn create_slot(
        &self,
        graph: &str,
        overwrite: bool,
    ) -> Result<Arc<GraphSlot>, ApiError> {
        self.create_slot_with(graph, overwrite, true)
    }

    /// [`Self::create_slot`]; with `save` false the file is written by the
    /// command's first save (atomic `create`).
    fn create_slot_with(
        &self,
        graph: &str,
        overwrite: bool,
        save: bool,
    ) -> Result<Arc<GraphSlot>, ApiError> {
        let location = self.store.resolve(graph)?;
        let path_lock = self.path_lock(&location);
        let _creating = lock(&path_lock);
        if self.open_slot(&location).is_some() {
            if !overwrite {
                return Err(ApiError::GraphExists {
                    graph: location.name,
                });
            }
            self.release_slot(&location)?;
        }
        let mut open = if save {
            self.store.create(graph, overwrite)?
        } else {
            self.store.create_unsaved(graph, overwrite)?
        };
        if save && self.leased() {
            open.release();
        }
        let slot = Arc::new(GraphSlot::new(open));
        if self.config.keep_open {
            lock(&self.graphs).insert(location.path, slot.clone());
        }
        Ok(slot)
    }

    /// Summary of a slot this command already holds.
    fn slot_summary(slot: &GraphSlot) -> GraphSummary {
        let meta = slot.meta();
        let guard = slot.graph.read();
        let view = View {
            name: &slot.location.name,
            graph: &guard,
            meta: &meta,
        };
        Self::live_summary(&view, slot)
    }

    fn with_view<T>(
        &self,
        graph: &str,
        f: impl FnOnce(&View<'_>, &GraphSlot) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let slot = self.slot(graph, OpenMode::Shared)?;
        let meta = slot.meta();
        let guard = slot.graph.read();
        let view = View {
            name: &slot.location.name,
            graph: &guard,
            meta: &meta,
        };
        f(&view, &slot)
    }

    fn live_summary(
        view: &View<'_>,
        slot: &GraphSlot,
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
            input_count: view.meta.inputs.len(),
            total_input_chars: view.meta.total_input_chars(),
            generation: view.graph.generation().base,
            created_at: view.meta.created_at.clone(),
            modified_at: view.meta.modified_at.clone(),
            file_size: fs::metadata(&slot.location.path).ok().map(|m| m.len()),
            open: true,
            dirty: slot.dirty.load(Ordering::SeqCst),
        }
    }

    fn summary(
        &self,
        graph: &str,
    ) -> Result<GraphSummary, ApiError> {
        let location = self.store.resolve(graph)?;
        match self.open_slot(&location) {
            Some(_) => self.with_view(graph, |view, slot| Ok(Self::live_summary(view, slot))),
            None => self.store.summary(graph),
        }
    }

    fn should_save(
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

    // ── commands ────────────────────────────────────────────────────

    fn run(
        &self,
        id: Option<u64>,
        command: Command,
        observed: Option<&EventSink>,
    ) -> Result<CommandResult, ApiError> {
        match command {
            Command::New { graph, overwrite } => {
                let slot = self.create_slot(&graph, overwrite)?;
                Ok(CommandResult::Graph(Self::slot_summary(&slot)))
            },
            Command::List => {
                let mut graphs = self.store.list()?;
                for summary in &mut graphs {
                    if let Ok(location) = self.store.resolve(&summary.name) {
                        if self.open_slot(&location).is_some() {
                            *summary = self.summary(&summary.name)?;
                        }
                    }
                }
                Ok(CommandResult::Graphs { graphs })
            },
            Command::Info { graph } => Ok(CommandResult::Graph(self.summary(&graph)?)),
            Command::Delete { graph } => {
                self.release_slot(&self.store.resolve(&graph)?)?;
                self.store.delete(&graph)?;
                Ok(CommandResult::Deleted {
                    graph: self.store.resolve(&graph)?.name,
                })
            },
            Command::Save { graph } => {
                let slot = self.slot(&graph, OpenMode::Exclusive)?;
                let mut open = self.writer(&slot)?;
                let report = open.save()?;
                slot.publish(&open);
                self.emit(Event::Saved {
                    graph: slot.location.name.clone(),
                    generation: report.generation,
                });
                Ok(CommandResult::Saved(report))
            },
            Command::Close { graph, save } => {
                let location = self.store.resolve(&graph)?;
                let slot = lock(&self.graphs).remove(&location.path);
                let mut saved = None;
                if let Some(slot) = slot {
                    let mut open = lock(&slot.open);
                    if save && open.is_dirty() {
                        saved = Some(self.save_open(&mut open)?);
                    }
                }
                Ok(CommandResult::Closed {
                    graph: location.name,
                    saved,
                })
            },
            Command::Read {
                graph,
                inputs,
                split,
                create,
                save,
                steps,
            } => {
                let items =
                    ops::read::resolve_inputs(inputs, split, self.config.allow_fs.as_deref())?;
                self.read(id, &graph, items, create, save, steps, observed)
                    .map(CommandResult::Read)
            },
            Command::Create {
                graph,
                inputs,
                split,
                overwrite,
            } => {
                let items =
                    ops::read::resolve_inputs(inputs, split, self.config.allow_fs.as_deref())?;
                let slot = self.create_slot_with(&graph, overwrite, false)?;
                // Not kept open: the read must reuse this slot and its lock.
                let created = (!self.config.keep_open).then_some(slot);
                self.read_into(
                    id,
                    &graph,
                    created,
                    items,
                    false,
                    SavePolicy::Now,
                    false,
                    observed,
                )
                    .map(CommandResult::Read)
            },
            Command::Search {
                graph,
                query,
                view: search_view,
                limits,
            } => self.with_view(&graph, |view, _| {
                ops::search::search(view, &query, search_view, &limits)
                    .map(CommandResult::Search)
            }),
            Command::Vertex {
                graph,
                vertex,
                limits,
            } => self.with_view(&graph, |view, _| {
                ops::info::vertex(view, &vertex, &limits).map(CommandResult::Vertex)
            }),
            Command::Inputs { graph, limits } => self.with_view(&graph, |view, _| {
                Ok(CommandResult::Inputs(ops::info::inputs(view, &limits)))
            }),
            Command::Validate { graph } => self.with_view(&graph, |view, _| {
                Ok(CommandResult::Validation(ops::info::validate(view)))
            }),
            Command::Render {
                graph,
                format,
                root,
                depth,
                gate,
                limits,
            } => self.with_view(&graph, |view, _| {
                ops::render::render(
                    view,
                    format,
                    root.as_ref(),
                    depth,
                    &gate,
                    &limits,
                    self.config.render_cap,
                )
                .map(CommandResult::Render)
            }),
            Command::Export {
                graph,
                format,
                gate,
            } => self.with_view(&graph, |view, _| {
                ops::export::export(view, format, &gate, self.config.render_cap)
                    .map(CommandResult::Export)
            }),
            Command::Import {
                graph,
                data,
                overwrite,
            } => {
                let location = self.store.resolve(&graph)?;
                let (meta, imported) = ops::export::import(&location.name, data)?;
                let slot = self.create_slot(&graph, overwrite)?;
                let mut open = self.writer(&slot)?;
                *slot.graph.write() = imported;
                open.meta.inputs = meta.inputs;
                open.mark_dirty();
                open.save()?;
                slot.publish(&open);
                drop(open);
                Ok(CommandResult::Graph(Self::slot_summary(&slot)))
            },
            #[cfg(feature = "logs")]
            command => self.run_log_command(command),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn read(
        &self,
        id: Option<u64>,
        graph: &str,
        items: Vec<Item>,
        create: bool,
        save: SavePolicy,
        steps: bool,
        observed: Option<&EventSink>,
    ) -> Result<ReadReport, ApiError> {
        self.read_into(id, graph, None, items, create, save, steps, observed)
    }

    /// [`Self::read`] into `slot` if given (a slot this command created),
    /// else into the session's slot of `graph`. Progress events go to the
    /// session's sink and to `observed`.
    #[allow(clippy::too_many_arguments)]
    fn read_into(
        &self,
        id: Option<u64>,
        graph: &str,
        slot: Option<Arc<GraphSlot>>,
        items: Vec<Item>,
        create: bool,
        save: SavePolicy,
        steps: bool,
        observed: Option<&EventSink>,
    ) -> Result<ReadReport, ApiError> {
        let progress = |event: Event| {
            if let Some(sink) = observed {
                sink(&event);
            }
            self.emit(event);
        };
        let emit: Option<&dyn Fn(Event)> = (self.events.is_some() || observed.is_some())
            .then_some(&progress as &dyn Fn(Event));
        let found = match slot {
            Some(slot) => Ok(slot),
            None => self.slot(graph, OpenMode::Exclusive),
        };
        let slot = match found {
            Err(ApiError::GraphNotFound { .. }) if create => self.create_slot(graph, false)?,
            result => result?,
        };
        let name = slot.location.name.clone();

        let mut open = self.writer(&slot)?;
        let before = slot.graph.read().vertex_count();
        let saving = emit.map(|_| ops::read::saving_event(&name, id, &items));
        let mut meta = open.meta.clone();
        let outcome = ops::read::read_items(&slot.graph, &mut meta, items, steps, &name, id, emit);
        open.meta = meta;
        let (after, generation) = {
            let graph = slot.graph.read();
            (graph.vertex_count(), graph.generation().base)
        };
        if !outcome.inputs.is_empty() {
            open.mark_dirty();
            slot.publish(&open);
            self.emit(Event::GraphChanged {
                graph: name.clone(),
                generation,
                vertex_count: after,
                new_inputs: outcome.inputs.iter().map(|input| input.id).collect(),
            });
        }
        let saved = if open.is_dirty() && self.should_save(save) {
            if let Some(saving) = saving {
                progress(saving);
            }
            let report = open.save()?;
            slot.publish(&open);
            self.emit(Event::Saved {
                graph: name.clone(),
                generation: report.generation,
            });
            Some(report)
        } else {
            None
        };
        Ok(ReadReport {
            graph: name,
            inputs: outcome.inputs,
            skipped: outcome.skipped,
            vertex_count_before: before,
            vertex_count_after: after,
            saved,
        })
    }

    #[cfg(feature = "logs")]
    fn run_log_command(
        &self,
        command: Command,
    ) -> Result<CommandResult, ApiError> {
        use crate::logs;
        let dir = |graph: &str| -> Result<PathBuf, ApiError> {
            Ok(self.store.resolve(graph)?.logs_dir())
        };
        Ok(match command {
            Command::ListLogs {
                graph,
                pattern,
                limit,
            } => CommandResult::LogList {
                logs: logs::list_logs(&dir(&graph)?, pattern.as_deref(), limit)?,
            },
            Command::GetLog {
                graph,
                filename,
                filter,
                limit,
                offset,
            } => {
                let (entries, total) =
                    logs::get_log(&dir(&graph)?, &filename, filter.as_deref(), limit, offset)?;
                CommandResult::LogEntries {
                    filename,
                    total,
                    offset,
                    limit,
                    returned: entries.len(),
                    entries,
                }
            },
            Command::QueryLog {
                graph,
                filename,
                query,
                limit,
            } => {
                let (entries, matches) = logs::query_log(&dir(&graph)?, &filename, &query, limit)?;
                CommandResult::LogQueryResult {
                    query,
                    matches,
                    entries,
                }
            },
            Command::AnalyzeLog { graph, filename } =>
                CommandResult::LogAnalysis(logs::analyze_log(&dir(&graph)?, &filename)?),
            Command::SearchLogs {
                graph,
                query,
                limit_per_file,
            } => {
                let (results, files_with_matches) =
                    logs::search_logs(&dir(&graph)?, &query, limit_per_file)?;
                CommandResult::LogSearchResult {
                    query,
                    files_with_matches,
                    results,
                }
            },
            Command::DeleteLog { graph, filename } => {
                logs::delete_log(&dir(&graph)?, &filename)?;
                CommandResult::LogDeleteResult(crate::types::logs::LogDeleteResult {
                    deleted_count: 1,
                    freed_bytes: 0,
                })
            },
            Command::DeleteLogs {
                graph,
                older_than_days,
            } => CommandResult::LogDeleteResult(logs::delete_logs(&dir(&graph)?, older_than_days)?),
            other => unreachable!("not a log command: {}", other.name()),
        })
    }
}

/// Executes requests in process or on a server. Implementations are
/// shared between threads and run requests concurrently.
pub trait Backend: Send + Sync {
    fn execute(
        &self,
        request: Request,
    ) -> Response;

    /// [`Self::execute`], sending the `ReadProgress` events of this request
    /// (and only those) to `on_event`. The default sends none.
    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        let _ = on_event;
        self.execute(request)
    }
}

impl Backend for Session {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        Session::execute(self, request)
    }

    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        Session::execute_observed(self, request, on_event)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use super::*;
    use crate::{
        error::ErrorKind,
        types::{
            Input,
            Split,
        },
    };

    fn session(keep_open: bool) -> (tempfile::TempDir, Session) {
        let dir = tempfile::tempdir().unwrap();
        let mut config = SessionConfig::new(dir.path());
        config.keep_open = keep_open;
        (dir, Session::new(config))
    }

    fn run(
        session: &Session,
        command: Command,
    ) -> Result<CommandResult, crate::ErrorResponse> {
        session.execute(Request::new(command)).into_result()
    }

    fn text(t: &str) -> Input {
        Input::Text {
            text: t.into(),
            label: None,
        }
    }

    fn read(
        graph: &str,
        inputs: Vec<Input>,
    ) -> Command {
        Command::Read {
            graph: graph.into(),
            inputs,
            split: Split::None,
            create: false,
            save: SavePolicy::Auto,
            steps: false,
        }
    }

    fn info(
        session: &Session,
        graph: &str,
    ) -> GraphSummary {
        match run(session, Command::Info { graph: graph.into() }).unwrap() {
            CommandResult::Graph(summary) => summary,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn one_shot_create_read_info() {
        let (_dir, session) = session(false);
        run(&session, Command::New { graph: "g".into(), overwrite: false }).unwrap();
        let report = match run(&session, read("g", vec![text("abcabca"), text("")])).unwrap() {
            CommandResult::Read(report) => report,
            other => panic!("{other:?}"),
        };
        assert_eq!(report.inputs.len(), 1);
        assert_eq!(report.inputs[0].token.label, "abcabca");
        assert_eq!(report.skipped, ["<text>"]);
        assert!(report.saved.is_some());
        let summary = info(&session, "g");
        assert_eq!((summary.input_count, summary.total_input_chars), (1, 7));
        assert_eq!(summary.vertex_count, report.vertex_count_after);
        assert!(!summary.open);
    }

    /// Responses decode from their JSON (clients of a server).
    #[test]
    fn responses_round_trip_through_json() {
        let (_dir, session) = session(false);
        run(&session, Command::Create { graph: "g".into(), inputs: vec![text("abcabca")], split: Split::None, overwrite: false }).unwrap();
        let response = session.execute(Request::new(Command::Info { graph: "g".into() }));
        assert!(response.is_ok());
        let json = serde_json::to_string(&response).unwrap();
        assert_eq!(serde_json::from_str::<Response>(&json).unwrap(), response);
    }

    #[test]
    fn errors_map_to_kinds() {
        let (_dir, session) = session(false);
        assert_eq!(run(&session, read("missing", vec![text("a")])).unwrap_err().kind, ErrorKind::NotFound);
        let mut create = read("missing", vec![text("ab")]);
        if let Command::Read { create, .. } = &mut create {
            *create = true;
        }
        run(&session, create).unwrap();
        let err = run(&session, Command::New { graph: "missing".into(), overwrite: false }).unwrap_err();
        assert_eq!(err.kind, ErrorKind::AlreadyExists);
        let err = run(&session, read("missing", vec![Input::File { path: "/etc/hostname".into() }])).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Forbidden);
    }

    #[test]
    fn kept_open_graphs_lock_other_sessions_and_save_on_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = SessionConfig::new(dir.path());
        config.keep_open = true;
        config.save = SaveMode::Manual;
        let mut server = Session::new(config);
        let events = Arc::new(StdMutex::new(Vec::new()));
        let sink = events.clone();
        server.set_event_sink(Arc::new(move |event: &Event| sink.lock().unwrap().push(event.clone())));
        run(&server, Command::New { graph: "g".into(), overwrite: false }).unwrap();
        run(&server, read("g", vec![text("abcabc")])).unwrap();
        assert!(info(&server, "g").dirty);

        let (_other_dir, _) = session(false);
        let client = Session::new(SessionConfig::new(dir.path()));
        let err = run(&client, read("g", vec![text("x")])).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Locked);

        server.shutdown().unwrap();
        assert_eq!(info(&client, "g").input_count, 1);
        let events = events.lock().unwrap();
        assert!(events.iter().any(|e| matches!(e, Event::GraphChanged { new_inputs, .. } if new_inputs == &[0])));
        assert!(events.iter().any(|e| matches!(e, Event::ReadProgress { chars: 6, total: 6, .. })));
        assert!(events.iter().any(|e| matches!(e, Event::Saved { .. })));
    }

    fn leased(dir: &std::path::Path) -> Session {
        let mut config = SessionConfig::new(dir);
        config.keep_open = true;
        config.lease = true;
        Session::new(config)
    }

    fn search_count(
        session: &Session,
        graph: &str,
        query: &str,
    ) -> Result<CommandResult, crate::ErrorResponse> {
        run(session, Command::Search { graph: graph.into(), query: query.into(), view: Default::default(), limits: Default::default() })
    }

    /// Several lease sessions (one MCP server per agent session) share a
    /// graph: none holds a lock between commands, queries see the other
    /// sessions' saves, and an exclusive holder blocks only writes.
    #[test]
    fn leased_sessions_share_graphs() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (leased(dir.path()), leased(dir.path()));
        run(&a, Command::Create { graph: "g".into(), inputs: vec![text("abcabc")], split: Split::None, overwrite: false }).unwrap();
        assert_eq!(info(&b, "g").input_count, 1);
        run(&b, read("g", vec![text("xyzxyz")])).unwrap();
        assert!(search_count(&a, "g", "xyz").is_ok());
        assert_eq!(info(&a, "g").input_count, 2);
        run(&a, read("g", vec![text("abxy")])).unwrap();
        assert_eq!(info(&b, "g").input_count, 3);

        let holder = Session::new(SessionConfig { keep_open: true, ..SessionConfig::new(dir.path()) });
        run(&holder, read("g", vec![text("qq")])).unwrap();
        assert_eq!(info(&a, "g").input_count, 4);
        assert!(search_count(&a, "g", "abc").is_ok());
        assert_eq!(run(&a, read("g", vec![text("zz")])).unwrap_err().kind, ErrorKind::Locked);
        drop(holder);
        run(&a, read("g", vec![text("zz")])).unwrap();
        assert_eq!(info(&b, "g").input_count, 5);

        run(&b, Command::Delete { graph: "g".into() }).unwrap();
        assert_eq!(run(&a, Command::Info { graph: "g".into() }).unwrap_err().kind, ErrorKind::NotFound);
        assert!(a.open_graphs().is_empty());
    }

    fn create_g(session: &Session) {
        run(session, Command::Create { graph: "g".into(), inputs: vec![text("abcabc")], split: Split::None, overwrite: false }).unwrap();
    }

    #[test]
    fn idle_graphs_are_evicted_and_reloaded() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = SessionConfig::new(dir.path());
        config.keep_open = true;
        config.lease = true;
        config.idle_evict = Some(Duration::from_millis(100));
        let session = Session::new(config);
        create_g(&session);
        assert_eq!(session.open_graphs(), ["g"]);
        assert!(session.evict_idle().is_empty());
        thread::sleep(Duration::from_millis(150));
        assert_eq!(session.evict_idle(), ["g"]);
        assert!(session.open_graphs().is_empty());
        search_count(&session, "g", "abc").unwrap();
        assert_eq!(session.open_graphs(), ["g"]);
        // A command start evicts too, and use keeps a graph.
        thread::sleep(Duration::from_millis(150));
        run(&session, Command::List).unwrap();
        assert!(session.open_graphs().is_empty());
        search_count(&session, "g", "abc").unwrap();
        thread::sleep(Duration::from_millis(60));
        search_count(&session, "g", "abc").unwrap();
        thread::sleep(Duration::from_millis(60));
        assert!(session.evict_idle().is_empty());
    }

    #[test]
    fn eviction_saves_dirty_graphs_and_skips_busy_or_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = SessionConfig::new(dir.path());
        config.keep_open = true;
        config.lease = true;
        config.save = SaveMode::Manual;
        config.idle_evict = Some(Duration::ZERO);
        let session = Session::new(config.clone());
        create_g(&session);
        run(&session, read("g", vec![text("xyzxyz")])).unwrap();
        let location = session.store().resolve("g").unwrap();
        let busy = session.open_slot(&location).unwrap();
        assert!(session.evict_idle().is_empty());
        drop(busy);
        assert_eq!(session.evict_idle(), ["g"]);
        assert_eq!(session.store().summary("g").unwrap().input_count, 2);

        config.idle_evict = None;
        let session = Session::new(config);
        search_count(&session, "g", "abc").unwrap();
        assert!(session.evict_idle().is_empty());
        assert_eq!(session.open_graphs(), ["g"]);
    }

    fn lock_file(
        session: &Session,
    ) -> std::fs::File {
        use fs2::FileExt;
        let location = session.store().resolve("g").unwrap();
        let file = std::fs::OpenOptions::new().create(true).write(true).open(location.lock_path()).unwrap();
        file.lock_exclusive().unwrap();
        file
    }

    #[test]
    fn lock_wait_reports_the_holder_and_succeeds_after_release() {
        let dir = tempfile::tempdir().unwrap();
        let creator = leased(dir.path());
        create_g(&creator);

        let mut config = SessionConfig::new(dir.path());
        config.keep_open = true;
        config.lease = true;
        config.lock_wait = Some(Duration::from_secs(10));
        let mut waiter = Session::new(config);
        let (events, sink) = recorder();
        waiter.set_event_sink(sink);
        info(&waiter, "g");

        let held = lock_file(&waiter);
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(400));
            fs2::FileExt::unlock(&held).unwrap();
        });
        run(&waiter, read("g", vec![text("xyzxyz")])).unwrap();
        release.join().unwrap();
        assert_eq!(info(&waiter, "g").input_count, 2);
        let events = events.lock().unwrap();
        let waits: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                Event::Wait { reason, holder, graph, .. } => Some((reason.clone(), holder.clone(), graph.clone())),
                _ => None,
            })
            .collect();
        assert!(!waits.is_empty());
        for (reason, holder, graph) in waits {
            assert_eq!(reason, crate::control::WaitReason::FileLock);
            assert_eq!(graph, "g");
            assert_eq!(holder.unwrap().pid, Some(std::process::id()));
        }
        assert!(events.iter().any(|e| matches!(e, Event::WaitEnd { .. })));
    }

    #[test]
    fn lock_wait_times_out_with_locked() {
        let dir = tempfile::tempdir().unwrap();
        let creator = leased(dir.path());
        create_g(&creator);
        let mut config = SessionConfig::new(dir.path());
        config.keep_open = true;
        config.lease = true;
        config.lock_wait = Some(Duration::from_millis(200));
        let waiter = Session::new(config);
        let _held = lock_file(&waiter);
        let start = Instant::now();
        let err = run(&waiter, read("g", vec![text("zz")])).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Locked);
        assert!(start.elapsed() >= Duration::from_millis(200));
    }

    type Recorded = Arc<StdMutex<Vec<Event>>>;

    fn recorder() -> (Recorded, EventSink) {
        let events: Recorded = Arc::default();
        let sink = events.clone();
        (events, Arc::new(move |event: &Event| sink.lock().unwrap().push(event.clone())))
    }

    fn is_saving(event: &Event) -> bool {
        matches!(event, Event::ReadProgress { phase: Some(crate::event::ReadPhase::Saving), .. })
    }

    #[test]
    fn observed_sinks_see_only_their_request() {
        let (_dir, mut session) = session(true);
        let (global, sink) = recorder();
        session.set_event_sink(sink);
        let (observed, sink) = recorder();
        let long = "abcdefghij".repeat(200);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut command = read("b", vec![text(&long)]);
                if let Command::Read { create, .. } = &mut command {
                    *create = true;
                }
                session.execute(Request::with_id(2, command)).into_result().unwrap();
            });
            let mut command = read("a", vec![text(&long), text("xyz")]);
            if let Command::Read { create, .. } = &mut command {
                *create = true;
            }
            session.execute_observed(Request::with_id(1, command), sink).into_result().unwrap();
        });
        let observed = observed.lock().unwrap();
        assert!(observed.len() >= 4, "{observed:?}");
        for event in observed.iter() {
            assert!(
                matches!(event, Event::ReadProgress { graph, request: Some(1), .. } if graph == "a"),
                "{event:?}"
            );
        }
        let global = global.lock().unwrap();
        assert!(global.iter().any(|e| matches!(e, Event::ReadProgress { request: Some(2), .. })));
        assert!(observed.iter().all(|e| global.contains(e)));
    }

    #[test]
    fn saving_is_announced_before_saved() {
        for (mode, saves) in [(SaveMode::OnWrite, true), (SaveMode::Manual, false)] {
            let dir = tempfile::tempdir().unwrap();
            let mut config = SessionConfig::new(dir.path());
            config.keep_open = true;
            config.save = mode;
            let mut session = Session::new(config);
            let (global, sink) = recorder();
            session.set_event_sink(sink);
            run(&session, Command::New { graph: "g".into(), overwrite: false }).unwrap();
            let (observed, sink) = recorder();
            session.execute_observed(Request::with_id(5, read("g", vec![text("abcab"), text("cd")])), sink).into_result().unwrap();
            let observed = observed.lock().unwrap();
            let global = global.lock().unwrap();
            let saving = global.iter().position(is_saving);
            let saved = global.iter().position(|e| matches!(e, Event::Saved { .. }));
            if saves {
                assert!(saving.unwrap() < saved.unwrap(), "{global:?}");
                assert_eq!(
                    observed.last(),
                    Some(&Event::ReadProgress {
                        graph: "g".into(),
                        request: Some(5),
                        input: 1,
                        chars: 2,
                        total: 2,
                        phase: Some(crate::event::ReadPhase::Saving),
                        label: Some("<text>".into()),
                        inputs: Some(2),
                        request_chars: Some(7),
                        request_total: Some(7),
                    })
                );
            } else {
                assert_eq!((saving, saved), (None, None), "{global:?}");
                assert!(!observed.iter().any(is_saving));
            }
        }
    }

    #[test]
    fn import_in_one_shot_mode() {
        let (_dir, session) = session(false);
        run(&session, Command::Create { graph: "a".into(), inputs: vec![text("abcabc")], split: Split::None, overwrite: false }).unwrap();
        let data = match run(&session, Command::Export { graph: "a".into(), format: crate::types::ExportFormat::Native, gate: Default::default() }).unwrap() {
            CommandResult::Export(export) => export.data,
            other => panic!("{other:?}"),
        };
        let imported = run(&session, Command::Import { graph: "b".into(), data: crate::types::ImportData::Native { base64: data }, overwrite: false }).unwrap();
        assert!(matches!(imported, CommandResult::Graph(summary) if summary.input_count == 1));
        assert_eq!(info(&session, "b").vertex_count, info(&session, "a").vertex_count);
    }

    #[test]
    fn busy_graphs_are_kept_open() {
        let (_dir, session) = session(true);
        let mut config = session.config().clone();
        config.save = SaveMode::Manual;
        let session = Session::new(config);
        run(&session, Command::New { graph: "g".into(), overwrite: false }).unwrap();
        run(&session, read("g", vec![text("abab")])).unwrap();
        let in_use = session.slot("g", OpenMode::Shared).unwrap();
        for command in [
            Command::Delete { graph: "g".into() },
            Command::New { graph: "g".into(), overwrite: true },
        ] {
            let err = run(&session, command).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Locked);
            assert!(err.message.contains("in use"), "{}", err.message);
        }
        drop(in_use);
        let summary = info(&session, "g");
        assert!(summary.open && summary.dirty && summary.input_count == 1);
        run(&session, Command::Delete { graph: "g".into() }).unwrap();
    }

    #[test]
    fn graph_paths_need_permission() {
        let (dir, session) = session(false);
        let outside = tempfile::tempdir().unwrap();
        let path = outside.path().join("x.ctx").display().to_string();
        let err = run(&session, Command::New { graph: path.clone(), overwrite: false }).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Forbidden);
        run(&session, Command::New { graph: "notes-ctx".into(), overwrite: false }).unwrap();

        let mut config = SessionConfig::new(dir.path());
        config.allow_fs = Some(dir.path().to_path_buf());
        let below = Session::new(config.clone());
        let inside = dir.path().join("sub.ctx").display().to_string();
        run(&below, Command::New { graph: inside, overwrite: false }).unwrap();
        assert_eq!(run(&below, Command::New { graph: path.clone(), overwrite: false }).unwrap_err().kind, ErrorKind::Forbidden);

        config.allow_graph_paths = true;
        run(&Session::new(config), Command::New { graph: path, overwrite: false }).unwrap();
    }

    #[test]
    fn deeply_nested_reads_do_not_overflow() {
        let (_dir, session) = session(false);
        // Every prefix of a run of one char is a vertex: nesting depth = length.
        let run_of_a = "a".repeat(300);
        let response = std::thread::Builder::new()
            .stack_size(64 << 10)
            .spawn(move || {
                run(&session, Command::Create { graph: "g".into(), inputs: vec![text(&run_of_a)], split: Split::None, overwrite: false })
            })
            .unwrap()
            .join()
            .unwrap();
        assert!(matches!(response, Ok(CommandResult::Read(report)) if report.inputs[0].chars == 300));
    }

    #[test]
    fn vertex_inputs_validate() {
        let (_dir, session) = session(false);
        run(&session, Command::Create { graph: "g".into(), inputs: vec![text("abcabca"), text("bcab")], split: Split::None, overwrite: false }).unwrap();
        match run(&session, Command::Vertex { graph: "g".into(), vertex: crate::types::VertexRef::Text("abca".into()), limits: Default::default() }).unwrap() {
            CommandResult::Vertex(vertex) => {
                assert_eq!(vertex.token.label, "abca");
                assert!(!vertex.is_atom && !vertex.parents.is_empty());
            },
            other => panic!("{other:?}"),
        }
        match run(&session, Command::Validate { graph: "g".into() }).unwrap() {
            CommandResult::Validation(report) => assert!(report.valid, "{report:?}"),
            other => panic!("{other:?}"),
        }
        match run(&session, Command::Inputs { graph: "g".into(), limits: Default::default() }).unwrap() {
            CommandResult::Inputs(list) => assert_eq!(list.items.iter().map(|i| i.width).collect::<Vec<_>>(), [7, 4]),
            other => panic!("{other:?}"),
        }
    }
}
