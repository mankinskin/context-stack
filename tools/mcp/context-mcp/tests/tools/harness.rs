//! Client, raw JSON-RPC client and helpers shared by the suites.

use super::*;

pub(crate) type Client = RunningService<RoleClient, ()>;

pub(crate) async fn connect(config: McpConfig) -> Client {
    connect_with(config, ()).await
}

pub(crate) async fn connect_with<C: ClientHandler>(
    config: McpConfig,
    client: C,
) -> RunningService<RoleClient, C> {
    let (server_io, client_io) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let service = server(config)
            .serve(server_io)
            .await
            .expect("server starts");
        let _ = service.waiting().await;
    });
    client.serve(client_io).await.expect("client connects")
}

/// The tools over a host of the test's store in this process: the tool
/// tests need no daemon process; the daemon modes have their own tests.
fn server(config: McpConfig) -> ContextServer {
    let mut session = GraphsConfig::new(&config.store_dir);
    session.render_cap = config.render_cap;
    context_telemetry::test::init();
    let host = Host::new(session, HostConfig::this_process());
    ContextServer::with_backend(Arc::new(host.backend(Caller::Anonymous)), config)
}

/// A client collecting the progress notifications it receives.
#[derive(Clone, Default)]
pub(crate) struct ProgressClient {
    pub(crate) received: Arc<Mutex<Vec<ProgressNotificationParam>>>,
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
    pub(crate) async fn settled(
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
pub(crate) fn assert_progress(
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
pub(crate) async fn call(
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
pub(crate) async fn call_with_progress(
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

pub(crate) async fn call_text(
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

pub(crate) fn store() -> (tempfile::TempDir, McpConfig) {
    let dir = tempfile::tempdir().unwrap();
    let config = McpConfig::new(dir.path().join("store"));
    (dir, config)
}

/// Overlapping char offsets of `query` in `text`.
pub(crate) fn brute_force(
    text: &str,
    query: &str,
) -> Vec<usize> {
    let chars: Vec<char> = text.chars().collect();
    let query: Vec<char> = query.chars().collect();
    (0..chars.len())
        .filter(|&i| chars[i..].starts_with(&query))
        .collect()
}

pub(crate) fn input_ids(read: &Value) -> Vec<u64> {
    read["ok"]["read"]["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|input| input["id"].as_u64().unwrap())
        .collect()
}

/// Newline-delimited JSON-RPC over a duplex pipe to an in-process server.
pub(crate) struct RawClient {
    pub(crate) lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    pub(crate) write: WriteHalf<DuplexStream>,
}

impl RawClient {
    pub(crate) fn connect(config: McpConfig) -> Self {
        let (server_io, client_io) = tokio::io::duplex(1 << 20);
        tokio::spawn(async move {
            let service = server(config)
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

    pub(crate) async fn send(
        &mut self,
        message: Value,
    ) {
        self.write
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }

    pub(crate) async fn recv(&mut self) -> Value {
        let line =
            tokio::time::timeout(Duration::from_secs(10), self.lines.next_line())
                .await
                .expect("server answers")
                .unwrap()
                .expect("open stream");
        serde_json::from_str(&line).unwrap()
    }

    /// Send a request; its response (no notifications expected).
    pub(crate) async fn request(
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

pub(crate) fn tool_names(response: &Value) -> Vec<&str> {
    response["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{response}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect()
}

/// Request `_meta` of the 2026-07-28 (inline) lifecycle.
pub(crate) fn lifecycle_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "raw", "version": "0"}
    })
}
