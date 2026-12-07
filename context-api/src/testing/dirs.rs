//! Private (mode `0700`) directories: the daemon refuses a store that
//! others can write to.

use std::{
    fs,
    os::unix::fs::{
        DirBuilderExt,
        PermissionsExt,
    },
    path::{
        Path,
        PathBuf,
    },
};

use tempfile::TempDir;

/// Set the permission bits of `path`.
pub fn chmod(
    path: &Path,
    mode: u32,
) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// The permission bits of `path`.
pub fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Make the existing directory `path` private.
pub fn make_private(path: &Path) {
    chmod(path, 0o700);
}

/// Create the directory `path` (its parent exists) as a private one.
pub fn mkdir_private(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

/// A new temporary directory, private.
pub fn private_tempdir() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    make_private(dir.path());
    dir
}

/// A new temporary directory below `parent` (on its filesystem), private.
pub fn private_tempdir_in(parent: &Path) -> TempDir {
    let dir = tempfile::Builder::new().tempdir_in(parent).unwrap();
    make_private(dir.path());
    dir
}

/// A temporary directory with a private `store` directory in it.
pub fn private_store() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    mkdir_private(&store);
    (dir, store)
}
