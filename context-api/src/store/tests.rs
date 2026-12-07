use super::{
    lock::proc_locks_holder,
    *,
};

fn store() -> (tempfile::TempDir, GraphStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = GraphStore::new(dir.path().join("store"));
    (dir, store)
}

#[test]
fn resolve_names_and_paths() {
    let store = GraphStore::new("/s");
    assert_eq!(store.resolve("corpus").unwrap().path, Path::new("/s/corpus.ctx"));
    let by_path = store.resolve("../x/notes.ctx").unwrap();
    assert_eq!((by_path.name.as_str(), by_path.path.as_path()), ("notes", Path::new("../x/notes.ctx")));
    for bad in ["", ".hidden", "a/b", "a b", "../x"] {
        assert!(matches!(store.resolve(bad), Err(ApiError::InvalidInput(_))), "{bad}");
    }
    let location = store.resolve("g").unwrap();
    assert_eq!(location.lock_path(), Path::new("/s/g.ctx.lock"));
}

/// A store created in process is private even where the parent is
/// world-writable with a default ACL (the umask 0 stands for the ACL).
#[cfg(unix)]
#[test]
fn a_store_created_in_process_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
    let store = GraphStore::new(dir.path().join("store"));
    // SAFETY: umask only swaps the process file mode mask.
    let previous = unsafe { libc::umask(0) };
    let created = store.create("g", false);
    // SAFETY: as above, restoring the previous mask.
    unsafe { libc::umask(previous) };
    drop(created.unwrap());
    let mode = fs::metadata(dir.path().join("store")).unwrap().permissions().mode();
    assert_eq!(mode & 0o7777, 0o700);
}

#[test]
fn create_open_save_list_delete() {
    let (_dir, store) = store();
    let mut g = store.create("g", false).unwrap();
    context_read::read(&g.graph, "abcabc".chars());
    g.mark_dirty();
    g.save().unwrap();
    let summary = g.summary();
    drop(g);
    assert!(matches!(store.create("g", false), Err(ApiError::GraphExists { .. })));
    let g = store.open("g", OpenMode::Shared).unwrap();
    assert_eq!(g.graph.read().vertex_count(), summary.vertex_count);
    drop(g);
    let listed = store.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].vertex_count, summary.vertex_count);
    assert_eq!(listed[0].atom_count, 3);
    store.delete("g").unwrap();
    assert!(matches!(store.open("g", OpenMode::Shared), Err(ApiError::GraphNotFound { .. })));
    assert!(store.list().unwrap().is_empty());
}

#[test]
fn unsaved_creation_writes_on_first_save() {
    let (_dir, store) = store();
    let g = store.create_unsaved("g", false).unwrap();
    assert!(!store.exists(&g.location));
    drop(g);
    assert!(store.list().unwrap().is_empty());

    let mut g = store.create("g", false).unwrap();
    context_read::read(&g.graph, "abab".chars());
    g.save().unwrap();
    drop(g);
    let before = fs::read(store.resolve("g").unwrap().path).unwrap();
    let mut replaced = store.create_unsaved("g", true).unwrap();
    assert_eq!(fs::read(&replaced.location.path).unwrap(), before);
    replaced.save().unwrap();
    assert_ne!(fs::read(&replaced.location.path).unwrap(), before);
}

#[test]
fn locks_conflict() {
    let (_dir, store) = store();
    let g = store.create("g", false).unwrap();
    assert!(matches!(store.open("g", OpenMode::Shared), Err(ApiError::Locked { .. })));
    drop(g);
    let a = store.open("g", OpenMode::Shared).unwrap();
    let mut b = store.open("g", OpenMode::Shared).unwrap();
    assert!(matches!(store.open("g", OpenMode::Exclusive), Err(ApiError::Locked { .. })));
    assert!(matches!(b.upgrade(&store), Err(ApiError::Locked { .. })));
    // The failed upgrade kept b's shared lock: no writer can get in.
    drop(a);
    assert!(matches!(store.open("g", OpenMode::Exclusive), Err(ApiError::Locked { .. })));
    b.upgrade(&store).unwrap();
    assert_eq!(b.mode(), OpenMode::Exclusive);
}

#[test]
fn proc_locks_name_the_holder() {
    let dev = (8 << 8) | 2;
    let locks = "1: -> FLOCK  ADVISORY  WRITE 99 08:02:131090 0 EOF\n\
                 2: POSIX  ADVISORY  WRITE 98 08:02:131090 0 EOF\n\
                 3: FLOCK  ADVISORY  WRITE 4711 08:02:131090 0 EOF\n";
    assert_eq!(proc_locks_holder(locks, dev, 131090), Some(4711));
    assert_eq!(proc_locks_holder(locks, dev, 131091), None);
}

#[test]
fn legacy_workspace_detected() {
    let (_dir, store) = store();
    fs::create_dir_all(store.dir().join("old")).unwrap();
    fs::write(store.dir().join("old/metadata.json"), "{}").unwrap();
    assert!(matches!(store.open("old", OpenMode::Shared), Err(ApiError::LegacyWorkspace { .. })));
    assert!(matches!(store.create("old", false), Err(ApiError::LegacyWorkspace { .. })));
}
