//! Files of a store daemon, derived from the store directory alone (plan
//! `20261201_PLAN_CONTEXT_DAEMON.md` §5.1), so the daemon and every client
//! compute the same paths without reading any state file:
//!
//! ```text
//! <store>/.daemon.lock   flock held by the daemon for its whole life
//! <store>/.daemon.sock   its Unix socket (or under $XDG_RUNTIME_DIR, below)
//! <store>/.daemon.log    its log
//! ```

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

/// Size of `sun_path` on Linux; a socket path needs its bytes plus a NUL.
pub const SUN_PATH_LEN: usize = 108;

/// The single-instance lock of the store's daemon.
pub fn lock_path(store: &Path) -> PathBuf {
    store.join(LOCK_FILE)
}

/// The daemon's log.
pub fn log_path(store: &Path) -> PathBuf {
    store.join(LOG_FILE)
}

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

/// The daemon socket of `store` (which must exist): the first of
/// [`socket_candidates`].
pub fn socket_path(store: &Path) -> Result<PathBuf, ApiError> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    socket_path_in(store, runtime.as_deref())
}

/// Every socket path a daemon of `store` may use, the one a new daemon
/// binds first (see [`socket_path_in`]); a client looks for a running
/// daemon at all of them, so a `chmod` of the store while a daemon runs
/// does not hide it.
pub fn socket_candidates(store: &Path) -> Result<Vec<PathBuf>, ApiError> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    socket_candidates_with(store, runtime.as_deref(), Path::new("/tmp"))
}

/// [`socket_path`] with an explicit runtime directory, and `/tmp` as the
/// fallback base (see [`socket_path_with`]).
pub fn socket_path_in(
    store: &Path,
    runtime: Option<&Path>,
) -> Result<PathBuf, ApiError> {
    socket_path_with(store, runtime, Path::new("/tmp"))
}

/// [`socket_path_in`] with an explicit base `tmp` of the fallback
/// directory. The socket is `<canonical store>/.daemon.sock` if the store
/// is private (owned by this user, not writable by group or others) and
/// the path fits `sun_path`. Otherwise it is
/// `<runtime>/context-engine/<first 16 hex digits of sha256(canonical
/// store)>.sock`; without a runtime directory, a store that is not private
/// uses `<tmp>/context-engine-<uid>/<same name>`. The daemon creates these
/// directories with mode 0700 and refuses one that another user owns or
/// can write to. A private store whose path is too long and no runtime
/// directory is an error with hints.
pub fn socket_path_with(
    store: &Path,
    runtime: Option<&Path>,
    tmp: &Path,
) -> Result<PathBuf, ApiError> {
    socket_candidates_with(store, runtime, tmp).map(|mut paths| paths.swap_remove(0))
}

/// [`socket_candidates`] with explicit `runtime` and `tmp` (primary first).
pub fn socket_candidates_with(
    store: &Path,
    runtime: Option<&Path>,
    tmp: &Path,
) -> Result<Vec<PathBuf>, ApiError> {
    let store = store.canonicalize()?;
    let private = is_private(&store)?;
    let socket = store.join(SOCKET_FILE);
    let inside = (socket.as_os_str().len() < SUN_PATH_LEN).then_some(socket.clone());
    let outside = if runtime.is_some() || !private {
        let digest = Sha256::digest(store.as_os_str().as_encoded_bytes());
        let name: String = digest[..8].iter().map(|byte| format!("{byte:02x}")).collect();
        let dir = match runtime {
            Some(runtime) => runtime.join("context-engine"),
            None => tmp.join(format!("context-engine-{}", current_uid())),
        };
        Some(dir.join(format!("{name}.sock")))
    } else {
        None
    };
    let paths: Vec<PathBuf> = if private {
        inside.into_iter().chain(outside).collect()
    } else {
        outside.into_iter().chain(inside).collect()
    };
    if paths.is_empty() {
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
    Ok(paths)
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
    fn a_store_that_others_can_write_to_uses_the_runtime_dir() {
        let runtime = Path::new("/run/user/1000");
        let tmp = Path::new("/nonexistent-tmp");
        let private = store_with_mode(0o700);
        let inside = private.path().canonicalize().unwrap().join(SOCKET_FILE);
        let outside = socket_path_with(private.path(), Some(runtime), tmp).unwrap();
        assert_eq!(outside, inside, "a private store keeps its socket");

        for mode in [0o770, 0o707, 0o777] {
            let shared = store_with_mode(mode);
            let socket = socket_path_with(shared.path(), Some(runtime), tmp).unwrap();
            assert_eq!(socket.parent().unwrap(), runtime.join("context-engine"), "mode {mode:o}");
            let all = socket_candidates_with(shared.path(), Some(runtime), tmp).unwrap();
            assert_eq!(
                all,
                [socket, shared.path().canonicalize().unwrap().join(SOCKET_FILE)],
                "the client also looks in the store"
            );
        }
        let all = socket_candidates_with(private.path(), Some(runtime), tmp).unwrap();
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
