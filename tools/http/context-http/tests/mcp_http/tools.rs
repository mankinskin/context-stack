//! The tools served over MCP.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn initialize_list_and_search_over_the_socket_and_a_public_listener() {
    let harness = Harness::start().await;
    let token = harness.sock.issue("agent", &["query", "write"]).await;

    let socket_uri = "http://localhost/v1/mcp";
    let client = UnixSocketHttpClient::new(harness.sock.0.to_str().unwrap(), socket_uri);
    let over_socket = ()
        .serve(rmcp::transport::StreamableHttpClientTransport::with_client(
            client,
            StreamableHttpClientTransportConfig::with_uri(socket_uri),
        ))
        .await
        .expect("client connects over the socket");
    let over_tcp = tcp_client(&harness, &token).await;

    for (client, via) in [(&over_socket, "socket"), (&over_tcp, "tcp")] {
        let tools = client.list_all_tools().await.unwrap();
        assert!(tools.iter().any(|tool| tool.name == "context_search"), "{via}");
        let graph = format!("g-{via}");
        let created = client
            .call_tool(
                CallToolRequestParams::new("context_create_graph")
                    .with_arguments(json!({ "graph": graph, "texts": ["abcabc"] }).as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_ne!(created.is_error, Some(true), "{via}: {created:?}");
        let found = client
            .call_tool(
                CallToolRequestParams::new("context_search")
                    .with_arguments(json!({ "graph": graph, "query": "abc" }).as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_ne!(found.is_error, Some(true), "{via}: {found:?}");
        let found = text_of(&found);
        assert!(found["ok"].is_object(), "{via}: {found}");
    }

    // Both sessions are tenants of kind mcp-http.
    let status = harness.sock.status().await;
    let names: Vec<&str> = mcp_tenants(&status).iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"mcp-http:rmcp"), "{names:?}");
    assert!(names.contains(&"mcp-http:agent:rmcp"), "{names:?}");

    let _ = (over_socket.cancel().await, over_tcp.cancel().await);
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tool_list_is_the_stdio_servers_without_files() {
    let harness = Harness::start().await;
    let token = harness.sock.issue("agent", &["query", "write", "delete"]).await;
    let http = tcp_client(&harness, &token).await;
    let http_tools = http.list_all_tools().await.unwrap();

    let dir = tempfile::tempdir().unwrap();
    let mut config = McpConfig::new(dir.path().join("stdio-store"));
    config.daemon = DaemonMode::Off;
    config.allow_fs = Some(dir.path().to_path_buf());
    config.allow_delete = true;
    let (server_io, client_io) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let service = ContextServer::new(config).serve(server_io).await.expect("server starts");
        let _ = service.waiting().await;
    });
    let stdio = ().serve(client_io).await.expect("client connects");
    let stdio_tools = stdio.list_all_tools().await.unwrap();

    let by_name = |tools: &[rmcp::model::Tool]| {
        let mut named: Vec<(String, Value)> = tools
            .iter()
            .map(|tool| (tool.name.to_string(), serde_json::to_value(&*tool.input_schema).unwrap()))
            .collect();
        named.sort_by(|a, b| a.0.cmp(&b.0));
        named
    };
    let http_named = by_name(&http_tools);
    let mut stdio_named = by_name(&stdio_tools);
    let mut offered_files = 0;
    for (_, schema) in &mut stdio_named {
        if schema["properties"].as_object_mut().and_then(|p| p.remove("files")).is_some() {
            offered_files += 1;
        }
    }
    assert!(offered_files > 0, "the stdio server offers `files`");
    assert!(http_named.iter().all(|(_, schema)| schema["properties"].get("files").is_none()));
    assert_eq!(http_named, stdio_named);

    // Files passed anyway are not read.
    let mut raw = Raw::new(harness.url(), Some(&token));
    raw.initialize().await;
    let secret = harness.store.join("secret.txt");
    std::fs::write(&secret, "do not read").unwrap();
    raw.tool("context_create_graph", json!({ "graph": "g" })).await;
    let (reply, is_error) =
        raw.tool("context_read", json!({ "graph": "g", "files": [secret.to_str().unwrap()] })).await;
    assert!(is_error, "{reply}");
    let (info, _) = raw.tool("context_graph_info", json!({ "graph": "g" })).await;
    assert_eq!(info["ok"]["info"]["vertex_count"].as_u64().unwrap_or(0), 0, "{info}");

    let _ = (http.cancel().await, stdio.cancel().await);
    harness.stop().await;
}

/// Collects the progress notifications the rmcp client receives.
#[derive(Clone, Default)]
struct Progress(Arc<Mutex<Vec<ProgressNotificationParam>>>);

impl ClientHandler for Progress {
    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.0.lock().unwrap().push(params);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reads_are_visible_to_a_stdio_tenant_and_report_progress() {
    let harness = Harness::start().await;
    let token = harness.sock.issue("agent", &["query", "write"]).await;

    // A stdio MCP server connected to the same daemon.
    let mut config = McpConfig::new(&harness.store);
    config.daemon = DaemonMode::Connect;
    config.render_cap = None;
    let (server_io, client_io) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let service = ContextServer::new(config).serve(server_io).await.expect("server starts");
        let _ = service.waiting().await;
    });
    let stdio = ().serve(client_io).await.expect("client connects");
    let call = |client: &rmcp::service::RunningService<RoleClient, _>, tool: &'static str, arguments: Value| {
        let params = CallToolRequestParams::new(tool).with_arguments(arguments.as_object().unwrap().clone());
        let client = client.peer().clone();
        async move { text_of(&client.call_tool(params).await.unwrap()) }
    };
    let created = call(&stdio, "context_create_graph", json!({ "graph": "g", "texts": ["hello"] })).await;
    assert!(created["ok"].is_object(), "{created}");
    let before = call(&stdio, "context_search", json!({ "graph": "g", "query": "xyzzy" })).await;
    assert_eq!(before["ok"]["search"]["outcome"]["kind"], "not_found", "{before}");

    let progress = Progress::default();
    let config = StreamableHttpClientTransportConfig::with_uri(harness.url()).auth_header(&token);
    let http = progress
        .clone()
        .serve(StreamableHttpClientTransport::from_config(config))
        .await
        .expect("client connects");
    let text = "xyzzy plugh ".repeat(200);
    let read = http
        .call_tool(
            CallToolRequestParams::new("context_read")
                .with_arguments(json!({ "graph": "g", "texts": [text] }).as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_ne!(read.is_error, Some(true), "{read:?}");

    // The stdio tenant sees the new text without reloading the graph.
    let after = call(&stdio, "context_search", json!({ "graph": "g", "query": "xyzzy plugh" })).await;
    assert_eq!(after["ok"]["search"]["outcome"]["kind"], "in_host", "{after}");

    // The read sent progress notifications to the session's client.
    let start = Instant::now();
    while progress.0.lock().unwrap().is_empty() {
        assert!(start.elapsed() < WAIT, "no progress notification arrived");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let _ = (http.cancel().await, stdio.cancel().await);
    harness.stop().await;
}
