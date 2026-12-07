//! Per-client tokens.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_tokens_cannot_use_admin_controls() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let addr = listen(&daemon.sock).await;
    let token = issue(&daemon.sock, "all", &["query", "write", "delete"]).await;
    let forbidden = |(code, reply): (u16, Value)| {
        assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "{reply}");
    };
    for (path, body) in [
        ("/v1/daemon/shutdown", json!({ "force": true })),
        ("/v1/daemon/configure", json!({ "save": "manual" })),
        ("/v1/daemon/listen", json!({ "addr": "127.0.0.1:0" })),
        ("/v1/daemon/unlisten", json!({ "addr": addr })),
        ("/v1/daemon/tokens", json!({ "name": "mine", "permissions": ["query"] })),
    ] {
        forbidden(post(&addr, path, Some(&token), body).await);
    }
    forbidden(get(&addr, "/v1/daemon/tokens", Some(&token)).await);
    forbidden(tcp(reqwest::Method::DELETE, &format!("http://{addr}/v1/daemon/tokens/all"), Some(&token), Value::Null).await);
    for control in [json!({ "control": "shutdown" }), json!({ "control": "token_list" })] {
        forbidden(post(&addr, "/v1/execute", Some(&token), control).await);
    }
    let mut ws = Ws::connect_with(&format!("ws://{addr}/v1/ws"), Some(&token)).await;
    ws.send(json!({ "id": 1, "control": "configure", "idle_exit_ms": 1 })).await;
    let (_, reply) = ws.until_id(1).await;
    assert_eq!(error_kind(&reply), "forbidden", "{reply}");

    // Nothing changed, and the socket can.
    let status = daemon.sock.status().await;
    assert_eq!(status["listeners"].as_array().unwrap().len(), 1, "{status:#}");
    assert_eq!(status["tokens"].as_array().unwrap().len(), 1, "{status:#}");
    assert_eq!(status["settings"]["save"], "on_read");
    let (code, reply) = daemon.sock.send("POST", "/v1/daemon/configure", None, json!({ "save": "manual" })).await;
    assert_eq!((code, reply["ok"]["settings"]["save"].as_str()), (200, Some("manual")), "{reply}");
    // The token does what graph clients need.
    assert_eq!(post(&addr, "/v1/hello", Some(&token), json!({ "name": "c", "kind": "cli", "pid": 1, "protocol": 1 })).await.0, 200);
    assert_eq!(get(&addr, "/v1/status", Some(&token)).await.0, 200);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_tokens_cannot_use_trace_log_commands() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let addr = listen(&daemon.sock).await;
    let token = issue(&daemon.sock, "all", &["query", "write", "delete"]).await;
    let victim = daemon.dir.path().join("victim.log");
    std::fs::write(&victim, "keep").unwrap();
    for request in [
        json!({ "command": "get_log", "graph": "g", "filename": victim.to_str().unwrap() }),
        json!({ "command": "get_log", "graph": "g", "filename": "a.log" }),
        json!({ "command": "delete_log", "graph": "g", "filename": victim.to_str().unwrap() }),
        json!({ "command": "delete_log", "graph": "g", "filename": "a.log" }),
    ] {
        let (code, reply) = post(&addr, "/v1/execute", Some(&token), request).await;
        assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "{reply}");
    }
    assert!(victim.exists());
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn per_client_tokens_work_independently_and_revocation_ends_tenants() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    let addr = listen(&sock).await;
    let alpha = issue(&sock, "alpha", &["query", "write", "delete"]).await;
    let beta = issue(&sock, "beta", &["query"]).await;
    let gamma = issue(&sock, "gamma", &["query", "write"]).await;
    assert_ne!(alpha, beta);
    let (code, reply) =
        sock.send("POST", "/v1/daemon/tokens", None, json!({ "name": "alpha", "permissions": ["query"] })).await;
    assert_eq!((code, error_kind(&reply)), (409, "already_exists"), "{reply}");

    // Permissions: query, write and delete are separate.
    let exec = |credential: &str, request: Value| {
        let (addr, credential) = (addr.clone(), credential.to_string());
        async move {
            // A process spawned by a parallel test holds inherited graph
            // locks until its exec; `locked` is then transient.
            let start = Instant::now();
            loop {
                let (code, reply) = post(&addr, "/v1/execute", Some(&credential), request.clone()).await;
                if reply["error"]["kind"] != "locked" || start.elapsed() > WAIT {
                    return (code, reply);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    let (code, reply) = exec(&alpha, create("g", "abcabc")).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(exec(&beta, json!({ "command": "search", "graph": "g", "query": "abc" })).await.0, 200);
    for request in [read("g", "x"), create("h", "x"), json!({ "command": "close", "graph": "g" })] {
        let (code, reply) = exec(&beta, request).await;
        assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "a token without write: {reply}");
    }
    assert_eq!(exec(&gamma, read("g", "bcabx")).await.0, 200);
    for request in
        [json!({ "command": "delete", "graph": "g" }), json!({ "command": "new", "graph": "g", "overwrite": true })]
    {
        let (code, reply) = exec(&gamma, request).await;
        assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "a token without delete: {reply}");
    }
    assert_eq!(exec(&gamma, json!({ "command": "search", "graph": "g", "query": "abc" })).await.0, 200);
    for (request, expected) in [
        (json!({ "command": "new", "graph": "g", "overwrite": true }), 200),
        (create("g", "abcabc"), 409),
        (json!({ "command": "delete", "graph": "g" }), 200),
        (create("g", "abcabc"), 200),
    ] {
        let (code, reply) = exec(&alpha, request.clone()).await;
        assert_eq!(code, expected, "{request}: {reply}");
    }

    // Tenants of two tokens lease the same graph and work independently.
    let (alpha_secret, alpha_id) = hello_tcp(&addr, &alpha, "alpha-client", "cli").await;
    let (beta_secret, beta_id) = hello_tcp(&addr, &beta, "beta-client", "cli").await;
    for secret in [&alpha_secret, &beta_secret] {
        let (code, reply) = post(&addr, "/v1/leases", Some(secret), json!({ "graph": "g", "mode": "shared" })).await;
        assert_eq!(code, 200, "{reply}");
    }
    // Their secrets carry their token's permissions.
    let (code, reply) = exec(&beta_secret, read("g", "x")).await;
    assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "{reply}");
    assert_eq!(exec(&alpha_secret, read("g", "bcabx")).await.0, 200);
    let mut channel = Ws::connect_with(&format!("ws://{addr}/v1/ws"), Some(&alpha_secret)).await;
    let status = sock.status().await;
    let mut both = holders(&status, "g");
    both.sort();
    let mut expected = vec![alpha_id.clone(), beta_id.clone()];
    expected.sort();
    assert_eq!(both, expected, "{status:#}");

    // `status` and `token list` show names, never values.
    let (code, tokens) = sock.send("GET", "/v1/daemon/tokens", None, Value::Null).await;
    assert_eq!(code, 200, "{tokens}");
    let names: Vec<&str> =
        tokens["ok"]["tokens"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["alpha", "beta", "gamma"]);
    let shown = format!("{tokens}{status}");
    for value in [&alpha, &beta, &gamma, &alpha_secret, &beta_secret] {
        assert!(!shown.contains(value.as_str()), "a credential is shown: {shown}");
    }
    // A client sees neither tokens nor listeners.
    let (code, own) = get(&addr, "/v1/status", Some(&beta_secret)).await;
    assert_eq!(code, 200, "{own}");
    assert_eq!(own["ok"]["status"]["tokens"], json!([]));
    assert_eq!(own["ok"]["status"]["listeners"], json!([]));
    assert!(holders(&own["ok"]["status"], "g").contains(&beta_id), "a client sees the graphs it leases: {own}");
    let (code, other) = get(&addr, "/v1/status", Some(&gamma)).await;
    assert_eq!((code, other["ok"]["status"]["graphs"].clone()), (200, json!([])), "and no others: {other}");

    // Revoking alpha ends its tenants and releases their leases ...
    let (code, reply) = sock.send("DELETE", "/v1/daemon/tokens/alpha", None, Value::Null).await;
    assert_eq!((code, reply["ok"]["reply"].as_str()), (200, Some("token_revoked")), "{reply}");
    let status = sock.status().await;
    assert_eq!(holders(&status, "g"), [beta_id.clone()], "{status:#}");
    assert!(tenant(&status, &alpha_id).is_none(), "{status:#}");
    assert_eq!(status["tokens"].as_array().unwrap().len(), 2);
    let closed = tokio::time::timeout(WAIT, async {
        loop {
            match channel.stream.next().await {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                Some(Ok(_)) => {},
            }
        }
    })
    .await;
    assert!(closed.is_ok(), "the WebSocket of a revoked token closes");
    // ... and refuses it from then on, while the others keep working.
    let (code, reply) = exec(&alpha, create("h", "x")).await;
    assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "{reply}");
    assert_eq!(post(&addr, "/v1/hello", Some(&alpha), json!({ "name": "x", "kind": "cli", "pid": 1, "protocol": 1 })).await.0, 403);
    assert_eq!(exec(&alpha_secret, json!({ "command": "list" })).await.0, 401);
    assert_eq!(exec(&beta, json!({ "command": "list" })).await.0, 200);
    assert_eq!(exec(&beta_secret, json!({ "command": "list" })).await.0, 200);
    assert_eq!(exec(&gamma, read("g", "q")).await.0, 200);
    let (code, reply) = sock.send("DELETE", "/v1/daemon/tokens/alpha", None, Value::Null).await;
    assert_eq!((code, error_kind(&reply)), (404, "not_found"), "{reply}");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_query_token_is_no_credential_and_is_never_logged() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let mut child = spawn_daemon(&store, &[]);
    let sock = Sock(store.join(".daemon.sock"));
    sock.ready().await;
    let addr = listen(&sock).await;
    let (code, issued) = sock
        .send(
            "POST",
            "/v1/daemon/tokens",
            None,
            json!({ "name": "old", "permissions": ["query"], "token": "query-token-value" }),
        )
        .await;
    assert_eq!(code, 200, "{issued}");

    // A valid token in the query string, and no header: no credential.
    let refused = tokio_tungstenite::connect_async(format!("ws://{addr}/v1/ws?token=query-token-value")).await;
    match refused {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status(), 401);
        },
        other => panic!("the query token must be refused with 401, got {:?}", other.map(|(_, r)| r.status())),
    }
    // The same token in the header still authenticates.
    let mut ws = Ws::connect_with(&format!("ws://{addr}/v1/ws"), Some("query-token-value")).await;
    ws.send(json!({ "id": 1, "command": "list" })).await;
    let (_, reply) = ws.until_id(1).await;
    assert!(reply.get("ok").is_some(), "{reply}");
    let (code, reply) = sock.send("POST", "/v1/daemon/shutdown", None, json!({ "force": true })).await;
    assert_eq!(code, 200, "{reply}");
    assert!(wait_exit(&mut child).success());

    let log = std::fs::read_to_string(store.join(".daemon.log")).unwrap();
    for leaked in ["query-token-value", "Bearer"] {
        assert!(!log.contains(leaked), "the log contains {leaked:?}: {log}");
    }
}
