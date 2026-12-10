//! The in-process executor shared by every transport.

mod config;
mod exec;
mod lifecycle;
mod read;
mod run;
mod loaded;
mod pending;
#[cfg(test)]
mod tests;

pub use self::pending::{
    PendingInputs,
    PendingSource,
};
pub use self::config::{
    SaveMode,
    GraphsConfig,
};

use std::{
    collections::HashMap,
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
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
    time::{
        Duration,
        Instant,
    },
};

use context_trace::positioned::PositionedGraphRef;

use context_api::{
    event::{
        Event,
        EventSink,
    },
    util::sync::lock,
};

use crate::store::{
    GraphLocation,
    GraphStore,
    OpenGraph,
    file::GraphMeta,
};

/// An open graph shared by concurrent commands.
///
/// Mutations hold `open` (the writer slot) for their whole duration;
/// queries never take it and may run during a read. The reader's stage is
/// private until a sequence ends, so each query sees a consistent committed
/// graph.
struct LoadedGraph {
    location: GraphLocation,
    graph: PositionedGraphRef,
    meta: RwLock<Arc<GraphMeta>>,
    dirty: AtomicBool,
    open: Mutex<OpenGraph>,
    /// When a command last started or ended on this graph.
    used: Mutex<Instant>,
}

impl LoadedGraph {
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

/// The writer slot of a graph, exclusively locked for one mutating command.
/// In lease mode the file lock is released when the command ends.
struct WriteAccess<'a> {
    open: MutexGuard<'a, OpenGraph>,
    lease: bool,
}

impl Deref for WriteAccess<'_> {
    type Target = OpenGraph;

    fn deref(&self) -> &OpenGraph {
        &self.open
    }
}

impl DerefMut for WriteAccess<'_> {
    fn deref_mut(&mut self) -> &mut OpenGraph {
        &mut self.open
    }
}

impl Drop for WriteAccess<'_> {
    fn drop(&mut self) {
        if self.lease {
            self.open.release();
        }
    }
}

/// The state of a [`Graphs`] handle.
pub struct Shared {
    config: GraphsConfig,
    store: GraphStore,
    events: Option<EventSink>,
    loaded: Mutex<HashMap<PathBuf, Arc<LoadedGraph>>>,
    /// One lock per graph path, held while the graph is loaded or created,
    /// so `loaded` is not held during a load (other graphs stay usable).
    loading: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
    /// `config.save`, changeable while the session runs.
    save_on_write: AtomicBool,
    /// The longest graph load since [`Graphs::take_load_time`].
    load_time: Mutex<Option<(String, Duration)>>,
}

/// Executes [`Request`]s against the graphs of one store.
///
/// `execute` takes `&self`, so a server can run queries concurrently. A
/// handle is cheap to clone; the command thread of a request owns one.
#[derive(Clone)]
pub struct Graphs(Arc<Shared>);

impl Deref for Graphs {
    type Target = Shared;

    fn deref(&self) -> &Shared {
        &self.0
    }
}

impl Graphs {
    pub fn new(config: GraphsConfig) -> Self {
        // The test dispatcher is installed before any thread reads, so callsite
        // interest is never cached against a missing subscriber.
        #[cfg(test)]
        context_telemetry::test::init();
        Self(Arc::new(Shared {
            store: GraphStore::new(config.store_dir.clone()).with_lock_wait(config.lock_wait),
            events: None,
            loaded: Mutex::new(HashMap::new()),
            loading: Mutex::new(HashMap::new()),
            save_on_write: AtomicBool::new(config.save == SaveMode::OnWrite),
            load_time: Mutex::new(None),
            config,
        }))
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

    /// Whether `SavePolicy::Auto` saves now (`config.save` unless changed).
    pub fn saves_on_write(&self) -> bool {
        self.save_on_write.load(Ordering::SeqCst)
    }

    pub fn config(&self) -> &GraphsConfig {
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
        let shared = Arc::get_mut(&mut self.0).expect("the event sink is set before the handle is shared");
        shared.store.set_wait_sink(sink.clone());
        shared.events = Some(sink);
    }

    fn emit(
        &self,
        event: Event,
    ) {
        if let Some(sink) = &self.events {
            sink(&event);
        }
    }
}
