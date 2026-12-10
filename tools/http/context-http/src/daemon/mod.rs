//! The store daemon (plan `20261201_PLAN_CONTEXT_DAEMON.md` §5.1–§5.3):
//! one process per store directory, serving the routes of
//! [`crate::daemon_router`] on the store's Unix socket with the admin scope.
//!
//! - **Single instance:** an exclusive flock on `<store>/.daemon.lock` (or
//!   the lock outside a store that others can write to) for the whole life
//!   of the daemon; it refuses to start while the other place's lock is
//!   held. Holding it, a leftover socket is stale
//!   and is removed before binding.
//! - **Socket:** [`context_api::daemon::daemon_candidates_with`]: in the
//!   store, under the runtime directory when the store path is long, or in
//!   `/tmp/context-engine-<uid>/` (with the lock and the log) when others
//!   can write to the store; created with mode 0600 under umask 0077, in a
//!   directory that only the daemon's user can write to; connections from
//!   other uids are dropped on accept.
//! - **No file access:** the session has no `allow_fs` and refuses graph
//!   references by path; clients read files and send text.
//! - **Timers:** [`context_daemon::Host::reap`] ends idle tenants and
//!   leases and unloads idle graphs; without loaded graphs and running
//!   requests for `idle_exit`, the daemon exits, unless a public listener
//!   is open (`listen`, `serve`). `shutdown` stops it the same way.
//! - **Public listeners:** `listen` opens TCP listeners with the client
//!   scope and per-client tokens, `unlisten` closes them (see
//!   [`crate::AppState`]).
//! - **Exit:** one sequence: the host stops admitting requests (new ones
//!   get `DaemonUnavailable`), requests admitted before finish and
//!   WebSocket requests send their replies, the WebSockets close, dirty
//!   graphs are saved and unloaded, then the socket is removed and the lock
//!   released. If a graph fails to save, it stays loaded; the idle exit and
//!   an unforced `shutdown` then keep the daemon running (admitting again,
//!   the error in `status`) and retry later, while a forced shutdown exits
//!   and logs the graphs it could not save.
//! - **Log:** `<store>/.daemon.log` or the log outside the store (mode 0600) records requests by kind,
//!   graph, size and tenant public id, never input text, headers or
//!   secrets.

mod bind;
mod config;
mod run;

use std::{
    fs::File,
    path::PathBuf,
};

use self::bind::PeerChecked;
pub use self::{
    bind::{
        daemon_locations,
        daemon_running,
        open_log,
        open_log_with,
    },
    config::{
        DaemonArgs,
        DaemonConfig,
        DEFAULT_MAX_TENANTS_PER_TOKEN,
    },
    run::run_daemon,
};
use crate::state::AppState;

/// A store daemon holding its lock and socket, not yet serving.
pub struct Daemon {
    state: AppState,
    listener: PeerChecked,
    socket: PathBuf,
    lock: File,
}
