//! Whether a daemon holds the store's lock.

use std::path::Path;

use crate::{
    ApiError,
    daemon::DaemonPaths,
};

/// Whether the store's daemon runs: its lock is held, in the store or in
/// the directory outside it. A missing lock file (or store) means no
/// daemon.
pub fn daemon_running(store: &Path) -> std::io::Result<bool> {
    any_locked(crate::daemon::daemon_candidates(store))
}

/// Open a lock file for reading, never through a symlink (someone planted
/// it: `ELOOP`).
fn open_lock(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

pub(super) fn any_locked(candidates: Result<Vec<DaemonPaths>, ApiError>) -> std::io::Result<bool> {
    use fs2::FileExt;
    let candidates = match candidates {
        Ok(candidates) => candidates,
        // No store, or a socket that cannot exist: no daemon.
        Err(ApiError::DaemonUnavailable { .. }) => return Ok(false),
        Err(ApiError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(std::io::Error::other(err.to_string())),
    };
    for paths in candidates {
        let file = match open_lock(&paths.lock) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            #[cfg(unix)]
            Err(err) if err.raw_os_error() == Some(libc::ELOOP) => continue,
            Err(err) => return Err(err),
        };
        match FileExt::try_lock_shared(&file) {
            Ok(()) => {
                let _ = FileExt::unlock(&file);
            },
            Err(err) if err.kind() == fs2::lock_contended_error().kind() => return Ok(true),
            Err(err) => return Err(err),
        }
    }
    Ok(false)
}
