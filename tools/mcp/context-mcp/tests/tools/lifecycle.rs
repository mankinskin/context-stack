//! Tool schemas and the discovery lifecycle.

use super::*;

#[tokio::test]
async fn list_tools_schemas() {
    let (_dir, config) = store();
    let client = connect(config.clone()).await;
    let tools = client.list_all_tools().await.unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    for expected in [
        "context_list_graphs",
        "context_graph_info",
        "context_create_graph",
        "context_read",
        "context_search",
        "context_vertex",
        "context_render",
        "context_execute",
        "context_help",
        "context_daemon",
        "context_open_graph",
        "context_close_graph",
    ] {
        assert!(names.contains(&expected), "missing {expected} in {names:?}");
    }
    assert!(!names.contains(&"context_delete_graph"));

    // Example arguments of 06_EXAMPLES.md §3 name only declared properties.
    let examples = [
        (
            "context_create_graph",
            json!({"graph": "repo", "texts": []}),
        ),
        (
            "context_read",
            json!({"graph": "repo", "files": ["src/lib.rs"]}),
        ),
        (
            "context_search",
            json!({"graph": "repo", "query": "fn parse_", "view": "parents", "limit": 10}),
        ),
        (
            "context_render",
            json!({"graph": "repo", "root": "impl Display for", "depth": 1}),
        ),
    ];
    for tool in &tools {
        let schema = &tool.input_schema;
        assert_eq!(
            schema.get("type"),
            Some(&json!("object")),
            "{}: {schema:?}",
            tool.name
        );
        assert!(tool.description.as_ref().is_some_and(|d| !d.is_empty()));
        if let Some((_, args)) =
            examples.iter().find(|(name, _)| *name == tool.name)
        {
            let properties = schema["properties"].as_object().unwrap();
            for key in args.as_object().unwrap().keys() {
                assert!(
                    properties.contains_key(key),
                    "{}: no property {key}",
                    tool.name
                );
            }
            for required in schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                assert!(args.get(required.as_str().unwrap()).is_some());
            }
        }
    }
    client.cancel().await.unwrap();

    let client = connect(McpConfig {
        allow_delete: true,
        ..config
    })
    .await;
    let tools = client.list_all_tools().await.unwrap();
    assert!(tools.iter().any(|t| t.name == "context_delete_graph"));
    client.cancel().await.unwrap();
}

/// The removed search views, the `width` parameter, the `stats` command
/// and `dry_run` are not in the schemas, and calls using them fail.
#[tokio::test]
async fn removed_views_and_commands_are_rejected() {
    let (_dir, config) = store();
    let client = connect(config).await;
    let tools = client.list_all_tools().await.unwrap();
    let search = tools.iter().find(|t| t.name == "context_search").unwrap();
    let schema = serde_json::to_string(&search.input_schema).unwrap();
    assert!(search.input_schema["properties"].get("width").is_none(), "{schema}");
    for removed in ["occurrences", "contexts"] {
        assert!(!schema.contains(removed), "{removed}: {schema}");
    }
    let execute = tools.iter().find(|t| t.name == "context_execute").unwrap();
    let schema = serde_json::to_string(&execute.input_schema).unwrap();
    for removed in ["\"stats\"", "dry_run", "\"occurrences\"", "\"contexts\""] {
        assert!(!schema.contains(removed), "{removed}: {schema}");
    }

    let (_, err) = call(
        &client,
        "context_create_graph",
        json!({"graph": "g", "texts": ["abcabca"]}),
    )
    .await;
    assert!(!err);
    for (tool, arguments) in [
        ("context_search", json!({"graph": "g", "query": "bca", "view": "occurrences"})),
        ("context_search", json!({"graph": "g", "query": "bca", "view": "contexts"})),
        ("context_execute", json!({"command": "stats", "graph": "g"})),
        ("context_execute", json!({"command": "search", "graph": "g", "query": "bca", "view": "contexts"})),
        (
            "context_execute",
            json!({"command": "read", "graph": "g", "inputs": [{"kind": "text", "text": "xyz"}], "dry_run": true}),
        ),
    ] {
        let (text, is_error) = call_text(&client, tool, arguments).await;
        assert!(
            is_error && (text.contains("unknown variant") || text.contains(DRY_RUN_REMOVED)),
            "{tool}: {text}"
        );
    }
    let (info, _) = call(&client, "context_graph_info", json!({"graph": "g"})).await;
    assert_eq!(info["ok"]["graph"]["input_count"], 1, "{info}");
    // Older clients send `dry_run: false` with every read: ignored.
    let (read, err) = call(
        &client,
        "context_execute",
        json!({"command": "read", "graph": "g", "inputs": [{"kind": "text", "text": "xyz"}], "dry_run": false}),
    )
    .await;
    assert!(!err, "{read}");
    let (info, _) = call(&client, "context_graph_info", json!({"graph": "g"})).await;
    assert_eq!(info["ok"]["graph"]["input_count"], 2, "{info}");
    client.cancel().await.unwrap();
}


