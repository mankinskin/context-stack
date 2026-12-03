//! In-process tests: an rmcp client talks to the server over a duplex pipe.

use std::{
    fs,
    sync::{
        Arc,
        Mutex,
    },
    time::Duration,
};

use context_api::{
    DaemonMode,
    Request,
    command::DRY_RUN_REMOVED,
    Session,
    SessionConfig,
};
use context_mcp::{
    ContextServer,
    McpConfig,
};
use rmcp::{
    ClientHandler,
    Peer,
    RoleClient,
    ServiceExt,
    model::{
        CallToolRequestParams,
        ClientRequest,
        ProgressNotificationParam,
        ProgressToken,
        ServerResult,
    },
    service::{
        NotificationContext,
        PeerRequestOptions,
        RunningService,
    },
};
use serde_json::{
    Value,
    json,
};
use tokio::io::{
    AsyncBufReadExt,
    AsyncWriteExt,
    BufReader,
    DuplexStream,
    Lines,
    ReadHalf,
    WriteHalf,
};

type Client = RunningService<RoleClient, ()>;

async fn connect(config: McpConfig) -> Client {
    connect_with(config, ()).await
}

async fn connect_with<C: ClientHandler>(
    config: McpConfig,
    client: C,
) -> RunningService<RoleClient, C> {
    let (server_io, client_io) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let service = ContextServer::new(config)
            .serve(server_io)
            .await
            .expect("server starts");
        let _ = service.waiting().await;
    });
    client.serve(client_io).await.expect("client connects")
}

/// A client collecting the progress notifications it receives.
#[derive(Clone, Default)]
struct ProgressClient {
    received: Arc<Mutex<Vec<ProgressNotificationParam>>>,
}

impl ClientHandler for ProgressClient {
    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.received.lock().unwrap().push(params);
    }
}

impl ProgressClient {
    /// The notifications of `token`, once they stopped arriving: rmcp runs
    /// `on_progress` in independent tasks, so some may land after the result.
    async fn settled(
        &self,
        token: &ProgressToken,
    ) -> Vec<ProgressNotificationParam> {
        let mut seen = usize::MAX;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let count = self.received.lock().unwrap().len();
            if count == seen && count > 0 {
                break;
            }
            seen = count;
        }
        self.received
            .lock()
            .unwrap()
            .iter()
            .filter(|param| &param.progress_token == token)
            .cloned()
            .collect()
    }
}

/// Strictly increasing progress, `total` = chars + 1, ending with the saving
/// notification.
fn assert_progress(
    received: &[ProgressNotificationParam],
    chars: usize,
) {
    assert!(!received.is_empty(), "no progress notifications");
    let mut progress: Vec<f64> =
        received.iter().map(|param| param.progress).collect();
    // Handlers may run out of order; the values themselves are unique.
    progress.sort_by(f64::total_cmp);
    progress.dedup();
    assert_eq!(progress.len(), received.len(), "repeated progress: {received:?}");
    let total = (chars + 1) as f64;
    for param in received {
        assert_eq!(param.total, Some(total), "{param:?}");
    }
    let saving = received
        .iter()
        .find(|param| param.progress == total)
        .unwrap_or_else(|| panic!("no saving notification: {received:?}"));
    assert_eq!(saving.message.as_deref(), Some("saving graph"));
    assert_eq!(progress.last(), Some(&total));
}

/// Call a tool; the parsed JSON text and the `is_error` flag.
async fn call(
    client: &Client,
    tool: &str,
    arguments: Value,
) -> (Value, bool) {
    let (text, is_error) = call_text(client, tool, arguments).await;
    let value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{tool}: invalid JSON ({e}): {text}"));
    (value, is_error)
}

