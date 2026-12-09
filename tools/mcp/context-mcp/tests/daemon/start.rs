//! Starting, restarting and connecting to the daemon.

use super::*;

#[test]
fn nothing_starts_until_the_first_graph_call_which_starts_the_daemon() {
    let store = Store::new();
    let mut mcp = Mcp::spawn(store.path(), &[]);
    assert!(store.files().is_empty(), "{:?}", store.files());

    // Tools that need no graph start nothing; `status` reports a cold store.
    let help = mcp.call("context_help", json!({}));
    assert!(!help.is_error);
    let cold = mcp.call("context_daemon", json!({"action": "status"}));
    assert!(!cold.is_error, "{:?}", cold.texts);
    assert_eq!(cold.value["ok"]["daemon"]["running"], false);
    assert_eq!(cold.value["ok"]["daemon"]["mode"], "start");
    assert!(store.files().is_empty(), "{:?}", store.files());

    // The first graph call starts the daemon and reports progress; every
    // stdout line was JSON-RPC (the reader would have failed otherwise).
    let read = mcp.call("context_read", read_args("g", &words(300)));
    assert!(!read.is_error, "{:?}", read.texts);
    assert!(!read.progress.is_empty(), "no progress");
    assert!(store.running());
    assert_eq!(store.log().matches("daemon listening").count(), 1);
    let warm = mcp.call("context_daemon", json!({"action": "status"}));
    assert_eq!(warm.value["ok"]["daemon"]["running"], true);
    assert_eq!(warm.value["ok"]["daemon"]["connected"], true);
    let pid = store.pid();

    // The daemon outlives the MCP process.
    mcp.end();
    assert!(store.running());
    assert_eq!(store.pid(), pid);
}

