//! The names of MCP tenants.

use super::*;

/// Names of the `/v1/mcp` tenants in `status`.
fn mcp_names(status: &Value) -> Vec<String> {
    tenant_names(status, Some("mcp-http"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tenants_are_named_after_the_client_and_waits_report_the_name() {
    let harness = Harness::start().await;
    let token = harness.sock.issue("laptop", &["query", "write"]).await;
    let mut code = Raw::new(harness.url(), Some(&token));
    assert_eq!(code.initialize_as(json!("Visual Studio Code")).await.status, StatusCode::OK);
    let status = harness.sock.status().await;
    assert_eq!(mcp_names(&status), ["laptop:Visual Studio Code"], "{status}");

    let (created, is_error) = code.tool("context_create_graph", json!({ "graph": "g", "texts": ["abc"] })).await;
    assert!(!is_error, "{created}");
    let (opened, is_error) = code.tool("context_open_graph", json!({ "graph": "g", "mode": "exclusive" })).await;
    assert!(!is_error, "{opened}");
    let (status, reply) = harness.sock.send("POST", "/v1/daemon/shutdown", json!({})).await;
    assert_eq!(status, 409, "{reply}");
    assert_eq!(reply["error"]["holder"]["tenant"], "laptop:Visual Studio Code", "{reply}");
    let message = reply["error"]["message"].as_str().unwrap();
    assert!(message.contains("mcp-http:laptop:Visual Studio Code"), "{reply}");
    assert!(!message.contains("mcp-http:mcp-http"), "{reply}");

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_names_are_cleaned_and_limited() {
    let harness = Harness::start().await;
    let token = harness.sock.issue("laptop", &["query"]).await;
    let long = "x".repeat(200);
    let mut raws = Vec::new();
    for name in ["bad\u{0}na\nme\u{7f}é✓", "\u{1}é", long.as_str()] {
        let mut raw = Raw::new(harness.url(), Some(&token));
        assert_eq!(raw.initialize_as(json!(name)).await.status, StatusCode::OK);
        raws.push(raw);
    }
    // Only the client part is limited; a long token name is never cut.
    let long_token = "t".repeat(60);
    let other = harness.sock.issue(&long_token, &["query"]).await;
    let mut raw = Raw::new(harness.url(), Some(&other));
    assert_eq!(raw.initialize_as(json!("Claude Desktop")).await.status, StatusCode::OK);
    raws.push(raw);
    let status = harness.sock.status().await;
    let mut names = mcp_names(&status);
    names.sort();
    // An empty cleaned name keeps the name of the registration.
    let mut expected = vec![
        "laptop".to_string(),
        "laptop:badname".to_string(),
        format!("laptop:{}", "x".repeat(64)),
        format!("{long_token}:Claude Desktop"),
    ];
    expected.sort();
    assert_eq!(names, expected, "{status}");

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_and_holder_texts_name_the_kind_once() {
    let harness = Harness::start().await;
    let token = harness.sock.issue("laptop", &["query", "write"]).await;
    let mut code = Raw::new(harness.url(), Some(&token));
    assert_eq!(code.initialize_as(json!("Visual Studio Code")).await.status, StatusCode::OK);
    // Without a token (on the socket) the name is the client's alone.
    let mut agent = Raw::new("http://localhost/v1/mcp".into(), None);
    agent.http = reqwest::Client::builder().unix_socket(harness.sock.0.clone()).build().unwrap();
    assert_eq!(agent.initialize_as(json!("agent")).await.status, StatusCode::OK);
    let status = harness.sock.status().await;
    let mut texts = mcp_holder_texts(&status);
    texts.sort();
    assert_eq!(texts, ["mcp-http:agent", "mcp-http:laptop:Visual Studio Code"], "{status}");

    let (created, is_error) = code.tool("context_create_graph", json!({ "graph": "g", "texts": ["abc"] })).await;
    assert!(!is_error, "{created}");
    let (opened, is_error) = code.tool("context_open_graph", json!({ "graph": "g", "mode": "exclusive" })).await;
    assert!(!is_error, "{opened}");
    let (_, reply) = harness.sock.send("POST", "/v1/daemon/shutdown", json!({})).await;
    let holder: context_api::WaitHolder = serde_json::from_value(reply["error"]["holder"].clone()).unwrap();
    assert_eq!(context_api::holder_text(&holder), "mcp-http:laptop:Visual Studio Code", "{reply}");

    harness.stop().await;
}
