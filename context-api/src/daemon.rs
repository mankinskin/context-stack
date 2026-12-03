//! Files of a store daemon, derived from the store directory alone (plan
//! `20261201_PLAN_CONTEXT_DAEMON.md` §5.1), so the daemon and every client
//! compute the same paths without reading any state file:
//!
//! ```text
//! <store>/.daemon.lock   flock held by the daemon for its whole life
//! <store>/.daemon.sock   its Unix socket (or under $XDG_RUNTIME_DIR, below)
//! <store>/.daemon.log    its log
//! ```

use std::path::{
    Path,
    PathBuf,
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

/// The build of the running binary: its version plus the size and
/// modification time of the executable, so two builds of one version
/// differ (`hello`, `/v1/health`, and the client's version note).
pub fn build_id() -> String {
    let version = env!("CARGO_PKG_VERSION");
    std::env::current_exe()
        .and_then(std::fs::metadata)
        .map(|meta| {
            let modified = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            format!("{version}-{:x}-{modified:x}", meta.len())
        })
        .unwrap_or_else(|_| version.to_string())
}

/// The daemon socket of `store` (which must exist), using
/// `$XDG_RUNTIME_DIR` when `<store>/.daemon.sock` is too long.
pub fn socket_path(store: &Path) -> Result<PathBuf, ApiError> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    socket_path_in(store, runtime.as_deref())
}

/// [`socket_path`] with an explicit runtime directory: `<canonical
/// store>/.daemon.sock` if it fits `sun_path`, else
/// `<runtime>/context-engine/<first 16 hex digits of sha256(canonical
/// store)>.sock`. Without a runtime directory the long case is an error
/// with hints; a shared directory such as `/tmp` is never used.
pub fn socket_path_in(
    store: &Path,
    runtime: Option<&Path>,
) -> Result<PathBuf, ApiError> {
    let store = store.canonicalize()?;
    let socket = store.join(SOCKET_FILE);
    if socket.as_os_str().len() < SUN_PATH_LEN {
        return Ok(socket);
    }
    let Some(runtime) = runtime else {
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
    };
    let digest = Sha256::digest(store.as_os_str().as_encoded_bytes());
    let name: String = digest[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(runtime.join("context-engine").join(format!("{name}.sock")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_store_paths_use_the_runtime_dir() {
        let dir = tempfile::tempdir().unwrap();
        let short = socket_path_in(dir.path(), None).unwrap();
        assert_eq!(short, dir.path().canonicalize().unwrap().join(SOCKET_FILE));

        let long = dir.path().join("s".repeat(SUN_PATH_LEN));
        std::fs::create_dir(&long).unwrap();
        let err = socket_path_in(&long, None).unwrap_err();
        assert!(matches!(err, ApiError::DaemonUnavailable { .. }), "{err}");
        let runtime = Path::new("/run/user/1000");
        let socket = socket_path_in(&long, Some(runtime)).unwrap();
        assert_eq!(socket.parent().unwrap(), runtime.join("context-engine"));
        let name = socket.file_name().unwrap().to_str().unwrap();
        assert_eq!(name.len(), 16 + ".sock".len());
        assert_eq!(socket, socket_path_in(&long, Some(runtime)).unwrap());
    }
}
