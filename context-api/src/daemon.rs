//! Files of a store daemon, derived from the store directory alone (plan
//! `20261201_PLAN_CONTEXT_DAEMON.md` §5.1), so the daemon and every client
//! compute the same paths without reading any state file:
//!
//! ```text
//! <store>/.daemon.lock        flock held by the daemon for its whole life
//! <store>/.daemon.start.lock  flock held while a client starts the daemon
//! <store>/.daemon.sock        its Unix socket
//! <store>/.daemon.log         its log
//! ```
//!
//! When the store is not private (another user can write to it), all four
//! are instead `<hash>.lock`, `.start.lock`, `.sock` and `.log` in a
//! private directory outside the store ([`daemon_candidates_with`]).

use std::{
    io,
    path::{
        Path,
        PathBuf,
    },
    time::SystemTime,
};

use sha2::{
    Digest,
    Sha256,
};

use crate::error::ApiError;

pub const LOCK_FILE: &str = ".daemon.lock";
pub const SOCKET_FILE: &str = ".daemon.sock";
pub const LOG_FILE: &str = ".daemon.log";
pub const START_LOCK_FILE: &str = ".daemon.start.lock";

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

/// The executable of a running daemon as it was when the daemon started:
/// path, device, inode, size and modification time. `cargo install`
/// replaces the file (a new inode), which [`Self::replaced`] detects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryIdentity {
    path: PathBuf,
    id: FileId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileId {
    dev: u64,
    ino: u64,
    len: u64,
    modified: Option<SystemTime>,
}

impl FileId {
    fn of(path: &Path) -> io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let (dev, ino) = (0, 0);
        Ok(Self {
            dev,
            ino,
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

impl BinaryIdentity {
    /// Record the file at `path`.
    pub fn of(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let id = FileId::of(&path)?;
        Ok(Self {
            path,
            id,
        })
    }

    /// Record the running executable.
    pub fn current() -> io::Result<Self> {
        Self::of(std::env::current_exe()?)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the file at the recorded path is gone or differs from the
    /// recorded one (one `stat`).
    pub fn replaced(&self) -> bool {
        FileId::of(&self.path).map_or(true, |now| now != self.id)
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
    /// The directory outside the store that holds some of these files.
    private_dir: Option<PathBuf>,
}

impl DaemonPaths {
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
                "or run without a daemon: --daemon off".into(),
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

/// The uid of this process.
#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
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

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{
        MetadataExt,
        PermissionsExt,
    };

    use super::*;

    fn chmod(
        path: &Path,
        mode: u32,
    ) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn store_with_mode(mode: u32) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        chmod(dir.path(), mode);
        dir
    }

    #[test]
    fn long_store_paths_use_the_runtime_dir() {
        let dir = store_with_mode(0o700);
        let short = socket_path_in(dir.path(), None).unwrap();
        assert_eq!(short, dir.path().canonicalize().unwrap().join(SOCKET_FILE));

        let long = dir.path().join("s".repeat(SUN_PATH_LEN));
        std::fs::create_dir(&long).unwrap();
        chmod(&long, 0o700);
        let err = socket_path_in(&long, None).unwrap_err();
        assert!(matches!(err, ApiError::DaemonUnavailable { .. }), "{err}");
        let runtime = Path::new("/run/user/1000");
        let socket = socket_path_in(&long, Some(runtime)).unwrap();
        assert_eq!(socket.parent().unwrap(), runtime.join("context-engine"));
        let name = socket.file_name().unwrap().to_str().unwrap();
        assert_eq!(name.len(), 16 + ".sock".len());
        assert_eq!(socket, socket_path_in(&long, Some(runtime)).unwrap());
    }

    #[test]
    fn a_store_that_others_can_write_to_uses_the_private_tmp_dir() {
        let runtime = Path::new("/run/user/1000");
        let tmp = Path::new("/nonexistent-tmp");
        let fallback = tmp.join(format!("context-engine-{}", current_uid()));
        let private = store_with_mode(0o700);
        let inside = private.path().canonicalize().unwrap().join(SOCKET_FILE);
        let outside = socket_path_with(private.path(), Some(runtime), tmp).unwrap();
        assert_eq!(outside, inside, "a private store keeps its socket");

        for mode in [0o770, 0o707, 0o777] {
            let shared = store_with_mode(mode);
            let socket = socket_path_with(shared.path(), Some(runtime), tmp).unwrap();
            assert_eq!(socket.parent().unwrap(), fallback, "mode {mode:o}");
            let all = sockets(daemon_candidates_with(shared.path(), Some(runtime), tmp).unwrap());
            assert_eq!(
                all,
                [socket, shared.path().canonicalize().unwrap().join(SOCKET_FILE)],
                "the client also looks in the store"
            );
        }
        let all = sockets(daemon_candidates_with(private.path(), Some(runtime), tmp).unwrap());
        assert_eq!(all[0], inside);
        assert_eq!(all.len(), 2, "{all:?}");
    }

    #[test]
    fn without_a_runtime_dir_a_shared_store_uses_the_private_tmp_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = store_with_mode(0o777);
        let socket = socket_path_with(shared.path(), None, tmp.path()).unwrap();
        let dir = socket.parent().unwrap();
        assert_eq!(dir, tmp.path().join(format!("context-engine-{}", current_uid())));
        assert!(socket.as_os_str().len() < SUN_PATH_LEN, "{}", socket.display());

        // A long path that is not private still gets a socket; a private one
        // without a runtime dir does not.
        let long = shared.path().join("s".repeat(SUN_PATH_LEN));
        std::fs::create_dir(&long).unwrap();
        chmod(&long, 0o777);
        assert!(socket_path_with(&long, None, tmp.path()).unwrap().starts_with(dir));
        chmod(&long, 0o700);
        chmod(shared.path(), 0o700);
        assert!(socket_path_with(&long, None, tmp.path()).is_err());
    }

    #[test]
    fn a_store_that_others_can_write_to_keeps_no_daemon_file() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path().join("run");
        let outside = tmp.path().join(format!("context-engine-{}", current_uid()));

        let shared = store_with_mode(0o777);
        let store = shared.path().canonicalize().unwrap();
        let all = daemon_candidates_with(&store, Some(&runtime), tmp.path()).unwrap();
        let name = all[0].socket.file_stem().unwrap().to_str().unwrap().to_string();
        assert_eq!(name.len(), 16);
        assert_eq!(all[0].socket, outside.join(format!("{name}.sock")));
        assert_eq!(all[0].lock, outside.join(format!("{name}.lock")));
        assert_eq!(all[0].start_lock, outside.join(format!("{name}.start.lock")));
        assert_eq!(all[0].log, outside.join(format!("{name}.log")));
        assert_eq!(all[1].lock, store.join(LOCK_FILE));
        assert_eq!(all[1].start_lock, store.join(START_LOCK_FILE));
        assert_eq!(all[1].log, store.join(LOG_FILE));
        all[0].prepare().unwrap();
        assert_eq!(std::fs::metadata(&outside).unwrap().mode() & 0o777, 0o700);

        // A private store keeps everything in itself, and still knows the
        // place outside.
        chmod(&store, 0o700);
        let all = daemon_candidates_with(&store, Some(&runtime), tmp.path()).unwrap();
        assert_eq!(all[0].lock, store.join(LOCK_FILE));
        assert_eq!(all[0].log, store.join(LOG_FILE));
        assert_eq!(all[1].lock, outside.join(format!("{name}.lock")));
    }

    /// A client with `XDG_RUNTIME_DIR` and one without (cron, ssh,
    /// `docker exec`) must see the same locks.
    #[test]
    fn the_runtime_dir_does_not_move_the_locks_of_a_shared_store() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path().join("run");
        let shared = store_with_mode(0o777);
        let with = daemon_candidates_with(shared.path(), Some(&runtime), tmp.path()).unwrap();
        let without = daemon_candidates_with(shared.path(), None, tmp.path()).unwrap();
        assert_eq!(with, without);
        let private = store_with_mode(0o700);
        let with = daemon_candidates_with(private.path(), Some(&runtime), tmp.path()).unwrap();
        let without = daemon_candidates_with(private.path(), None, tmp.path()).unwrap();
        assert_eq!(with, without);
    }

    #[test]
    fn both_places_are_candidates_without_a_runtime_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let fallback = tmp.path().join(format!("context-engine-{}", current_uid()));
        let store = store_with_mode(0o700);
        let inside = store.path().canonicalize().unwrap().join(SOCKET_FILE);
        let all = daemon_candidates_with(store.path(), None, tmp.path()).unwrap();
        assert_eq!(sockets(all.clone())[0], inside);
        assert_eq!(all[1].lock.parent(), Some(fallback.as_path()), "a private store is also looked for outside");

        chmod(store.path(), 0o777);
        let all = daemon_candidates_with(store.path(), None, tmp.path()).unwrap();
        assert_eq!(all[0].lock.parent(), Some(fallback.as_path()));
        assert_eq!(all[1].socket, inside);

        // Another user's directory is refused.
        std::fs::create_dir(&fallback).unwrap();
        chmod(&fallback, 0o777);
        assert!(all[0].prepare().is_err());
    }

