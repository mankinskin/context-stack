//! [`GraphStore`]: the graphs of one store directory.

use std::{
    fs::{
        self,
        File,
        OpenOptions,
    },
    path::{
        Path,
        PathBuf,
    },
    time::{
        Duration,
        Instant,
    },
};

use context_trace::positioned::{
    PositionedGraph,
    PositionedGraphRef,
};
use fs2::FileExt;

use super::{
    EXTENSION,
    GraphLocation,
    FileStamp,
    OpenGraph,
    OpenMode,
    file::{
        self,
        GraphMeta,
    },
    is_path_ref,
    lock_holder,
    summary,
};
use context_api::{
    control::{
        WaitHolder,
        WaitReason,
    },
    error::ApiError,
    event::{
        Event,
        EventSink,
    },
    types::GraphSummary,
};

/// The graphs of one store directory.
#[derive(Clone)]
pub struct GraphStore {
    dir: PathBuf,
    lock_wait: Option<Duration>,
    wait_sink: Option<EventSink>,
}

impl std::fmt::Debug for GraphStore {
    fn fmt(
        &self,
        f: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        f.debug_struct("GraphStore")
            .field("dir", &self.dir)
            .field("lock_wait", &self.lock_wait)
            .finish_non_exhaustive()
    }
}

/// How often a waiting lock request tries again.
const LOCK_POLL: Duration = Duration::from_millis(50);

