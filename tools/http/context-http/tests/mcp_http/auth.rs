//! Tokens, permissions, the origin guard and credentials.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tokens_and_the_origin_guard_apply_to_mcp() {
    let harness = Harness::start().await;
    let token = harness.sock.issue("agent", &["query", "write"]).await;
    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } },
    });

    let mut missing = Raw::new(harness.url(), None);
    assert_eq!(missing.post(initialize.clone()).await.status, StatusCode::UNAUTHORIZED);
    let mut unknown = Raw::new(harness.url(), Some("not-a-token"));
    assert_eq!(unknown.post(initialize.clone()).await.status, StatusCode::UNAUTHORIZED);

    // A foreign Origin is refused, with or without a valid token; the
    // listener's own origin is fine.
    let http = reqwest::Client::new();
    for origin in ["http://evil.example", "null"] {
        let response = http
            .post(harness.url())
            .header("authorization", format!("Bearer {token}"))
            .header("origin", origin)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(initialize.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "origin {origin}");
    }
    let own = http
        .post(harness.url())
        .header("authorization", format!("Bearer {token}"))
        .header("origin", format!("http://{}", harness.addr))
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .body(initialize.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(own.status(), StatusCode::OK);

    // A revoked token: 403 on the next request, and its session ends.
    let mut mine = Raw::new(harness.url(), Some(&token));
    assert_eq!(mine.initialize().await.status, StatusCode::OK);
    assert_eq!(mine.rpc("tools/list", json!({})).await.status, StatusCode::OK);
    let (status, _) = harness.sock.send("DELETE", "/v1/daemon/tokens/agent", Value::Null).await;
    assert_eq!(status, 200);
    assert_eq!(mine.rpc("tools/list", json!({})).await.status, StatusCode::FORBIDDEN);
    assert_eq!(missing.post(initialize.clone()).await.status, StatusCode::UNAUTHORIZED);
    let status = harness.sock.status().await;
    assert!(mcp_tenants(&status).is_empty(), "the revoked token's sessions ended: {status}");

    // A session belongs to its token.
    let other = harness.sock.issue("other", &["query"]).await;
    let first = harness.sock.issue("first", &["query"]).await;
    let mut owner = Raw::new(harness.url(), Some(&first));
    assert_eq!(owner.initialize().await.status, StatusCode::OK);
    let mut thief = Raw::new(harness.url(), Some(&other));
    thief.session = owner.session.clone();
    assert_eq!(thief.rpc("tools/list", json!({})).await.status, StatusCode::NOT_FOUND);
    assert_eq!(thief.delete().await, StatusCode::NOT_FOUND);
    assert_eq!(owner.rpc("tools/list", json!({})).await.status, StatusCode::OK);

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_needs_the_tokens_delete_permission() {
    let harness = Harness::start().await;
    let writer = harness.sock.issue("writer", &["query", "write"]).await;
    let deleter = harness.sock.issue("deleter", &["query", "write", "delete"]).await;
    let reader = harness.sock.issue("reader", &["query"]).await;

    let mut write = Raw::new(harness.url(), Some(&writer));
    write.initialize().await;
    let (created, is_error) = write.tool("context_create_graph", json!({ "graph": "g", "texts": ["abab"] })).await;
    assert!(!is_error, "{created}");
    let (denied, is_error) = write.tool("context_delete_graph", json!({ "graph": "g" })).await;
    assert!(is_error, "{denied}");
    assert_eq!(denied["error"]["kind"], "forbidden", "{denied}");
    // An overwrite deletes too.
    let (denied, is_error) =
        write.tool("context_create_graph", json!({ "graph": "g", "texts": ["x"], "overwrite": true })).await;
    assert!(is_error && denied["error"]["kind"] == "forbidden", "{denied}");
    assert!(harness.store.join("g.ctx").exists(), "the graph is still there");

    // Reading needs only `query`; writing needs `write`.
    let mut read = Raw::new(harness.url(), Some(&reader));
    read.initialize().await;
    let (found, is_error) = read.tool("context_search", json!({ "graph": "g", "query": "ab" })).await;
    assert!(!is_error, "{found}");
    let (refused, is_error) = read.tool("context_read", json!({ "graph": "g", "texts": ["more"] })).await;
    assert!(is_error && refused["error"]["kind"] == "forbidden", "{refused}");

    let mut delete = Raw::new(harness.url(), Some(&deleter));
    delete.initialize().await;
    let (deleted, is_error) = delete.tool("context_delete_graph", json!({ "graph": "g" })).await;
    assert!(!is_error, "{deleted}");
    assert!(!harness.store.join("g.ctx").exists());

    harness.stop().await;
}

/// A daemon process (default log level) with the log in its store.
struct Process {
    child: std::process::Child,
    _dir: TempDir,
    store: PathBuf,
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_session_id_is_not_a_credential_and_the_log_holds_no_secret() {
    let (dir, store) = private_store();
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_context-http"))
        .args(["daemon", "run", "--store"])
        .arg(&store)
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("RUST_LOG")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("daemon process starts");
    let process = Process {
        child,
        _dir: dir,
        store,
    };
    let sock = Sock(process.store.join(".daemon.sock"));
    let start = Instant::now();
    // The socket file exists from `bind`, before the daemon listens.
    while UnixStream::connect(&sock.0).await.is_err() {
        assert!(start.elapsed() < WAIT, "socket never accepted");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (status, reply) = sock.send("POST", "/v1/daemon/listen", json!({ "addr": "127.0.0.1:0" })).await;
    assert_eq!(status, 200, "{reply}");
    let addr = reply["ok"]["addr"].as_str().unwrap().to_string();
    let token = sock.issue("agent", &["query", "write", "delete"]).await;

    let url = format!("http://{addr}/v1/mcp");
    let mut raw = Raw::new(url.clone(), Some(&token));
    assert_eq!(raw.initialize().await.status, StatusCode::OK);
    raw.tool("context_create_graph", json!({ "graph": "g", "texts": ["abc"] })).await;
    raw.tool("context_open_graph", json!({ "graph": "g" })).await;
    let stream = raw.stream().await;
    raw.tool("context_search", json!({ "graph": "g", "query": "abc" })).await;
    let session = raw.session.clone().unwrap();
    let client = reqwest::Client::new();

    // The session id is no credential for the REST API or for MCP.
    let execute = client
        .post(format!("http://{addr}/v1/execute"))
        .header("authorization", format!("Bearer {session}"))
        .json(&json!({ "command": "list_graphs" }))
        .send()
        .await
        .unwrap();
    assert_eq!(execute.status(), StatusCode::UNAUTHORIZED);
    let mut by_id = Raw::new(url.clone(), Some(&session));
    by_id.session = Some(session.clone());
    assert_eq!(by_id.rpc("tools/list", json!({})).await.status, StatusCode::UNAUTHORIZED);

    // And without the token it gives no access at all.
    let mut bare = Raw::new(url.clone(), None);
    bare.session = Some(session.clone());
    assert_eq!(bare.rpc("tools/list", json!({})).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(bare.delete().await, StatusCode::UNAUTHORIZED);

    // Another token cannot use the session.
    let other = sock.issue("other", &["query", "write", "delete"]).await;
    let mut stolen = Raw::new(url, Some(&other));
    stolen.session = Some(session.clone());
    assert_eq!(stolen.rpc("tools/list", json!({})).await.status, StatusCode::NOT_FOUND);
    assert_eq!(raw.rpc("tools/list", json!({})).await.status, StatusCode::OK);

    drop(stream);
    assert_eq!(raw.delete().await, StatusCode::ACCEPTED);
    let log = std::fs::read_to_string(process.store.join(".daemon.log")).unwrap();
    assert!(!log.contains(&token), "the token is in the log:\n{log}");
    assert!(!log.contains("Bearer"), "{log}");
}