/// A tool call and the progress token the rmcp client generated for it
/// (it sets one in every request's `_meta`).
async fn call_with_progress(
    client: &Peer<RoleClient>,
    tool: &str,
    arguments: Value,
) -> (String, bool, ProgressToken) {
    let Value::Object(arguments) = arguments else {
        panic!("arguments must be an object")
    };
    let request = ClientRequest::CallToolRequest(rmcp::model::Request::new(
        CallToolRequestParams::new(tool.to_string()).with_arguments(arguments),
    ));
    let handle = client
        .send_request_with_option(request, PeerRequestOptions::no_options())
        .await
        .unwrap_or_else(|e| panic!("{tool}: protocol error {e}"));
    let token = handle.progress_token.clone();
    let ServerResult::CallToolResult(result) = handle
        .await_response()
        .await
        .unwrap_or_else(|e| panic!("{tool}: protocol error {e}"))
    else {
        panic!("{tool}: unexpected response")
    };
    let text = result.content[0]
        .as_text()
        .expect("text content")
        .text
        .clone();
    (text, result.is_error == Some(true), token)
}

async fn call_text(
    client: &Client,
    tool: &str,
    arguments: Value,
) -> (String, bool) {
    let Value::Object(arguments) = arguments else {
        panic!("arguments must be an object")
    };
    let result = client
        .call_tool(CallToolRequestParams::new(tool.to_string()).with_arguments(arguments))
        .await
        .unwrap_or_else(|e| panic!("{tool}: protocol error {e}"));
    let text = result.content[0]
        .as_text()
        .expect("text content")
        .text
        .clone();
    (text, result.is_error == Some(true))
}

fn store() -> (tempfile::TempDir, McpConfig) {
    let dir = tempfile::tempdir().unwrap();
    // The tool tests run in process; the daemon modes have their own tests.
    let config = McpConfig {
        daemon: DaemonMode::Off,
        ..McpConfig::new(dir.path().join("store"))
    };
    (dir, config)
}

/// Overlapping char offsets of `query` in `text`.
fn brute_force(
    text: &str,
    query: &str,
) -> Vec<usize> {
    let chars: Vec<char> = text.chars().collect();
    let query: Vec<char> = query.chars().collect();
    (0..chars.len())
        .filter(|&i| chars[i..].starts_with(&query))
        .collect()
}

fn input_ids(read: &Value) -> Vec<u64> {
    read["ok"]["read"]["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|input| input["id"].as_u64().unwrap())
        .collect()
}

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

#[tokio::test]
async fn create_read_search() {
    let (_dir, config) = store();
    let client = connect(config).await;
    let first = ["abcabca", "bcab"];
    let more = ["cabcab\nbca", "xbcay"];

    let (created, err) = call(
        &client,
        "context_create_graph",
        json!({"graph": "demo", "texts": first}),
    )
    .await;
    assert!(!err, "{created}");
    let (read, err) = call(
        &client,
        "context_read",
        json!({"graph": "demo", "texts": more}),
    )
    .await;
    assert!(!err, "{read}");
    let ids: Vec<u64> = input_ids(&created)
        .into_iter()
        .chain(input_ids(&read))
        .collect();
    let texts: Vec<&str> = first.iter().chain(&more).copied().collect();
    assert_eq!(ids.len(), texts.len());

    for query in ["bca", "ab", "c", "abcab", "zz"] {
        let (found, err) = call(
            &client,
            "context_search",
            json!({"graph": "demo", "query": query}),
        )
        .await;
        assert!(!err, "{found}");
        let occurs = texts.iter().any(|text| !brute_force(text, query).is_empty());
        let kind = found["ok"]["search"]["outcome"]["kind"].as_str().unwrap();
        assert_eq!(
            occurs,
            kind == "vertex" || kind == "in_host",
            "query {query:?}: {found}"
        );
    }

    let (summary, err) = call(
        &client,
        "context_search",
        json!({"graph": "demo", "query": "bca"}),
    )
    .await;
    assert!(!err);
    assert!(summary["ok"]["search"]["outcome"]["kind"].is_string());
    let (vertex, err) = call(
        &client,
        "context_vertex",
        json!({"graph": "demo", "vertex": "#0"}),
    )
    .await;
    assert!(!err, "{vertex}");
    assert_eq!(vertex["ok"]["vertex"]["token"]["index"], 0);
    let (missing, err) = call(
        &client,
        "context_search",
        json!({"graph": "nope", "query": "a"}),
    )
    .await;
    assert!(err);
    assert_eq!(missing["error"]["kind"], "not_found");
    assert!(
        missing["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("context_create_graph")
    );
    client.cancel().await.unwrap();
}

/// Deterministic pseudo-random text.
fn noise(
    seed: u64,
    len: usize,
) -> String {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (b'a' + ((state >> 33) % 6) as u8) as char
        })
        .collect()
}