#[test]
fn a_killed_daemon_is_started_again_and_the_client_registers_again() {
    let store = Store::new();
    let mut mcp = Mcp::spawn(store.path(), &[]);
    assert!(!mcp.call("context_read", read_args("g", "abcabca")).is_error);
    let first = store.pid();

    let status = std::process::Command::new("kill")
        .args(["-9", &first.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    store.wait_until("the daemon is gone", |store| !store.running());

    let search = mcp.call("context_search", json!({"graph": "g", "query": "bca"}));
    assert!(!search.is_error, "{:?}", search.texts);
    assert!(store.running());
    assert_ne!(store.pid(), first);
    let tenants = store.status()["tenants"].clone();
    assert!(
        tenants
            .as_array()
            .unwrap()
            .iter()
            .any(|tenant| tenant["name"] == tenant_name(&mcp).as_str()),
        "{tenants}"
    );
}

#[test]
fn simultaneous_first_calls_start_one_daemon() {
    let store = Store::new();
    let mut servers: Vec<Mcp> =
        (0..2).map(|_| Mcp::spawn(store.path(), &[])).collect();
    let pending: Vec<Pending> = servers
        .iter_mut()
        .enumerate()
        .map(|(i, mcp)| {
            mcp.start("context_read", read_args(&format!("g{i}"), "abcabca"))
        })
        .collect();
    for (mcp, pending) in servers.iter_mut().zip(pending) {
        let call = mcp.finish(pending);
        assert!(!call.is_error, "{:?}", call.texts);
    }
    assert_eq!(store.log().matches("daemon listening").count(), 1);
    assert_eq!(store.status()["tenants"].as_array().unwrap().len(), 2);
}

#[test]
fn there_is_no_daemon_subcommand_and_no_dependency_on_context_http() {
    let output = std::process::Command::new(BIN)
        .args(["daemon", "run"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    // Workspace feature unification (.cargo/config.toml) makes `cargo tree`
    // print every member as a root; resolve only the selected package.
    let tree = std::process::Command::new(cargo)
        .args([
            "tree",
            "-p",
            "context-mcp",
            "-e",
            "normal",
            "--offline",
            "--config",
            "resolver.feature-unification=\"selected\"",
        ])
        .output()
        .unwrap();
    let tree = String::from_utf8_lossy(&tree.stdout);
    assert!(tree.contains("context-api"), "{tree}");
    assert!(!tree.contains("context-http"), "{tree}");
}


#[test]
fn a_daemon_that_cannot_start_is_an_error_result_and_the_server_keeps_serving() {
    let store = Store::new();
    // A copy of the binary with no `context-http` next to it, and no PATH.
    let lone = tempfile::tempdir_in(bin_dir().parent().unwrap()).unwrap();
    let copy = lone.path().join("context-mcp");
    if fs::hard_link(BIN, &copy).is_err() {
        fs::copy(BIN, &copy).unwrap();
    }
    let mut mcp = Mcp::spawn_bin(&copy, store.path(), &[], false);
    for _ in 0..2 {
        let call = mcp.call("context_read", read_args("g", "abcabca"));
        assert!(call.is_error);
        assert_eq!(kind(&call), "daemon_unavailable", "{:?}", call.texts);
        let hints = call.value["error"]["hints"].to_string();
        assert!(hints.contains("context-http"), "{hints}");
        // Daemon failures are errors with hints to inspect the daemon,
        // never a suggestion to run without one.
        assert!(!hints.contains("--daemon"), "{hints}");
        assert!(hints.contains("daemon status"), "{hints}");
        assert!(hints.contains(".log"), "{hints}");
        // `hint` copies `hints[0]` on the wire; the model gets it once.
        assert!(call.value["error"].get("hint").is_none(), "{:?}", call.texts);
    }
    // Still serving; nothing was loaded or created in this process.
    assert!(!mcp.call("context_help", json!({})).is_error);
    assert!(!store.path().join("g.ctx").exists());
    assert!(!store.running());
}

#[test]
fn connect_without_a_daemon_is_an_error_and_starts_nothing() {
    let store = Store::new();
    let mut mcp = Mcp::spawn(store.path(), &["--daemon", "connect"]);
    let call = mcp.call("context_search", json!({"graph": "g", "query": "a"}));
    assert!(call.is_error);
    assert_eq!(kind(&call), "daemon_unavailable", "{:?}", call.texts);
    assert!(!store.running());
    assert!(store.files().is_empty(), "{:?}", store.files());
    assert!(!mcp.call("context_help", json!({})).is_error);
}

#[test]
fn start_after_a_stop_starts_a_daemon_in_start_and_connect_mode() {
    for mode in ["start", "connect"] {
        let store = Store::new();
        // Another server starts the daemon; this one attaches to it in `mode`.
        let mut starter = Mcp::spawn(store.path(), &[]);
        assert!(!starter.call("context_read", read_args("g", "abcabca")).is_error);
        let mut mcp = Mcp::spawn(store.path(), &["--daemon", mode]);
        let attached = mcp.call("context_search", json!({"graph": "g", "query": "bca"}));
        assert!(!attached.is_error, "{mode}: {:?}", attached.texts);
        let status = mcp.call("context_daemon", json!({"action": "status"}));
        assert_eq!(status.value["ok"]["daemon"]["connected"], true, "{mode}");
        let first = store.pid();
        starter.end();

        let stopped = mcp.call("context_daemon", json!({"action": "stop"}));
        assert!(!stopped.is_error, "{mode}: {:?}", stopped.texts);
        assert!(!store.running(), "{mode}");

        let again = mcp.call("context_daemon", json!({"action": "start"}));
        assert!(!again.is_error, "{mode}: {:?}", again.texts);
        assert!(store.running(), "{mode}");
        assert_ne!(store.pid(), first, "{mode}");
        let status = mcp.call("context_daemon", json!({"action": "status"}));
        assert_eq!(status.value["ok"]["daemon"]["running"], true, "{mode}");
        assert_eq!(status.value["ok"]["daemon"]["connected"], true, "{mode}");
        let search = mcp.call("context_search", json!({"graph": "g", "query": "bca"}));
        assert!(!search.is_error, "{mode}: {:?}", search.texts);
    }
}

#[test]
fn a_stopped_daemon_is_not_connected_until_the_next_call() {
    let store = Store::new();
    let mut mcp = Mcp::spawn(store.path(), &[]);
    assert!(!mcp.call("context_read", read_args("g", "abcabca")).is_error);
    let report = |mcp: &mut Mcp| mcp.call("context_daemon", json!({"action": "status"})).value["ok"]["daemon"].clone();
    assert_eq!(report(&mut mcp)["connected"], true);

    let stopped = mcp.call("context_daemon", json!({"action": "stop"}));
    assert_eq!(stopped.value["ok"]["daemon"]["running"], false, "{:?}", stopped.texts);
    assert_eq!(stopped.value["ok"]["daemon"]["connected"], false, "{:?}", stopped.texts);
    let status = report(&mut mcp);
    assert_eq!((&status["running"], &status["connected"]), (&json!(false), &json!(false)));

    assert!(!mcp.call("context_search", json!({"graph": "g", "query": "bca"})).is_error);
    let status = report(&mut mcp);
    assert_eq!((&status["running"], &status["connected"]), (&json!(true), &json!(true)));
}
