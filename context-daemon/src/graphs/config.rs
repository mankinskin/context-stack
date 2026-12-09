//! When and how a [`Graphs`] saves.

use std::{
    path::PathBuf,
    time::Duration,
};

/// When `SavePolicy::Auto` saves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SaveMode {
    /// Save after every mutating command (one-shot CLI, default server).
    #[default]
    OnWrite,
    /// Save only on `save`, `close` and [`Graphs::shutdown`].
    Manual,
}

#[derive(Debug, Clone)]
pub struct GraphsConfig {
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
    /// [`Graphs::evict_idle`]. `None` keeps graphs for the life of the
    /// session.
    pub idle_evict: Option<Duration>,
    /// Wait up to this long for a file lock held by another process,
    /// reporting the holder pid in a `Wait` event, instead of failing with
    /// `Locked` at once (`--wait`).
    pub lock_wait: Option<Duration>,
    /// Graph references that are paths are allowed below this directory (see
    /// `allow_graph_paths`). Inputs are never read from files by the daemon:
    /// `read` and `create` take texts, and clients resolve files
    /// (`context_api::input::resolve_files`).
    pub allow_fs: Option<PathBuf>,
    /// Hard vertex cap of render/export that `Gate::force` cannot lift.
    pub render_cap: Option<usize>,
    /// Accept graph references that are paths (`*.ctx`) anywhere. When false,
    /// paths are accepted only below `allow_fs`; names always work.
    pub allow_graph_paths: bool,
}

impl GraphsConfig {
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