/// A `server/discover` probe without request metadata is answered with an
/// error and leaves the connection open for the `initialize` lifecycle.
#[tokio::test(flavor = "multi_thread")]
async fn discover_probe_falls_back_to_initialize() {
    let (_dir, config) = store();
    let mut raw = RawClient::connect(config);
    let probe = raw
        .request(json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {}}))
        .await;
    assert!(probe.get("error").is_some(), "{probe}");

    let init = raw
        .request(json!({"jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "raw", "version": "0"}
        }}))
        .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "context-mcp", "{init}");
    raw.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await;

    let tools = raw
        .request(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {}}))
        .await;
    let names = tool_names(&tools);
    assert!(names.contains(&"context_help"), "{names:?}");
    assert!(!names.contains(&"context_delete_graph"), "{names:?}");

    let help = raw
        .request(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {"name": "context_help", "arguments": {}}}))
        .await;
    assert!(help["result"]["isError"] != true, "{help}");
}

/// The 2026-07-28 lifecycle: discovery, then tool calls without
/// `initialize`, each carrying the request metadata.
#[tokio::test(flavor = "multi_thread")]
async fn discover_lifecycle() {
    let (_dir, config) = store();
    let mut raw = RawClient::connect(config);
    let meta = lifecycle_meta();
    let discover = raw
        .request(json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover",
            "params": {"_meta": meta}}))
        .await;
    let result = &discover["result"];
    assert!(
        result["supportedVersions"]
            .as_array()
            .is_some_and(|versions| versions.contains(&json!("2026-07-28"))),
        "{discover}"
    );
    assert!(result["capabilities"]["tools"].is_object(), "{discover}");
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "context-mcp",
        "{discover}"
    );

    let tools = raw
        .request(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list",
            "params": {"_meta": meta}}))
        .await;
    assert!(tool_names(&tools).contains(&"context_help"), "{tools}");

    let help = raw
        .request(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "context_help", "arguments": {}, "_meta": meta}}))
        .await;
    assert!(help["result"]["isError"] != true, "{help}");
}

/// Overwriting a graph deletes data: refused without `--allow-delete`
/// whatever the backend (moved from the CLI's MCP proxy suite).
#[tokio::test]
async fn overwriting_a_graph_needs_allow_delete() {
    let (_dir, config) = store();
    let client = connect(config.clone()).await;
    let (_, is_error) = call(&client, "context_create_graph", json!({"graph": "g", "texts": ["abc"]})).await;
    assert!(!is_error);
    let overwrite = json!({"graph": "g", "texts": ["xyz"], "overwrite": true});
    let (refused, is_error) = call(&client, "context_create_graph", overwrite.clone()).await;
    assert!(is_error);
    assert_eq!(refused["error"]["kind"], "forbidden", "{refused}");
    client.cancel().await.unwrap();

    let client = connect(McpConfig {
        allow_delete: true,
        ..config
    })
    .await;
    let (created, is_error) = call(&client, "context_create_graph", overwrite).await;
    assert!(!is_error, "{created}");
    client.cancel().await.unwrap();
}
