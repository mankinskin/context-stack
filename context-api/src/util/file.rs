//! Atomic file replacement, shared by the graph store and the tools.

use std::{
    fs::{
        self,
        File,
    },
    io::Write,
    path::Path,
};

use crate::error::ApiError;

/// Atomically replace `path` with `bytes`.
pub fn write_atomic(
    path: &Path,
    bytes: &[u8],
) -> Result<(), ApiError> {
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file_name = path
        .file_name()
        .ok_or_else(|| ApiError::InvalidInput(format!("not a file path: {}", path.display())))?
        .to_string_lossy();
    let tmp = dir.join(format!(".{file_name}.tmp.{}", std::process::id()));
    let result = (|| {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(feature = "test-api")]
        testing::before_rename()?;
        fs::rename(&tmp, path)?;
        // Persist the rename; not supported on every platform.
        if let Ok(dir) = File::open(dir) {
            let _ = dir.sync_all();
        }
        Ok::<_, std::io::Error>(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    Ok(result?)
}

/// A simulated crash for the tests of the callers (`test-api`).
#[cfg(feature = "test-api")]
pub mod testing {
    use std::cell::Cell;

    thread_local! {
        static FAIL_BEFORE_RENAME: Cell<bool> = const { Cell::new(false) };
    }

    /// Simulate a crash between writing the temporary file and the rename.
    pub fn fail_before_rename(fail: bool) {
        FAIL_BEFORE_RENAME.with(|f| f.set(fail));
    }

    pub(super) fn before_rename() -> std::io::Result<()> {
        if FAIL_BEFORE_RENAME.with(Cell::get) {
            return Err(std::io::Error::other("simulated crash before rename"));
        }
        Ok(())
    }
}
