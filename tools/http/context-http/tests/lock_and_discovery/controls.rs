//! Controls of the running daemon.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_socket_gets_the_log_tail_in_error_hints() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let mut child = spawn_daemon(&store, &[]);
    let sock = Sock(store.join(".daemon.sock"));
    sock.ready().await;
    let addr = listen(&sock).await;
    let token = issue(&sock, "reader", &["query", "write"]).await;
    std::fs::write(store.join("bad.ctx"), b"this is not a graph file").unwrap();

    let info = json!({ "command": "info", "graph": "bad" });
    let (code, reply) = sock.execute(None, info.clone()).await;
    assert_eq!((code, error_kind(&reply)), (500, "corrupt"), "{reply}");
    let hints = reply["error"]["hints"].to_string();
    assert!(hints.contains("daemon log") && hints.contains("request"), "the socket gets the log tail: {reply}");
    let (code, reply) = post(&addr, "/v1/execute", Some(&token), info).await;
    assert_eq!((code, error_kind(&reply)), (500, "corrupt"), "{reply}");
    assert!(!reply.to_string().contains("daemon log"), "a public client gets no log tail: {reply}");

    let (code, reply) = sock.send("POST", "/v1/daemon/shutdown", None, json!({ "force": true })).await;
    assert_eq!(code, 200, "{reply}");
    assert!(wait_exit(&mut child).success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn configure_save_changes_the_policy_of_the_running_daemon() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    let store = daemon.store.clone();
    let saved = || GraphStore::new(&store).summary("g").map(|s| s.input_count).unwrap_or(0);
    let configure = |body: Value| {
        let sock = sock.clone();
        async move { sock.send("POST", "/v1/daemon/configure", None, body).await }
    };
    let (code, reply) = sock.execute(None, json!({ "command": "new", "graph": "g" })).await;
    assert_eq!(code, 200, "{reply}");
    // on-read (the default) saves every read.
    assert_eq!(sock.execute(None, read("g", "abcabc")).await.0, 200);
    assert_eq!(saved(), 1);

    let (code, reply) = configure(json!({ "save": "manual" })).await;
    assert_eq!((code, reply["ok"]["settings"]["save"].as_str()), (200, Some("manual")), "{reply}");
    assert_eq!(sock.execute(None, read("g", "bcabx")).await.0, 200);
    assert_eq!(saved(), 1, "manual does not save a read");

    // The autosave task of the running daemon starts with the policy ...
    let (code, reply) = configure(json!({ "save": "interval", "save_interval_ms": 50 })).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(reply["ok"]["settings"]["save_interval_ms"], 50, "{reply}");
    let start = Instant::now();
    while saved() < 2 {
        assert!(start.elapsed() < WAIT, "no periodic save");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // ... changes its period, and stops with the next policy.
    let (code, reply) = configure(json!({ "save_interval_ms": 40 })).await;
    assert_eq!((code, reply["ok"]["settings"]["save"].as_str()), (200, Some("interval")), "{reply}");
    let (code, reply) = configure(json!({ "save": "manual" })).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(sock.status().await["settings"]["save_interval_ms"], Value::Null);
    assert_eq!(sock.execute(None, read("g", "cabxx")).await.0, 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(saved(), 2, "no autosave under manual");
    let (code, reply) = configure(json!({ "save": "on_read" })).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(sock.execute(None, read("g", "xxabc")).await.0, 200);
    assert_eq!(saved(), 4);

    // An invalid change changes nothing.
    for body in [json!({ "save_interval_ms": 10 }), json!({ "save": "interval", "save_interval_ms": 0 })] {
        let (code, reply) = configure(body).await;
        assert_eq!((code, error_kind(&reply)), (400, "invalid_input"), "{reply}");
    }
    assert_eq!(sock.status().await["settings"]["save"], "on_read");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn end_removes_the_callers_own_tenant_and_needs_a_tenant() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    sock.execute(None, create("g", "abcabc")).await;
    let (leaver, leaver_id) = sock.hello("leaver").await;
    let (_, stayer_id) = sock.hello("stayer").await;
    sock.lease(&leaver, "g", "shared").await;

    let (code, reply) = sock.execute(None, json!({ "control": "end" })).await;
    assert_eq!((code, error_kind(&reply)), (400, "invalid_input"), "{reply}");
    assert!(tenant(&sock.status().await, &leaver_id).is_some());

    let (code, reply) = sock.execute(Some(&leaver), json!({ "control": "end" })).await;
    assert_eq!((code, reply["ok"]["reply"].as_str()), (200, Some("ended")), "{reply}");
    let status = sock.status().await;
    assert!(tenant(&status, &leaver_id).is_none(), "{status:#}");
    assert!(tenant(&status, &stayer_id).is_some(), "{status:#}");
    assert_eq!(graph(&status, "g").unwrap()["leases"], json!([]), "{status:#}");
    let (code, reply) = sock.execute(Some(&leaver), json!({ "control": "end" })).await;
    assert_eq!((code, error_kind(&reply)), (404, "unknown_tenant"), "{reply}");
    daemon.stop().await;
}
