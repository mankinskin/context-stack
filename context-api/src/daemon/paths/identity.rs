//! The identity of a daemon's executable ([`BinaryIdentity`]).

use std::{
    io,
    path::{
        Path,
        PathBuf,
    },
    time::SystemTime,
};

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
