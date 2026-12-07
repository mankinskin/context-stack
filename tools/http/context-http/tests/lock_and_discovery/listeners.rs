//! Public listeners.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn anonymous_requests_take_no_lasting_lease() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    let addr = listen(&sock).await;
    let token = issue(&sock, "anon", &["query", "write"]).await;
    let (code, reply) = sock.execute(None, create("g", "abcabc")).await;
    assert_eq!(code, 200, "{reply}");

    let by_tcp = curl(vec![
        "-H".into(),
        format!("Authorization: Bearer {token}"),
        format!("http://{addr}/v1/graphs/g/search?q=abc"),
    ])
    .await;
    assert_eq!(by_tcp.0, 200, "{:?}", by_tcp.1);
    assert!(by_tcp.1.get("ok").is_some(), "{:?}", by_tcp.1);
    let by_socket = curl(vec![
        "--unix-socket".into(),
        sock.0.display().to_string(),
        "http://localhost/v1/graphs/g/search?q=abc".into(),
    ])
    .await;
    assert_eq!(by_socket.0, 200, "{:?}", by_socket.1);
    assert_eq!(by_socket.1["ok"], by_tcp.1["ok"]);
    // No lease is left behind, nor any tenant.
    let status = sock.status().await;
    assert_eq!(holders(&status, "g"), Vec::<String>::new(), "{status:#}");
    assert_eq!(status["tenants"], json!([]));

    // An anonymous request cannot take an exclusive or pinned lease ...
    for mode in ["exclusive", "shared"] {
        let (code, reply) = post(&addr, "/v1/leases", Some(&token), json!({ "graph": "g", "mode": mode })).await;
        assert!(code >= 400, "an anonymous {mode} lease was granted: {reply}");
        let (code, reply) = sock.send("POST", "/v1/leases", None, json!({ "graph": "g", "mode": mode })).await;
        assert!(code >= 400, "an anonymous {mode} lease was granted: {reply}");
    }
    assert_eq!(holders(&sock.status().await, "g"), Vec::<String>::new());
    // ... but its `close` works.
    let (code, reply) = post(&addr, "/v1/graphs/g/close", Some(&token), json!({})).await;
    assert_eq!((code, reply["ok"]["reply"].as_str()), (200, Some("closed")), "{reply}");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewer_sees_other_tenants_reads_through_the_subprotocol() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    let addr = listen(&sock).await;
    let token = issue(&sock, "viewer", &["query"]).await;
    let (code, reply) = sock.execute(None, create("g", "abcabc")).await;
    assert_eq!(code, 200, "{reply}");

    // A browser registers as a viewer, leases the graph and opens its
    // event channel with the tenant secret in the subprotocol only.
    let (secret, viewer_id) = hello_tcp(&addr, &token, "browser", "viewer").await;
    let (code, reply) = post(&addr, "/v1/leases", Some(&secret), json!({ "graph": "g", "mode": "shared" })).await;
    assert_eq!(code, 200, "{reply}");
    let subprotocol = |credential: &str| {
        let mut request = format!("ws://{addr}/v1/ws").into_client_request().unwrap();
        request
            .headers_mut()
            .insert("sec-websocket-protocol", format!("context.v1, context.bearer.{credential}").parse().unwrap());
        request
    };
    let (stream, response) = tokio_tungstenite::connect_async(subprotocol(&secret)).await.expect("ws connects");
    assert_eq!(response.headers()["sec-websocket-protocol"], "context.v1");
    assert!(!format!("{:?}", response.headers()).contains(&secret), "the credential is not echoed");
    let mut viewer = Ws { stream };
    sock.status_until(WAIT, |status| tenant(status, &viewer_id).is_some_and(|t| t["channel_open"] == true)).await;

    // Another tenant (an MCP server on the socket) reads. Its secret is
    // bound to the socket: a public listener does not know it.
    let (mcp, _) = sock.hello("mcp").await;
    assert_eq!(get(&addr, "/v1/graphs", Some(&mcp)).await.0, 401);
    let (code, reply) = sock.execute(Some(&mcp), read("g", "bcabx")).await;
    assert_eq!(code, 200, "{reply}");
    let changed = tokio::time::timeout(WAIT, async {
        loop {
            let event = viewer.recv().await;
            if event["event"] == "graph_changed" {
                return event;
            }
        }
    })
    .await
    .expect("the viewer receives graph_changed");
    assert_eq!(changed["graph"], "g", "{changed}");

    // A token in the subprotocol authenticates an anonymous WebSocket too.
    let (stream, _) = tokio_tungstenite::connect_async(subprotocol(&token)).await.expect("ws connects");
    let mut anonymous = Ws { stream };
    anonymous.send(json!({ "id": 1, "command": "list" })).await;
    let (_, reply) = anonymous.until_id(1).await;
    assert!(reply.get("ok").is_some(), "{reply}");
    // No credential, or a wrong one, is refused.
    assert!(tokio_tungstenite::connect_async(format!("ws://{addr}/v1/ws")).await.is_err());
    assert!(tokio_tungstenite::connect_async(subprotocol("wrong")).await.is_err());
    daemon.stop().await;
}