#[tokio::test]
async fn render_cap() {
    let (_dir, config) = store();
    let client = connect(config).await;
    let texts: Vec<String> = (0..6).map(|seed| noise(seed, 200)).collect();
    let (_, err) = call(
        &client,
        "context_create_graph",
        json!({"graph": "big", "texts": texts}),
    )
    .await;
    assert!(!err);
    let (info, _) =
        call(&client, "context_graph_info", json!({"graph": "big"})).await;
    let vertices = info["ok"]["graph"]["vertex_count"]
        .as_u64()
        .unwrap();
    assert!(vertices > 200, "graph too small for the test: {vertices}");

    let (render, err) =
        call(&client, "context_render", json!({"graph": "big"})).await;
    assert!(err, "{render}");
    assert_eq!(render["error"]["kind"], "too_large");
    assert!(render["error"]["hint"].as_str().unwrap().contains("root"));

    // A small subgraph renders.
    let (render, err) = call(
        &client,
        "context_render",
        json!({"graph": "big", "root": "#0", "depth": 1}),
    )
    .await;
    assert!(!err, "{render}");
    assert!(render["ok"]["render"]["text"].as_str().is_some());
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn files_require_allow_fs() {
    let (dir, config) = store();
    let docs = dir.path().join("docs");
    fs::create_dir_all(&docs).unwrap();
    fs::write(docs.join("a.txt"), "hello world").unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("b.txt"), "secret").unwrap();

    let client = connect(config.clone()).await;
    let (refused, err) = call(
        &client,
        "context_read",
        json!({"graph": "g", "files": [docs.join("a.txt")], "create": true}),
    )
    .await;
    assert!(err);
    assert_eq!(refused["error"]["kind"], "forbidden");
    client.cancel().await.unwrap();

    let client = connect(McpConfig {
        allow_fs: Some(docs.clone()),
        ..config
    })
    .await;
    let (read, err) = call(
        &client,
        "context_read",
        json!({"graph": "g", "files": ["a.txt"], "create": true}),
    )
    .await;
    assert!(!err, "{read}");
    assert_eq!(read["ok"]["read"]["inputs"][0]["chars"], 11);
    let (refused, err) = call(
        &client,
        "context_read",
        json!({"graph": "g", "files": [outside.path().join("b.txt")]}),
    )
    .await;
    assert!(err);
    assert_eq!(refused["error"]["kind"], "forbidden");
    client.cancel().await.unwrap();
}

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
    let reference = Session::new(SessionConfig::new(reference_dir.path()));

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

/// Newline-delimited JSON-RPC over a duplex pipe to an in-process server.
struct RawClient {
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    write: WriteHalf<DuplexStream>,
}

impl RawClient {
    fn connect(config: McpConfig) -> Self {
        let (server_io, client_io) = tokio::io::duplex(1 << 20);
        tokio::spawn(async move {
            let service = ContextServer::new(config)
                .serve(server_io)
                .await
                .expect("server starts");
            let _ = service.waiting().await;
        });
        let (read, write) = tokio::io::split(client_io);
        Self {
            lines: BufReader::new(read).lines(),
            write,
        }
    }

    async fn send(
        &mut self,
        message: Value,
    ) {
        self.write
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn recv(&mut self) -> Value {
        let line =
            tokio::time::timeout(Duration::from_secs(10), self.lines.next_line())
                .await
                .expect("server answers")
                .unwrap()
                .expect("open stream");
        serde_json::from_str(&line).unwrap()
    }

    /// Send a request; its response (no notifications expected).
    async fn request(
        &mut self,
        message: Value,
    ) -> Value {
        let id = message["id"].clone();
        self.send(message).await;
        let response = self.recv().await;
        assert_eq!(response["id"], id, "{response}");
        response
    }
}

fn tool_names(response: &Value) -> Vec<&str> {
    response["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{response}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect()
}

/// Request `_meta` of the 2026-07-28 (inline) lifecycle.
fn lifecycle_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "raw", "version": "0"}
    })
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
