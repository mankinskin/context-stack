use std::{
    os::unix::fs::{
        MetadataExt,
        PermissionsExt,
    },
    time::SystemTime,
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
    assert_eq!(
        all[0].measurements_file,
        outside.join(format!("{name}.trace")).join(MEASUREMENTS_FILE)
    );
    assert_eq!(all[1].lock, store.join(LOCK_FILE));
    assert_eq!(all[1].start_lock, store.join(START_LOCK_FILE));
    assert_eq!(all[1].log, store.join(LOG_FILE));
    assert_eq!(
        all[1].measurements_file,
        store.join(TRACE_DIR).join(MEASUREMENTS_FILE)
    );
    assert_eq!(
        all[1].locations().measurement_file,
        Some(all[1].measurements_file.clone())
    );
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
