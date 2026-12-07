//! The lifetime of MCP sessions.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ending_a_session_releases_its_leases_at_once() {
    let harness = Harness::start().await;
    let mut raw = Raw::new(harness.url(), None);
    // On the store socket: no token.
    raw.url = "http://localhost/v1/mcp".into();
    let socket_http = reqwest::Client::builder().unix_socket(harness.sock.0.clone()).build().unwrap();
    raw.http = socket_http;
    assert_eq!(raw.initialize().await.status, StatusCode::OK);
    raw.tool("context_create_graph", json!({ "graph": "g", "texts": ["abc"] })).await;
    let (opened, is_error) = raw.tool("context_open_graph", json!({ "graph": "g", "mode": "exclusive" })).await;
    assert!(!is_error, "{opened}");
    let status = harness.sock.status().await;
    assert_eq!(lease_count(&status, "g"), 1, "{status}");
    assert_eq!(mcp_tenants(&status).len(), 1);

    assert_eq!(raw.delete().await, StatusCode::ACCEPTED);
    // At once: no polling.
    let status = harness.sock.status().await;
    assert_eq!(lease_count(&status, "g"), 0, "{status}");
    assert!(mcp_tenants(&status).is_empty(), "{status}");

    // The ended session is unknown, for every method; a new one works.
    assert_eq!(raw.rpc("tools/list", json!({})).await.status, StatusCode::NOT_FOUND);
    assert_eq!(raw.delete().await, StatusCode::NOT_FOUND);
    let response = raw
        .request(reqwest::Method::GET)
        .header("accept", "text/event-stream")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(raw.initialize().await.status, StatusCode::OK);
    assert_eq!(raw.rpc("tools/list", json!({})).await.status, StatusCode::OK);

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_session_without_a_stream_ends_and_the_next_request_gets_404() {
    let harness = Harness::start_with(short_lease_idle()).await;
    let token = harness.sock.issue("agent", &["query", "write"]).await;
    let mut raw = Raw::new(harness.url(), Some(&token));
    assert_eq!(raw.initialize().await.status, StatusCode::OK);
    raw.tool("context_create_graph", json!({ "graph": "g", "texts": ["abc"] })).await;
    let old = raw.session.clone().unwrap();
    assert_eq!(mcp_tenants(&harness.sock.status().await).len(), 1);

    // With no stream and no requests the session ends after `lease-idle`.
    harness.sock.status_until(WAIT, |status| mcp_tenants(status).is_empty()).await;
    assert_eq!(raw.rpc("tools/list", json!({})).await.status, StatusCode::NOT_FOUND);

    // A new initialize works.
    assert_eq!(raw.initialize().await.status, StatusCode::OK);
    assert_ne!(raw.session.as_deref(), Some(old.as_str()));
    let (found, is_error) = raw.tool("context_search", json!({ "graph": "g", "query": "abc" })).await;
    assert!(!is_error, "{found}");

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_open_stream_keeps_the_session_and_its_pinned_lease_alive() {
    let timing = short_lease_idle();
    let lease_idle = timing.lease_idle;
    let harness = Harness::start_with(timing).await;
    let token = harness.sock.issue("agent", &["query", "write"]).await;
    let mut raw = Raw::new(harness.url(), Some(&token));
    assert_eq!(raw.initialize().await.status, StatusCode::OK);
    raw.tool("context_create_graph", json!({ "graph": "g", "texts": ["abc"] })).await;
    let stream = raw.stream().await;
    let (opened, is_error) = raw.tool("context_open_graph", json!({ "graph": "g" })).await;
    assert!(!is_error, "{opened}");

    // Several times `lease-idle` without a request.
    tokio::time::sleep(lease_idle * 4).await;
    let status = harness.sock.status().await;
    assert_eq!(mcp_tenants(&status).len(), 1, "{status}");
    assert_eq!(mcp_tenants(&status)[0]["channel_open"], true, "{status}");
    assert_eq!(lease_count(&status, "g"), 1, "{status}");
    let (found, is_error) = raw.tool("context_search", json!({ "graph": "g", "query": "abc" })).await;
    assert!(!is_error, "{found}");

    // Closing the stream returns the session to the idle rule.
    drop(stream);
    let status = harness.sock.status_until(WAIT, |status| mcp_tenants(status).is_empty()).await;
    assert_eq!(lease_count(&status, "g"), 0, "{status}");
    assert_eq!(raw.rpc("tools/list", json!({})).await.status, StatusCode::NOT_FOUND);

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_exits_with_open_streams() {
    let harness = Harness::start().await;
    let token = harness.sock.issue("agent", &["query"]).await;
    let mut raw = Raw::new(harness.url(), Some(&token));
    raw.initialize().await;
    let mut stream = raw.stream().await;
    harness.stop().await;
    // The stream ended with the daemon.
    let ended = tokio::time::timeout(WAIT, async {
        while stream.chunk().await.ok().flatten().is_some() {}
    })
    .await;
    assert!(ended.is_ok(), "the stream outlived the daemon");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reconnected_stream_keeps_the_tenants_channel_and_its_lease() {
    let timing = short_lease_idle();
    let lease_idle = timing.lease_idle;
    let harness = Harness::start_with(timing).await;
    let token = harness.sock.issue("agent", &["query", "write"]).await;
    let mut raw = Raw::new(harness.url(), Some(&token));
    assert_eq!(raw.initialize().await.status, StatusCode::OK);
    raw.tool("context_create_graph", json!({ "graph": "g", "texts": ["abc"] })).await;
    let first = raw.stream().await;
    let (opened, is_error) = raw.tool("context_open_graph", json!({ "graph": "g" })).await;
    assert!(!is_error, "{opened}");

    // The priming event is `id: 0`: what a client sends after a drop.
    drop(first);
    let second = raw.resume("0").await;

    for _ in 0..4 {
        tokio::time::sleep(lease_idle).await;
        let status = harness.sock.status().await;
        assert_eq!(mcp_tenants(&status).len(), 1, "{status}");
        assert_eq!(mcp_tenants(&status)[0]["channel_open"], true, "{status}");
        assert_eq!(lease_count(&status, "g"), 1, "{status}");
    }

    // A second reconnect while the first is still open: the old stream
    // closing does not close the new channel.
    let third = raw.resume("0").await;
    drop(second);
    tokio::time::sleep(lease_idle * 3).await;
    let status = harness.sock.status().await;
    assert_eq!(mcp_tenants(&status)[0]["channel_open"], true, "{status}");
    assert_eq!(lease_count(&status, "g"), 1, "{status}");

    assert_eq!(raw.delete().await, StatusCode::ACCEPTED);
    let status = harness.sock.status().await;
    assert_eq!(lease_count(&status, "g"), 0, "{status}");
    assert!(mcp_tenants(&status).is_empty(), "{status}");
    drop(third);

    harness.stop().await;
}
