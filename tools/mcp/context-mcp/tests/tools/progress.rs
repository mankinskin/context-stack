//! Progress notifications.

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn read_progress_notifications() {
    let (dir, config) = store();
    let docs = dir.path().join("docs");
    fs::create_dir_all(&docs).unwrap();
    let text = "the quick brown fox jumps over the lazy dog. ".repeat(80);
    let chars = text.chars().count();
    fs::write(docs.join("a.txt"), &text).unwrap();
    let handler = ProgressClient::default();
    let client = connect_with(
        McpConfig {
            allow_fs: Some(docs),
            ..config
        },
        handler.clone(),
    )
    .await;
    for (graph, arguments) in [
        ("texts", json!({"graph": "texts", "texts": [text], "create": true})),
        ("files", json!({"graph": "files", "files": ["a.txt"], "create": true})),
    ] {
        let (read, err, token) =
            call_with_progress(&client, "context_read", arguments).await;
        assert!(!err, "{graph}: {read}");
        let read: Value = serde_json::from_str(&read).unwrap();
        assert_eq!(read["ok"]["read"]["inputs"][0]["chars"], chars);
        assert_progress(&handler.settled(&token).await, chars);
    }

    // A tiny input still returns (and reports at least its saving).
    let (read, err, token) = call_with_progress(
        &client,
        "context_create_graph",
        json!({"graph": "tiny", "texts": ["ab"]}),
    )
    .await;
    assert!(!err, "{read}");
    assert_progress(&handler.settled(&token).await, 2);

    // context_execute observes reads and keeps the caller's id.
    let (read, err, token) = call_with_progress(
        &client,
        "context_execute",
        json!({"id": 9, "command": "read", "graph": "tiny", "inputs": [{"kind": "text", "text": "cd"}]}),
    )
    .await;
    assert!(!err, "{read}");
    assert!(read.starts_with(r#"{"id":9,"#), "{read}");
    assert_progress(&handler.settled(&token).await, 2);

    client.cancel().await.unwrap();
}

/// On the wire: progress notifications only with a progress token, and
/// all of them before the result.
#[tokio::test(flavor = "multi_thread")]
async fn progress_on_the_wire() {
    let (_dir, config) = store();
    let mut raw = RawClient::connect(config);
    let init = raw
        .request(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "raw", "version": "0"}
        }}))
        .await;
    assert!(init.get("result").is_some(), "{init}");
    raw.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await;

    let text = "the quick brown fox jumps over the lazy dog. ".repeat(80);
    for (id, meta) in [(2, None), (3, Some(json!({"progressToken": "p"})))] {
        let mut params = json!({
            "name": "context_read",
            "arguments": {"graph": format!("g{id}"), "texts": [text], "create": true}
        });
        if let Some(meta) = &meta {
            params["_meta"] = meta.clone();
        }
        raw.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params}))
            .await;
        let mut progress = 0;
        loop {
            let message = raw.recv().await;
            if message["id"] == id {
                assert!(message["result"]["isError"] != true, "{message}");
                break;
            }
            assert_eq!(message["method"], "notifications/progress", "{message}");
            assert_eq!(message["params"]["progressToken"], "p");
            progress += 1;
        }
        assert_eq!(progress > 0, meta.is_some(), "request {id}: {progress}");
        let after =
            tokio::time::timeout(Duration::from_millis(400), raw.lines.next_line())
                .await;
        assert!(after.is_err(), "request {id}: message after the result: {after:?}");
    }
}
