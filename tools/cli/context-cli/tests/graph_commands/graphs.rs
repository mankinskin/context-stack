//! Listing, deleting, validating and locked graphs.

use super::*;

#[test]
fn list_delete_validate() {
    let store = Store::new();
    store.cmd().args(["create", "a", "abab"]).assert().success();
    store.cmd().args(["create", "b", "cdcd"]).assert().success();
    let CommandResult::Graphs { graphs } = store.ok(&["list"]) else {
        panic!()
    };
    assert_eq!(graphs.len(), 2);
    // `stats` was removed.
    store
        .cmd()
        .args(["stats", "a"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("stats"));
    store
        .cmd()
        .args(["validate", "a"])
        .assert()
        .success()
        .stdout("valid\n");
    store
        .cmd()
        .args(["delete", "a"])
        .assert()
        .success()
        .stdout("deleted a\n");
    assert!(!store.graph_path("a").exists());
    store.cmd().args(["info", "a"]).assert().code(1);
}

/// Graphs are named: the daemon opens no client paths.
#[test]
fn graph_path_arguments_are_refused() {
    let store = Store::new();
    let path = store.path().join("elsewhere/my.ctx");
    let path = path.to_str().unwrap();
    store
        .cmd()
        .args(["-q", "create", path, "abab"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("graph paths are not allowed here"));
    assert!(!store.path().join("elsewhere").exists());
}

#[test]
fn locked_graph() {
    let store = Store::new();
    store.cmd().args(["create", "g", "abc"]).assert().success();
    // Another process holds the graph's file lock, not the store's daemon.
    common::stop_daemon(store.path());
    let mut config = SessionConfig::new(store.path());
    config.keep_open = true;
    let holder = Session::new(config);
    let response = common::execute(
        &holder,
        Command::Read {
            graph: "g".into(),
            inputs: vec![Input::Text {
                text: "abd".into(),
                label: None,
            }],
            split: Split::None,
            create: false,
            save: SavePolicy::Defer,
            steps: false,
        },
    );
    assert!(response.is_ok(), "{response:?}");
    store
        .cmd()
        .args(["read", "g", "xyz"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("locked"));
    let response = store.json(&["read", "g", "xyz"]);
    assert_eq!(
        response.into_result().unwrap_err().kind,
        context_api::ErrorKind::Locked
    );
    drop(holder);
    // Concurrently spawned test children may hold the inherited lock briefly.
    let released = (0..100).any(|_| {
        let ok = store
            .cmd()
            .args(["read", "g", "xyz"])
            .output()
            .unwrap()
            .status
            .success();
        if !ok {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        ok
    });
    assert!(released, "lock not released after the holder was dropped");
}

#[test]
fn legacy_workspace_rejected() {
    let store = Store::new();
    let legacy = store.path().join("old");
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("metadata.json"), "{}").unwrap();
    fs::write(legacy.join("graph.bin"), [0u8; 4]).unwrap();
    store
        .cmd()
        .args(["info", "old"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("legacy workspace"));
    store
        .cmd()
        .args(["read", "old", "abc"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("legacy"));
}

