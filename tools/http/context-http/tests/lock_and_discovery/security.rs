//! Security of the store socket.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn other_uids_and_open_socket_dirs_are_refused() {
    let daemon = TestDaemon::start_with(|config| {
        config.forge_peer_uid = Some(current_uid() + 1);
    })
    .await;
    let refused = daemon.sock.try_send("GET", "/v1/health", None, String::new()).await;
    assert!(refused.is_err(), "{refused:?}");
    daemon.stop().await;

    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    std::fs::create_dir(&store).unwrap();
    // The socket directory is `context-engine-<uid>` (the store is not
    // private), and others may write to it.
    chmod(&store, 0o777);
    let base = dir.path().join("tmp");
    let outside = base.join(format!("context-engine-{}", current_uid()));
    std::fs::create_dir_all(&outside).unwrap();
    chmod(&outside, 0o777);
    let mut config = DaemonConfig::new(&store);
    config.fallback_dir = Some(base.clone());
    match Daemon::bind(config).await {
        Err(Error::Config(message)) => assert!(message.contains("writable by other users"), "{message}"),
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("a socket directory writable by others must be refused"),
    }
    assert!(!store.join(".daemon.sock").exists());
    assert_eq!(files(&outside), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_inputs_and_graph_paths_are_refused() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    sock.execute(None, create("g", "abcabc")).await;
    let file = daemon.dir.path().join("notes.txt");
    std::fs::write(&file, "secret notes").unwrap();
    let (code, reply) = sock
        .execute(None, json!({ "command": "read", "graph": "g",
            "inputs": [{ "kind": "file", "path": file.display().to_string() }] }))
        .await;
    assert_eq!((code, error_kind(&reply)), (400, "invalid_input"), "{reply}");

    let in_store = daemon.store.join("g.ctx").display().to_string();
    let elsewhere = daemon.dir.path().join("x.ctx").display().to_string();
    for graph in [in_store.as_str(), elsewhere.as_str(), "x.ctx"] {
        let (code, reply) = sock.execute(None, json!({ "command": "info", "graph": graph })).await;
        assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "{graph}: {reply}");
        let (code, reply) = sock.execute(None, create(graph, "abc")).await;
        assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "{graph}: {reply}");
    }
    assert!(!daemon.dir.path().join("x.ctx").exists());
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tenant_secrets_count_only_in_the_authorization_header() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    sock.execute(None, create("g", "abcabc")).await;
    let (secret, public_id) = sock.hello("t").await;
    sock.lease(&secret, "g", "shared").await;

    // In a query string it is not looked at: the WebSocket is anonymous.
    let mut ws = sock.ws(None, &format!("?secret={secret}")).await;
    ws.send(Message::Text(json!({ "id": 1, "control": "lease", "graph": "g", "mode": "exclusive" }).to_string().into()))
        .await
        .unwrap();
    let reply = ws_until(&mut ws, |m| m["id"] == 1).await;
    assert_eq!(error_kind(&reply), "invalid_input", "{reply}");
    assert!(reply["error"]["message"].as_str().unwrap().contains("registered tenant"), "{reply}");

    // In a body it is no credential either: anonymous, or refused.
    let (code, reply) = sock.execute(None, json!({ "control": "lease", "graph": "g", "mode": "exclusive" })).await;
    assert_eq!((code, error_kind(&reply)), (400, "invalid_input"), "{reply}");
    let (code, reply) = sock
        .execute(None, json!({ "control": "lease", "graph": "g", "mode": "exclusive", "tenant_secret": secret }))
        .await;
    assert_eq!((code, error_kind(&reply)), (400, "invalid_input"), "{reply}");

    let status = sock.status().await;
    let leases = &graph(&status, "g").unwrap()["leases"];
    assert_eq!(leases.as_array().unwrap().len(), 1, "{leases}");
    assert_eq!(leases[0]["public_id"], public_id.as_str());
    assert_eq!(leases[0]["mode"], "shared");
    assert!(!status.to_string().contains(&secret), "status never shows a secret");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tenants_cannot_release_or_close_for_others() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    sock.execute(None, create("g", "abcabc")).await;
    let (owner, owner_id) = sock.hello("owner").await;
    let (other, _) = sock.hello("other").await;
    sock.lease(&owner, "g", "exclusive").await;

    // A public id is no credential, and a control names no tenant.
    let (code, reply) =
        sock.send("DELETE", "/v1/leases/g", Some(&owner_id), Value::Null).await;
    assert_eq!((code, error_kind(&reply)), (404, "unknown_tenant"), "{reply}");
    let (code, reply) =
        sock.send("DELETE", "/v1/leases/g", Some(&other), json!({ "public_id": owner_id })).await;
    assert_eq!((code, error_kind(&reply)), (400, "invalid_input"), "{reply}");
    // Releasing only ever releases the caller's own lease.
    let (code, reply) = sock.send("DELETE", "/v1/leases/g", Some(&other), Value::Null).await;
    assert_eq!(code, 200, "{reply}");
    let (code, reply) = sock.send("POST", "/v1/graphs/g/close", Some(&other), json!({})).await;
    assert_eq!((code, error_kind(&reply)), (409, "locked"), "{reply}");
    assert_eq!(reply["error"]["holder"]["public_id"], owner_id.as_str(), "{reply}");

    let status = sock.status().await;
    let g = graph(&status, "g").unwrap();
    assert_eq!(g["loaded"], true);
    assert_eq!(g["leases"][0]["public_id"], owner_id.as_str(), "{g:#}");
    assert_eq!(g["leases"][0]["mode"], "exclusive");
    // The owner can.
    let (code, reply) = sock.send("POST", "/v1/graphs/g/close", Some(&owner), Value::Null).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(reply["ok"]["reply"], "closed");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_log_has_no_input_text_or_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let mut child = spawn_daemon(&store, &[]);
    let sock = Sock(store.join(".daemon.sock"));
    sock.ready().await;
    let (secret, public_id) = sock.hello("logged").await;
    let (code, reply) = sock
        .execute(Some(&secret), json!({ "command": "read", "graph": "g", "create": true,
            "inputs": [{ "kind": "text", "text": "zebra input text" }] }))
        .await;
    assert_eq!(code, 200, "{reply}");
    let (code, reply) = sock
        .execute(Some(&secret), json!({ "command": "search", "graph": "g", "query": "zebra input" }))
        .await;
    assert_eq!(code, 200, "{reply}");
    drop(sock.ws(None, "?secret=query-credential").await);
    let (code, reply) = sock.send("POST", "/v1/daemon/shutdown", Some(&secret), json!({ "force": true })).await;
    assert_eq!(code, 200, "{reply}");
    assert!(wait_exit(&mut child).success());

    let log = std::fs::read_to_string(store.join(".daemon.log")).unwrap();
    assert!(log.contains("bytes=16"), "reads are logged by size: {log}");
    assert!(log.contains(&public_id), "{log}");
    for leaked in ["zebra", secret.as_str(), "query-credential", "Bearer", "authorization"] {
        assert!(!log.contains(leaked), "the log contains {leaked:?}: {log}");
    }
}