impl GraphStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            lock_wait: None,
            wait_sink: None,
        }
    }

    /// Poll a file lock held by another process for up to `wait` instead of
    /// failing with `Locked` at once (`--wait`); `None` fails at once.
    pub fn with_lock_wait(
        mut self,
        wait: Option<Duration>,
    ) -> Self {
        self.lock_wait = wait;
        self
    }

    /// Receive a `Wait` event (naming the holder pid) when a lock wait
    /// begins and when the holder changes, and a `WaitEnd` when it ends.
    pub fn set_wait_sink(
        &mut self,
        sink: EventSink,
    ) {
        self.wait_sink = Some(sink);
    }

    /// Run `attempt` (a non-blocking lock try) until it succeeds; with a
    /// lock wait configured, keep polling until the deadline, reporting the
    /// holder. Fails with `Locked` otherwise.
    pub(super) fn lock_polling(
        &self,
        location: &GraphLocation,
        mut attempt: impl FnMut() -> bool,
    ) -> Result<(), ApiError> {
        if attempt() {
            return Ok(());
        }
        let Some(wait) = self.lock_wait else {
            return Err(self.locked(location));
        };
        let deadline = Instant::now() + wait;
        let since = context_api::util::time::unix_ms();
        let mut reported = None;
        let granted = loop {
            let pid = lock_holder(&location.lock_path());
            // No holder listed: it may have released since the failed
            // attempt, so try again before reporting an unknown holder.
            if pid.is_none() && attempt() {
                break true;
            }
            if reported != Some(pid) {
                reported = Some(pid);
                self.report(Event::Wait {
                    request_id: None,
                    graph: location.name.clone(),
                    reason: WaitReason::FileLock,
                    holder: Some(WaitHolder { pid, ..WaitHolder::default() }),
                    position: 0,
                    eta_ms: None,
                    since,
                });
            }
            let now = Instant::now();
            if now >= deadline {
                break false;
            }
            std::thread::sleep(LOCK_POLL.min(deadline - now));
            if attempt() {
                break true;
            }
        };
        self.report(Event::WaitEnd {
            request_id: None,
            graph: location.name.clone(),
        });
        if granted { Ok(()) } else { Err(self.locked(location)) }
    }

    fn report(
        &self,
        event: Event,
    ) {
        if let Some(sink) = &self.wait_sink {
            sink(&event);
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Resolve a name (`[A-Za-z0-9._-]+`, not starting with `.`) to
    /// `<store>/<name>.ctx`, or a path ending in `.ctx` to itself.
    pub fn resolve(
        &self,
        graph: &str,
    ) -> Result<GraphLocation, ApiError> {
        let as_path = Path::new(graph);
        if is_path_ref(graph) {
            let name = as_path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .filter(|stem| !stem.is_empty())
                .ok_or_else(|| ApiError::InvalidInput(format!("invalid graph path '{graph}'")))?;
            return Ok(GraphLocation {
                name,
                path: as_path.to_path_buf(),
            });
        }
        let valid = !graph.is_empty()
            && !graph.starts_with('.')
            && graph
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !valid {
            return Err(ApiError::InvalidInput(format!(
                "invalid graph name '{graph}': use letters, digits, '.', '_', '-' or a path ending in .{EXTENSION}"
            )));
        }
        Ok(GraphLocation {
            name: graph.to_string(),
            path: self.dir.join(format!("{graph}.{EXTENSION}")),
        })
    }

    /// Fail with `LegacyWorkspace` for a row-model workspace directory.
    fn check_legacy(
        &self,
        graph: &str,
    ) -> Result<(), ApiError> {
        if self.dir.join(graph).join("metadata.json").is_file() {
            return Err(ApiError::LegacyWorkspace {
                graph: graph.to_string(),
            });
        }
        Ok(())
    }

    pub fn exists(
        &self,
        location: &GraphLocation,
    ) -> bool {
        location.path.is_file()
    }

    pub(super) fn lock(
        &self,
        location: &GraphLocation,
        mode: OpenMode,
    ) -> Result<File, ApiError> {
        if let Some(parent) = location.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            context_api::daemon::create_store(parent)?;
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(location.lock_path())?;
        self.lock_polling(location, || {
            match mode {
                OpenMode::Shared => FileExt::try_lock_shared(&lock),
                OpenMode::Exclusive => FileExt::try_lock_exclusive(&lock),
            }
            .is_ok()
        })?;
        Ok(lock)
    }

    fn locked(
        &self,
        location: &GraphLocation,
    ) -> ApiError {
        ApiError::Locked {
            graph: location.name.clone(),
            pid: lock_holder(&location.lock_path()),
            eta_ms: None,
        }
    }

    /// Create an empty graph, saved immediately, open exclusively.
    pub fn create(
        &self,
        graph: &str,
        overwrite: bool,
    ) -> Result<OpenGraph, ApiError> {
        let mut open = self.create_unsaved(graph, overwrite)?;
        open.save()?;
        Ok(open)
    }

    /// Create an empty graph open exclusively, without writing the file:
    /// the first save creates it (or replaces an overwritten graph), so an
    /// interrupted creation leaves the store unchanged.
    pub fn create_unsaved(
        &self,
        graph: &str,
        overwrite: bool,
    ) -> Result<OpenGraph, ApiError> {
        let location = self.resolve(graph)?;
        self.check_legacy(graph)?;
        let lock = self.lock(&location, OpenMode::Exclusive)?;
        if self.exists(&location) && !overwrite {
            return Err(ApiError::GraphExists {
                graph: location.name,
            });
        }
        Ok(OpenGraph {
            meta: GraphMeta::new(&location.name),
            stamp: FileStamp::of(&location.path),
            location,
            graph: PositionedGraphRef::new(PositionedGraph::default()),
            mode: OpenMode::Exclusive,
            lock: Some(lock),
            dirty: true,
        })
    }

    pub fn open(
        &self,
        graph: &str,
        mode: OpenMode,
    ) -> Result<OpenGraph, ApiError> {
        let location = self.resolve(graph)?;
        self.check_legacy(graph)?;
        if !self.exists(&location) {
            return Err(ApiError::GraphNotFound {
                graph: location.name,
            });
        }
        let lock = self.lock(&location, mode)?;
        let stamp = FileStamp::of(&location.path);
        let (meta, graph) = file::read(&location.name, &location.path)?;
        Ok(OpenGraph {
            location,
            meta,
            graph: PositionedGraphRef::new(graph),
            mode,
            lock: Some(lock),
            stamp,
            dirty: false,
        })
    }

    /// Load a graph without locking it (see [`OpenGraph::release`]): saves
    /// replace the file atomically, so the read sees one complete version
    /// even while another process holds the graph.
    pub fn load(
        &self,
        graph: &str,
    ) -> Result<OpenGraph, ApiError> {
        let location = self.resolve(graph)?;
        self.check_legacy(graph)?;
        let stamp = FileStamp::of(&location.path).ok_or_else(|| ApiError::GraphNotFound {
            graph: location.name.clone(),
        })?;
        let (meta, graph) = file::read(&location.name, &location.path)?;
        Ok(OpenGraph {
            location,
            meta,
            graph: PositionedGraphRef::new(graph),
            mode: OpenMode::Shared,
            lock: None,
            stamp: Some(stamp),
            dirty: false,
        })
    }

    /// Summary from the file's metadata, without decoding the graph.
    pub fn summary(
        &self,
        graph: &str,
    ) -> Result<GraphSummary, ApiError> {
        let location = self.resolve(graph)?;
        self.check_legacy(graph)?;
        if !self.exists(&location) {
            return Err(ApiError::GraphNotFound {
                graph: location.name,
            });
        }
        let meta = file::read_meta(&location.path)?;
        let file_size = fs::metadata(&location.path).ok().map(|m| m.len());
        Ok(summary(&location, &meta, file_size, false, false))
    }

    /// Graphs in the store directory, by name. Unreadable files are skipped.
    pub fn list(&self) -> Result<Vec<GraphSummary>, ApiError> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Ok(Vec::new());
        };
        let mut graphs = Vec::new();
        for entry in entries {
            let path = entry?.path();
            let is_graph = path.is_file()
                && path.extension().is_some_and(|ext| ext == EXTENSION);
            let name = path.file_stem().map(|s| s.to_string_lossy().into_owned());
            if let (true, Some(name)) = (is_graph, name) {
                if let Ok(summary) = self.summary(&name) {
                    graphs.push(summary);
                }
            }
        }
        graphs.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(graphs)
    }

    /// Delete a graph file and its lock, server and log files. Fails while
    /// another process holds the graph.
    pub fn delete(
        &self,
        graph: &str,
    ) -> Result<(), ApiError> {
        let location = self.resolve(graph)?;
        self.check_legacy(graph)?;
        if !self.exists(&location) {
            return Err(ApiError::GraphNotFound {
                graph: location.name,
            });
        }
        let lock = self.lock(&location, OpenMode::Exclusive)?;
        fs::remove_file(&location.path)?;
        let _ = fs::remove_dir_all(location.logs_dir());
        let _ = fs::remove_file(location.lock_path());
        drop(lock);
        Ok(())
    }
}
