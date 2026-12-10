//! The output budget and the `execute` escape hatch.

use super::*;

#[tokio::test]
async fn output_budget() {
    let (_dir, config) = store();
    let client = connect(McpConfig {
        max_output: 2048,
        ..config
    })
    .await;
    let texts: Vec<String> = (0..400).map(|i| format!("input {i}")).collect();
    let (_, err) = call(
        &client,
        "context_create_graph",
        json!({"graph": "rep", "texts": texts}),
    )
    .await;
    assert!(!err);
    let (text, err) = call_text(
        &client,
        "context_execute",
        json!({"command": "inputs", "graph": "rep"}),
    )
    .await;
    assert!(!err, "{text}");
    assert!(text.len() <= 2048, "{} bytes", text.len());
    let value: Value = serde_json::from_str(&text).expect("valid JSON");
    assert_eq!(value["truncated_output"], true);
    assert!(value["truncated_hint"].is_string());
    assert_eq!(value["truncated_items"]["/ok/inputs/items"]["total"], 400);
    let kept = value["ok"]["inputs"]["items"].as_array().unwrap().len();
    assert!(kept > 0 && kept < 400, "kept {kept}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn full_labels_within_the_output_budget() {
    let (_dir, config) = store();
    let client = connect(McpConfig {
        max_output: 2048,
        ..config
    })
    .await;
    let long: String = (0..400).map(|i| format!("w{i} ")).collect();
    let (read, err) = call(
        &client,
        "context_create_graph",
        json!({"graph": "long", "texts": [long, "short text"]}),
    )
    .await;
    assert!(!err, "{read}");
    let index = read["ok"]["read"]["inputs"][1]["token"]["index"].clone();
    let (value, err) = call(
        &client,
        "context_vertex",
        json!({"graph": "long", "vertex": format!("#{index}"), "label_width": "full"}),
    )
    .await;
    assert!(!err, "{value}");
    assert_eq!(value["ok"]["vertex"]["token"]["label"], "short text");
    let (value, err) = call(
        &client,
        "context_vertex",
        json!({"graph": "long", "vertex": format!("#{index}"), "span": {"start": 6, "end": 10}}),
    )
    .await;
    assert!(!err, "{value}");
    assert_eq!(value["ok"]["vertex"]["token"]["label"], "text");
    let index = read["ok"]["read"]["inputs"][0]["token"]["index"].clone();
    let (text, err) = call_text(
        &client,
        "context_vertex",
        json!({"graph": "long", "vertex": format!("#{index}"), "label_width": "full"}),
    )
    .await;
    assert!(!err, "{text}");
    assert!(text.len() <= 2048, "{} bytes", text.len());
    let value: Value = serde_json::from_str(&text).expect("valid JSON");
    assert_eq!(value["truncated_output"], true);
    let token = &value["ok"]["vertex"]["token"];
    let label = token["label"].as_str().unwrap();
    assert!(label.len() > 100 && long.starts_with(label), "{label}");
    assert_eq!(token["label_truncated"], true);
    assert_eq!(
        value["truncated_items"]["/ok/vertex/token/label"]["total_bytes"],
        long.len()
    );
    // Every label of the search path is shortened as needed.
    let (text, err) = call_text(
        &client,
        "context_search",
        json!({"graph": "long", "query": "w120 w121 w122", "view": "path", "label_width": "full"}),
    )
    .await;
    assert!(!err, "{text}");
    assert!(text.len() <= 2048, "{} bytes", text.len());
    let value: Value = serde_json::from_str(&text).expect("valid JSON");
    assert!(value["ok"]["search"]["path"].is_object(), "{text}");
    assert_eq!(value["truncated_output"], true);
    assert_eq!(value["ok"]["search"]["path"]["root"]["label_truncated"], true);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn execute_escape_hatch() {
    let (_dir, config) = store();
    let client = connect(config).await;
    let reference_dir = tempfile::tempdir().unwrap();
    context_telemetry::test::init();
    let reference = Graphs::new(GraphsConfig::new(reference_dir.path()));

    let script = [
        json!({"id": 1, "command": "create", "graph": "g", "inputs": [
            {"kind": "text", "text": "abcabca"}, {"kind": "text", "text": "bcab"}]}),
        json!({"id": 2, "command": "search", "graph": "g", "query": "bca", "view": "parents"}),
        json!({"id": 3, "command": "search", "graph": "g", "query": "ca", "view": "path"}),
        json!({"id": 4, "command": "vertex", "graph": "g", "vertex": {"text": "bc"}}),
        json!({"id": 5, "command": "render", "graph": "g", "format": "dot"}),
        json!({"id": 6, "command": "info", "graph": "missing"}),
    ];
    for request in script {
        let (text, is_error) =
            call_text(&client, "context_execute", request.clone()).await;
        let expected = reference.execute(
            serde_json::from_value::<Request>(request.clone()).unwrap(),
        );
        assert_eq!(is_error, !expected.is_ok());
        if request["command"] == "create" {
            // Paths and timestamps differ between the stores.
            assert!(!is_error, "{text}");
            continue;
        }
        assert_eq!(
            text,
            serde_json::to_string(&expected).unwrap(),
            "request {request}"
        );
    }

    // MCP policies apply to raw requests too.
    let (denied, err) = call(
        &client,
        "context_execute",
        json!({"id": 7, "command": "delete", "graph": "g"}),
    )
    .await;
    assert!(err);
    assert_eq!(denied["error"]["kind"], "forbidden");
    assert_eq!(denied["id"], 7);
    let (denied, err) = call(
        &client,
        "context_execute",
        json!({"command": "info", "graph": "../elsewhere/x.ctx"}),
    )
    .await;
    assert!(err);
    assert_eq!(denied["error"]["kind"], "forbidden");
    client.cancel().await.unwrap();
}