    #[test]
    fn a_store_is_created_private_whatever_the_umask() {
        let dir = tempfile::tempdir().unwrap();
        chmod(dir.path(), 0o777);
        // SAFETY: umask only swaps the process file mode mask.
        let previous = unsafe { libc::umask(0) };
        let created = create_store(&dir.path().join("a/b/store"));
        // SAFETY: as above, restoring the previous mask.
        unsafe { libc::umask(previous) };
        created.unwrap();
        for path in ["a", "a/b", "a/b/store"] {
            let meta = std::fs::metadata(dir.path().join(path)).unwrap();
            assert_eq!(meta.mode() & 0o7777, 0o700, "{path}");
        }
        create_store(&dir.path().join("a/b/store")).expect("an existing store is fine");
    }

    fn binary(dir: &Path) -> PathBuf {
        let path = dir.join("daemon-binary");
        std::fs::write(&path, b"version one").unwrap();
        path
    }

    #[test]
    fn a_replaced_binary_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = binary(dir.path());
        let recorded = BinaryIdentity::of(&path).unwrap();
        assert_eq!(recorded.path(), path);
        assert!(!recorded.replaced(), "unchanged after recording");

        // `cargo install` writes a new file and renames it over the old.
        let new = dir.path().join("new");
        std::fs::write(&new, b"version one").unwrap();
        std::fs::rename(&new, &path).unwrap();
        assert!(recorded.replaced(), "renamed over (new inode, same size)");

        let recorded = BinaryIdentity::of(&path).unwrap();
        std::fs::write(&path, b"a longer version two").unwrap();
        assert!(recorded.replaced(), "rewritten with a new size");

        let recorded = BinaryIdentity::of(&path).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        assert!(recorded.replaced(), "a new modification time");

        let recorded = BinaryIdentity::of(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(recorded.replaced(), "removed");
    }
}
