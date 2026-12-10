//! Files of a store daemon, derived from the store directory alone (plan
//! `20261201_PLAN_CONTEXT_DAEMON.md` §5.1), so the daemon and every client
//! compute the same paths without reading any state file:
//!
//! ```text
//! <store>/.daemon.lock        flock held by the daemon for its whole life
//! <store>/.daemon.start.lock  flock held while a client starts the daemon
//! <store>/.daemon.sock        its Unix socket
//! <store>/.daemon.log         its log
//! <store>/.daemon.trace/      maximal trace files (`<start>.jsonl`), `measurements.jsonl`
//! <store>/.daemon.telemetry.toml  optional telemetry configuration
//! ```
//!
//! When the store is not private (another user can write to it), all four
//! are instead `<hash>.lock`, `.start.lock`, `.sock`, `.log`, `.trace` and
//! `.telemetry.toml` in a
//! private directory outside the store ([`daemon_candidates_with`]).

mod identity;
#[cfg(test)]
mod tests;

pub use self::identity::BinaryIdentity;

use std::{
    io,
    path::{
        Path,
        PathBuf,
    },
};

use sha2::{
    Digest,
    Sha256,
};

use crate::{
    error::ApiError,
    util::unix::current_uid,
};

pub const LOCK_FILE: &str = ".daemon.lock";
pub const SOCKET_FILE: &str = ".daemon.sock";
pub const LOG_FILE: &str = ".daemon.log";
pub const START_LOCK_FILE: &str = ".daemon.start.lock";
pub const TRACE_DIR: &str = ".daemon.trace";
pub const MEASUREMENTS_FILE: &str = "measurements.jsonl";
pub const TELEMETRY_FILE: &str = ".daemon.telemetry.toml";

/// Size of `sun_path` on Linux; a socket path needs its bytes plus a NUL.
pub const SUN_PATH_LEN: usize = 108;

/// Exit code of `daemon run` when another daemon holds the store's lock
/// (`EX_TEMPFAIL`): the only failure a client retries.
pub const EXIT_ALREADY_RUNNING: i32 = 75;

/// Create the store directory and its missing parents, with mode 0700 on
/// Unix. The mode argument masks what a default ACL would inherit, so
/// the store is private whichever parent it is created in. An existing
/// directory is left as it is.
pub fn create_store(store: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(store)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(store)
    }
}

/// The files of one place where a store's daemon may live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonPaths {
    pub socket: PathBuf,
    /// The single-instance lock of the daemon.
    pub lock: PathBuf,
    /// The lock that serializes clients starting the daemon.
    pub start_lock: PathBuf,
    pub log: PathBuf,
    /// The directory of the process trace and the measurements.
    pub trace_dir: PathBuf,
    /// The measurement signal file.
    pub measurements_file: PathBuf,
    /// The optional telemetry configuration file.
    pub telemetry_file: PathBuf,
    /// The directory outside the store that holds some of these files.
    private_dir: Option<PathBuf>,
}

impl DaemonPaths {
    /// Where the daemon's telemetry goes (see `context_telemetry::load`).
    pub fn locations(&self) -> context_telemetry::Locations {
        context_telemetry::Locations::daemon(
            self.log.clone(),
            self.trace_dir.clone(),
            self.measurements_file.clone(),
            self.telemetry_file.clone(),
        )
    }
    /// Create the directory outside the store that holds these files (mode
    /// 0700) and refuse one that another user owns or can write to: nobody
    /// else can then replace a file in it, or plant a symlink for the
    /// daemon or a client to follow. The store itself is left alone.
    pub fn prepare(&self) -> io::Result<()> {
        match &self.private_dir {
            Some(dir) => {
                create_store(dir)?;
                check_private_dir(dir)
            },
            None => Ok(()),
        }
    }
}

/// Refuse `dir` unless this user owns it and nobody else can write to it.
pub fn check_private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(dir)?;
        if meta.uid() != current_uid() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("the daemon directory {} belongs to uid {}, not to this user", dir.display(), meta.uid()),
            ));
        }
        if meta.mode() & 0o022 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the daemon directory {} is writable by other users (mode {:o}); restrict it, e.g. `chmod go-w {}`",
                    dir.display(),
                    meta.mode() & 0o7777,
                    dir.display()
                ),
            ));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// The places a daemon of `store` (which must exist) may live, the one a
/// new daemon uses first (see [`daemon_candidates_with`]). `XDG_RUNTIME_DIR`
/// is read from the environment, the fallback base is `/tmp`.
pub fn daemon_candidates(store: &Path) -> Result<Vec<DaemonPaths>, ApiError> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    daemon_candidates_with(store, runtime.as_deref(), Path::new("/tmp"))
}

/// The place where a new daemon of `store` goes: the first of
/// [`daemon_candidates`].
pub fn daemon_paths(store: &Path) -> Result<DaemonPaths, ApiError> {
    daemon_candidates(store).map(|mut paths| paths.swap_remove(0))
}

