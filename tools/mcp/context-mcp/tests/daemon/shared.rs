//! Servers sharing one daemon.

use super::*;

#[test]
fn servers_share_one_daemon_and_a_read_is_visible_to_the_other() {
    let store = Store::new();
    let mut a = Mcp::spawn(store.path(), &[]);
    let mut b = Mcp::spawn(store.path(), &[]);
    assert!(!a.call("context_read", read_args("g", "hello world")).is_error);
    let search = b.call("context_search", json!({"graph": "g", "query": "wor"}));
    assert!(!search.is_error, "{:?}", search.texts);
    assert!(search.texts[0].contains("in_host"), "{:?}", search.texts);
    let status = store.status();
    assert_eq!(status["tenants"].as_array().unwrap().len(), 2);
    let graphs = status["graphs"].as_array().unwrap();
    assert_eq!(graphs.len(), 1);
    assert_eq!(graphs[0]["loaded"], true);
    assert_eq!(graphs[0]["leases"].as_array().unwrap().len(), 2);
}


#[test]
fn files_are_read_by_the_server_under_its_own_allow_fs() {
    let store = Store::new();
    let root = tempfile::tempdir().unwrap();
    let allowed = root.path().join("allowed");
    fs::create_dir(&allowed).unwrap();
    fs::write(allowed.join("in.txt"), "inside the root").unwrap();
    fs::write(root.path().join("out.txt"), "outside the root").unwrap();
    let allow = allowed.to_str().unwrap();

    // A daemon exists before; it reads no files for anyone.
    let mut open = Mcp::spawn(store.path(), &[]);
    assert!(!open.call("context_read", read_args("other", "abcabca")).is_error);
    let mut mcp = Mcp::spawn(store.path(), &["--allow-fs", allow]);
    let outside = mcp.call(
        "context_read",
        json!({"graph": "g", "files": [root.path().join("out.txt")], "create": true}),
    );
    assert!(outside.is_error);
    assert_eq!(kind(&outside), "forbidden", "{:?}", outside.texts);
    let traversal = mcp.call(
        "context_read",
        json!({"graph": "g", "files": ["../out.txt"], "create": true}),
    );
    assert!(traversal.is_error);
    assert_eq!(kind(&traversal), "forbidden", "{:?}", traversal.texts);

    let inside = mcp.call(
        "context_read",
        json!({"graph": "g", "files": ["in.txt"], "create": true}),
    );
    assert!(!inside.is_error, "{:?}", inside.texts);
    let found = mcp.call("context_search", json!({"graph": "g", "query": "inside"}));
    assert!(found.texts[0].contains("in_host"), "{:?}", found.texts);
    let hidden = mcp.call("context_search", json!({"graph": "g", "query": "outside"}));
    assert!(!hidden.texts[0].contains("in_host"), "{:?}", hidden.texts);

    // Without --allow-fs no file is read at all.
    let none = open.call(
        "context_read",
        json!({"graph": "g", "files": [allowed.join("in.txt")]}),
    );
    assert!(none.is_error);
    assert_eq!(kind(&none), "forbidden", "{:?}", none.texts);
}