/// Both places a daemon of `store` may live, with explicit `runtime` and
/// `tmp` (the base of the fallback directory), the primary first.
///
/// *In the store*: `.daemon.lock`, `.daemon.start.lock`, `.daemon.log` and
/// the socket `.daemon.sock` (if its path fits `sun_path`; else
/// `<runtime>/context-engine/<hash>.sock`). *Outside*:
/// `<tmp>/context-engine-<uid>/`, never chosen by the environment, with
/// `<hash>` (the first 16 hex digits of sha256(canonical store)) plus `.sock`, `.lock`,
/// `.start.lock` or `.log`. A store that only this user can change (see
/// [`is_private`]) keeps its files in the store and is the primary; any
/// other store moves everything to the directory outside, where no other
/// user can plant a symlink or replace a file. Clients and new daemons
/// look at both places, so a `chmod` of the store while a daemon runs does
/// not hide it, or let a second one start. A private store whose socket
/// path is too long and no runtime directory is an error with hints.
pub fn daemon_candidates_with(
    store: &Path,
    runtime: Option<&Path>,
    tmp: &Path,
) -> Result<Vec<DaemonPaths>, ApiError> {
    let store = store.canonicalize()?;
    let private = is_private(&store)?;
    let digest = Sha256::digest(store.as_os_str().as_encoded_bytes());
    let name: String = digest[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    // Never from the environment: clients with and without XDG_RUNTIME_DIR
    // must see the same locks, or two daemons could run for one store.
    let dir = tmp.join(format!("context-engine-{}", current_uid()));
    let outside = DaemonPaths {
        socket: dir.join(format!("{name}.sock")),
        lock: dir.join(format!("{name}.lock")),
        start_lock: dir.join(format!("{name}.start.lock")),
        log: dir.join(format!("{name}.log")),
        trace_dir: dir.join(format!("{name}.trace")),
        measurements_file: dir.join(format!("{name}.trace")).join(MEASUREMENTS_FILE),
        telemetry_file: dir.join(format!("{name}.telemetry.toml")),
        private_dir: Some(dir.clone()),
    };
    let socket = store.join(SOCKET_FILE);
    let fits = socket.as_os_str().len() < SUN_PATH_LEN;
    // The socket of a store whose path is too long; its lock and log stay
    // in the store, so the environment only decides where it is found.
    let long_dir = runtime.map_or_else(|| dir.clone(), |runtime| runtime.join("context-engine"));
    let inside = DaemonPaths {
        socket: if fits { socket.clone() } else { long_dir.join(format!("{name}.sock")) },
        lock: store.join(LOCK_FILE),
        start_lock: store.join(START_LOCK_FILE),
        log: store.join(LOG_FILE),
        trace_dir: store.join(TRACE_DIR),
        measurements_file: store.join(TRACE_DIR).join(MEASUREMENTS_FILE),
        telemetry_file: store.join(TELEMETRY_FILE),
        private_dir: (!fits).then_some(long_dir),
    };
    if private && !fits && runtime.is_none() {
        return Err(ApiError::DaemonUnavailable {
            store: store.display().to_string(),
            reason: format!(
                "the socket path {} is longer than {} bytes and $XDG_RUNTIME_DIR is not set",
                socket.display(),
                SUN_PATH_LEN - 1
            ),
            hints: vec![
                "set XDG_RUNTIME_DIR to a private directory (mode 0700), such as /run/user/$(id -u)".into(),
                "or use a store directory with a shorter path".into(),
                "check the daemon with `context-cli daemon status`".into(),
            ],
        });
    }
    Ok(if private { vec![inside, outside] } else { vec![outside, inside] })
}

/// The daemon socket of `store` (which must exist): that of the first of
/// [`daemon_candidates`].
pub fn socket_path(store: &Path) -> Result<PathBuf, ApiError> {
    daemon_paths(store).map(|paths| paths.socket)
}

/// Every socket path a daemon of `store` may use, the one a new daemon
/// binds first (see [`daemon_candidates_with`]).
pub fn socket_candidates(store: &Path) -> Result<Vec<PathBuf>, ApiError> {
    daemon_candidates(store).map(sockets)
}

/// [`socket_path`] with an explicit runtime directory, and `/tmp` as the
/// fallback base (see [`socket_path_with`]).
pub fn socket_path_in(
    store: &Path,
    runtime: Option<&Path>,
) -> Result<PathBuf, ApiError> {
    socket_path_with(store, runtime, Path::new("/tmp"))
}

/// [`socket_path`] with an explicit `runtime` and base `tmp` of the
/// fallback directory (see [`daemon_candidates_with`]). The daemon creates
/// the directory outside the store with mode 0700 and refuses one that
/// another user owns or can write to.
pub fn socket_path_with(
    store: &Path,
    runtime: Option<&Path>,
    tmp: &Path,
) -> Result<PathBuf, ApiError> {
    daemon_candidates_with(store, runtime, tmp).map(|mut paths| paths.swap_remove(0).socket)
}

/// The log of `candidates` that was written last, if any exists: where the
/// daemon that runs (or ran last) logs.
pub fn newest_log(candidates: Vec<DaemonPaths>) -> Option<PathBuf> {
    candidates
        .into_iter()
        .filter_map(|paths| {
            let modified = std::fs::metadata(&paths.log).and_then(|meta| meta.modified()).ok()?;
            Some((modified, paths.log))
        })
        .max()
        .map(|(_, log)| log)
}

/// The distinct sockets of `candidates`, in order.
pub fn sockets(candidates: Vec<DaemonPaths>) -> Vec<PathBuf> {
    let mut sockets: Vec<PathBuf> = Vec::new();
    for paths in candidates {
        if !sockets.contains(&paths.socket) {
            sockets.push(paths.socket);
        }
    }
    sockets
}

/// Whether only this user can change `store`: it owns it and neither group
/// nor others can write to it.
fn is_private(store: &Path) -> Result<bool, ApiError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(store)?;
        Ok(meta.uid() == current_uid() && meta.mode() & 0o022 == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = store;
        Ok(true)
    }
}
