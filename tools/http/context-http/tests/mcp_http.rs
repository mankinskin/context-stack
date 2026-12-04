//! MCP over streamable HTTP at `/v1/mcp` (plan `20261201_PLAN_CONTEXT_DAEMON.md`
//! §8, D7): sessions as `mcp-http` tenants of the store daemon, on its socket
//! and on a public listener with per-client tokens.

#![cfg(unix)]

use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        Arc,
        Mutex,
    },
    time::{
        Duration,
        Instant,
    },
};

use context_api::{
    host::HostTiming,
    DaemonMode,
};
use context_http::{
    Daemon,
    DaemonConfig,
    Error,
};
use context_mcp::{
    ContextServer,
    McpConfig,
};
use http_body_util::{
    BodyExt,
    Full,
};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use reqwest::StatusCode;
use rmcp::{
    model::{
        CallToolRequestParams,
        ProgressNotificationParam,
    },
    service::NotificationContext,
    transport::{
        streamable_http_client::StreamableHttpClientTransportConfig,
        StreamableHttpClientTransport,
        UnixSocketHttpClient,
    },
    ClientHandler,
    RoleClient,
    ServiceExt,
};
use serde_json::{
    json,
    Value,
};
use tempfile::TempDir;
use tokio::{
    net::UnixStream,
    sync::oneshot,
    task::JoinHandle,
};

const WAIT: Duration = Duration::from_secs(60);

// ── harness ─────────────────────────────────────────────────────────

/// HTTP client of the store socket.
#[derive(Clone)]
struct Sock(PathBuf);

impl Sock {
    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Value,
    ) -> (u16, Value) {
        let stream = UnixStream::connect(&self.0).await.unwrap();
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.unwrap();
        tokio::spawn(connection);
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let request = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(body)))
            .unwrap();
        let response = sender.send_request(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn status(&self) -> Value {
        let (status, reply) = self.send("GET", "/v1/status", Value::Null).await;
        assert_eq!(status, 200, "{reply}");
        reply["ok"]["status"].clone()
    }

    /// Poll `status` until `done` holds (panics after `within`).
    async fn status_until(
        &self,
        within: Duration,
        done: impl Fn(&Value) -> bool,
    ) -> Value {
        let start = Instant::now();
        loop {
            let status = self.status().await;
            if done(&status) {
                return status;
            }
            assert!(start.elapsed() < within, "status never matched: {status:#}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn issue(
        &self,
        name: &str,
        permissions: &[&str],
    ) -> String {
        let (status, reply) = self
            .send("POST", "/v1/daemon/tokens", json!({ "name": name, "permissions": permissions }))
            .await;
        assert_eq!(status, 200, "{reply}");
        reply["ok"]["token"].as_str().unwrap().to_string()
    }
}

struct Harness {
    _dir: TempDir,
    store: PathBuf,
    sock: Sock,
    /// `host:port` of the public listener.
    addr: String,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<Result<(), Error>>,
}

impl Harness {
    async fn start() -> Self {
        Self::start_with(HostTiming::default()).await
    }

    async fn start_with(timing: HostTiming) -> Self {
        Self::start_config(|config| config.timing = timing).await
    }

    async fn start_config(configure: impl FnOnce(&mut DaemonConfig)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        std::fs::create_dir(&store).unwrap();
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut config = DaemonConfig::new(&store);
        config.runtime_dir = None;
        configure(&mut config);
        let daemon = Daemon::bind(config).await.expect("daemon binds");
        let sock = Sock(daemon.socket().to_path_buf());
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(daemon.run(async move {
            let _ = stopped.await;
        }));
        let start = Instant::now();
        while sock.0.metadata().is_err() {
            assert!(start.elapsed() < WAIT, "socket never appeared");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (status, reply) = sock.send("POST", "/v1/daemon/listen", json!({ "addr": "127.0.0.1:0" })).await;
        assert_eq!(status, 200, "{reply}");
        let addr = reply["ok"]["addr"].as_str().unwrap().to_string();
        Self {
            _dir: dir,
            store,
            sock,
            addr,
            stop: Some(stop),
            task,
        }
    }

    fn url(&self) -> String {
        format!("http://{}/v1/mcp", self.addr)
    }

    async fn stop(mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        tokio::time::timeout(WAIT, self.task)
            .await
            .expect("daemon exits")
            .unwrap()
            .expect("clean exit");
    }
}

fn short_lease_idle() -> HostTiming {
    HostTiming {
        lease_idle: Duration::from_millis(400),
        ..HostTiming::default()
    }
}

/// A raw MCP client: JSON-RPC over `POST`, `GET` and `DELETE`.
struct Raw {
    http: reqwest::Client,
    url: String,
    token: Option<String>,
    session: Option<String>,
    next: u64,
}

struct Reply {
    status: StatusCode,
    session: Option<String>,
    /// The JSON-RPC messages of the (SSE or JSON) body.
    messages: Vec<Value>,
    text: String,
}

impl Reply {
    fn result(&self) -> &Value {
        let found = self.messages.iter().find(|message| message.get("id").is_some());
        &found.unwrap_or_else(|| panic!("no response in {}", self.text))["result"]
    }

    /// The JSON text of a tool result, and whether it is an error result.
    fn tool(&self) -> (Value, bool) {
        let result = self.result();
        let text = result["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{result}"));
        (
            serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.into())),
            result["isError"] == true,
        )
    }
}

fn messages(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str(data.trim()).ok())
        .collect()
}

impl Raw {
    fn new(
        url: String,
        token: Option<&str>,
    ) -> Self {
        Self {
            http: reqwest::Client::new(),
            url,
            token: token.map(String::from),
            session: None,
            next: 1,
        }
    }

    fn request(
        &self,
        method: reqwest::Method,
    ) -> reqwest::RequestBuilder {
        let mut request = self.http.request(method, &self.url);
        if let Some(token) = &self.token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        if let Some(session) = &self.session {
            request = request.header("mcp-session-id", session);
        }
        request
    }

    async fn post(
        &mut self,
        body: Value,
    ) -> Reply {
        let response = self
            .request(reqwest::Method::POST)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let status = response.status();
        let session = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .map(String::from);
        let text = response.text().await.unwrap();
        Reply {
            status,
            session,
            messages: messages(&text),
            text,
        }
    }

    async fn rpc(
        &mut self,
        method: &str,
        params: Value,
    ) -> Reply {
        let id = self.next;
        self.next += 1;
        self.post(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await
    }

    /// `initialize` and `notifications/initialized`; the session id is
    /// kept. Returns the reply of `initialize`.
    async fn initialize(&mut self) -> Reply {
        self.initialize_as(json!("raw")).await
    }

    /// `initialize` with `name` as `clientInfo.name`.
    async fn initialize_as(
        &mut self,
        name: Value,
    ) -> Reply {
        self.session = None;
        let reply = self
            .rpc(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": name, "version": "0" },
                }),
            )
            .await;
        if reply.status == StatusCode::OK {
            self.session = reply.session.clone();
            let ack = self.post(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
            assert_eq!(ack.status, StatusCode::ACCEPTED, "{}", ack.text);
        }
        reply
    }

    async fn call(
        &mut self,
        tool: &str,
        arguments: Value,
    ) -> Reply {
        self.rpc("tools/call", json!({ "name": tool, "arguments": arguments })).await
    }

    /// A tool call that must be answered: (JSON of the result, is error).
    async fn tool(
        &mut self,
        tool: &str,
        arguments: Value,
    ) -> (Value, bool) {
        let reply = self.call(tool, arguments).await;
        assert_eq!(reply.status, StatusCode::OK, "{tool}: {}", reply.text);
        reply.tool()
    }

    /// Open the session's event stream.
    async fn stream(&self) -> reqwest::Response {
        let response = self
            .request(reqwest::Method::GET)
            .header("accept", "text/event-stream")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response
    }

    /// Reconnect the session's event stream with `Last-Event-ID`.
    async fn resume(
        &self,
        last_event_id: &str,
    ) -> reqwest::Response {
        let response = self
            .request(reqwest::Method::GET)
            .header("accept", "text/event-stream")
            .header("last-event-id", last_event_id)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response
    }

    async fn delete(&self) -> StatusCode {
        self.request(reqwest::Method::DELETE).send().await.unwrap().status()
    }
}

fn mcp_tenants(status: &Value) -> Vec<&Value> {
    status["tenants"].as_array().unwrap().iter().filter(|t| t["kind"] == "mcp-http").collect()
}

fn lease_holders(
    status: &Value,
    graph: &str,
) -> usize {
    status["graphs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["graph"] == graph)
        .map_or(0, |g| g["leases"].as_array().unwrap().len())
}

async fn tcp_client(
    harness: &Harness,
    token: &str,
) -> rmcp::service::RunningService<RoleClient, ()> {
    let config = StreamableHttpClientTransportConfig::with_uri(harness.url()).auth_header(token);
    ().serve(StreamableHttpClientTransport::from_config(config))
        .await
        .expect("client connects over HTTP")
}

fn text_of(result: &rmcp::model::CallToolResult) -> Value {
    let text = result.content[0].as_text().expect("text content").text.clone();
    serde_json::from_str(&text).unwrap_or(Value::String(text))
}

// ── tests ───────────────────────────────────────────────────────────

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
async fn tokens_and_the_origin_guard_apply_to_mcp() {
    let harness = Harness::start().await;
    let token = harness.sock.issue("agent", &["query", "write"]).await;
    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } },
    });

    let mut missing = Raw::new(harness.url(), None);
    assert_eq!(missing.post(initialize.clone()).await.status, StatusCode::UNAUTHORIZED);
    let mut unknown = Raw::new(harness.url(), Some("not-a-token"));
    assert_eq!(unknown.post(initialize.clone()).await.status, StatusCode::UNAUTHORIZED);

    // A foreign Origin is refused, with or without a valid token; the
    // listener's own origin is fine.
    let http = reqwest::Client::new();
    for origin in ["http://evil.example", "null"] {
        let response = http
            .post(harness.url())
            .header("authorization", format!("Bearer {token}"))
            .header("origin", origin)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(initialize.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "origin {origin}");
    }
    let own = http
        .post(harness.url())
        .header("authorization", format!("Bearer {token}"))
        .header("origin", format!("http://{}", harness.addr))
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .body(initialize.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(own.status(), StatusCode::OK);

    // A revoked token: 403 on the next request, and its session ends.
    let mut mine = Raw::new(harness.url(), Some(&token));
    assert_eq!(mine.initialize().await.status, StatusCode::OK);
    assert_eq!(mine.rpc("tools/list", json!({})).await.status, StatusCode::OK);
    let (status, _) = harness.sock.send("DELETE", "/v1/daemon/tokens/agent", Value::Null).await;
    assert_eq!(status, 200);
    assert_eq!(mine.rpc("tools/list", json!({})).await.status, StatusCode::FORBIDDEN);
    assert_eq!(missing.post(initialize.clone()).await.status, StatusCode::UNAUTHORIZED);
    let status = harness.sock.status().await;
    assert!(mcp_tenants(&status).is_empty(), "the revoked token's sessions ended: {status}");

    // A session belongs to its token.
    let other = harness.sock.issue("other", &["query"]).await;
    let first = harness.sock.issue("first", &["query"]).await;
    let mut owner = Raw::new(harness.url(), Some(&first));
    assert_eq!(owner.initialize().await.status, StatusCode::OK);
    let mut thief = Raw::new(harness.url(), Some(&other));
    thief.session = owner.session.clone();
    assert_eq!(thief.rpc("tools/list", json!({})).await.status, StatusCode::NOT_FOUND);
    assert_eq!(thief.delete().await, StatusCode::NOT_FOUND);
    assert_eq!(owner.rpc("tools/list", json!({})).await.status, StatusCode::OK);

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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_needs_the_tokens_delete_permission() {
    let harness = Harness::start().await;
    let writer = harness.sock.issue("writer", &["query", "write"]).await;
    let deleter = harness.sock.issue("deleter", &["query", "write", "delete"]).await;
    let reader = harness.sock.issue("reader", &["query"]).await;

    let mut write = Raw::new(harness.url(), Some(&writer));
    write.initialize().await;
    let (created, is_error) = write.tool("context_create_graph", json!({ "graph": "g", "texts": ["abab"] })).await;
    assert!(!is_error, "{created}");
    let (denied, is_error) = write.tool("context_delete_graph", json!({ "graph": "g" })).await;
    assert!(is_error, "{denied}");
    assert_eq!(denied["error"]["kind"], "forbidden", "{denied}");
    // An overwrite deletes too.
    let (denied, is_error) =
        write.tool("context_create_graph", json!({ "graph": "g", "texts": ["x"], "overwrite": true })).await;
    assert!(is_error && denied["error"]["kind"] == "forbidden", "{denied}");
    assert!(harness.store.join("g.ctx").exists(), "the graph is still there");

    // Reading needs only `query`; writing needs `write`.
    let mut read = Raw::new(harness.url(), Some(&reader));
    read.initialize().await;
    let (found, is_error) = read.tool("context_search", json!({ "graph": "g", "query": "ab" })).await;
    assert!(!is_error, "{found}");
    let (refused, is_error) = read.tool("context_read", json!({ "graph": "g", "texts": ["more"] })).await;
    assert!(is_error && refused["error"]["kind"] == "forbidden", "{refused}");

    let mut delete = Raw::new(harness.url(), Some(&deleter));
    delete.initialize().await;
    let (deleted, is_error) = delete.tool("context_delete_graph", json!({ "graph": "g" })).await;
    assert!(!is_error, "{deleted}");
    assert!(!harness.store.join("g.ctx").exists());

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
    assert_eq!(lease_holders(&status, "g"), 1, "{status}");
    assert_eq!(mcp_tenants(&status).len(), 1);

    assert_eq!(raw.delete().await, StatusCode::ACCEPTED);
    // At once: no polling.
    let status = harness.sock.status().await;
    assert_eq!(lease_holders(&status, "g"), 0, "{status}");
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
    assert_eq!(lease_holders(&status, "g"), 1, "{status}");
    let (found, is_error) = raw.tool("context_search", json!({ "graph": "g", "query": "abc" })).await;
    assert!(!is_error, "{found}");

    // Closing the stream returns the session to the idle rule.
    drop(stream);
    let status = harness.sock.status_until(WAIT, |status| mcp_tenants(status).is_empty()).await;
    assert_eq!(lease_holders(&status, "g"), 0, "{status}");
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
        assert_eq!(lease_holders(&status, "g"), 1, "{status}");
    }

    // A second reconnect while the first is still open: the old stream
    // closing does not close the new channel.
    let third = raw.resume("0").await;
    drop(second);
    tokio::time::sleep(lease_idle * 3).await;
    let status = harness.sock.status().await;
    assert_eq!(mcp_tenants(&status)[0]["channel_open"], true, "{status}");
    assert_eq!(lease_holders(&status, "g"), 1, "{status}");

    assert_eq!(raw.delete().await, StatusCode::ACCEPTED);
    let status = harness.sock.status().await;
    assert_eq!(lease_holders(&status, "g"), 0, "{status}");
    assert!(mcp_tenants(&status).is_empty(), "{status}");
    drop(third);

    harness.stop().await;
}

/// A daemon process (default log level) with the log in its store.
struct Process {
    child: std::process::Child,
    _dir: TempDir,
    store: PathBuf,
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_session_id_is_not_a_credential_and_the_log_holds_no_secret() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    std::fs::create_dir(&store).unwrap();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_context-http"))
        .args(["daemon", "run", "--store"])
        .arg(&store)
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("RUST_LOG")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("daemon process starts");
    let process = Process {
        child,
        _dir: dir,
        store,
    };
    let sock = Sock(process.store.join(".daemon.sock"));
    let start = Instant::now();
    while sock.0.metadata().is_err() {
        assert!(start.elapsed() < WAIT, "socket never appeared");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (status, reply) = sock.send("POST", "/v1/daemon/listen", json!({ "addr": "127.0.0.1:0" })).await;
    assert_eq!(status, 200, "{reply}");
    let addr = reply["ok"]["addr"].as_str().unwrap().to_string();
    let token = sock.issue("agent", &["query", "write", "delete"]).await;

    let url = format!("http://{addr}/v1/mcp");
    let mut raw = Raw::new(url.clone(), Some(&token));
    assert_eq!(raw.initialize().await.status, StatusCode::OK);
    raw.tool("context_create_graph", json!({ "graph": "g", "texts": ["abc"] })).await;
    raw.tool("context_open_graph", json!({ "graph": "g" })).await;
    let stream = raw.stream().await;
    raw.tool("context_search", json!({ "graph": "g", "query": "abc" })).await;
    let session = raw.session.clone().unwrap();
    let client = reqwest::Client::new();

    // The session id is no credential for the REST API or for MCP.
    let execute = client
        .post(format!("http://{addr}/v1/execute"))
        .header("authorization", format!("Bearer {session}"))
        .json(&json!({ "command": "list_graphs" }))
        .send()
        .await
        .unwrap();
    assert_eq!(execute.status(), StatusCode::UNAUTHORIZED);
    let mut by_id = Raw::new(url.clone(), Some(&session));
    by_id.session = Some(session.clone());
    assert_eq!(by_id.rpc("tools/list", json!({})).await.status, StatusCode::UNAUTHORIZED);

    // And without the token it gives no access at all.
    let mut bare = Raw::new(url.clone(), None);
    bare.session = Some(session.clone());
    assert_eq!(bare.rpc("tools/list", json!({})).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(bare.delete().await, StatusCode::UNAUTHORIZED);

    // Another token cannot use the session.
    let other = sock.issue("other", &["query", "write", "delete"]).await;
    let mut stolen = Raw::new(url, Some(&other));
    stolen.session = Some(session.clone());
    assert_eq!(stolen.rpc("tools/list", json!({})).await.status, StatusCode::NOT_FOUND);
    assert_eq!(raw.rpc("tools/list", json!({})).await.status, StatusCode::OK);

    drop(stream);
    assert_eq!(raw.delete().await, StatusCode::ACCEPTED);
    let log = std::fs::read_to_string(process.store.join(".daemon.log")).unwrap();
    assert!(!log.contains(&token), "the token is in the log:\n{log}");
    assert!(!log.contains("Bearer"), "{log}");
}

// ── tenant limit per token (F3) ─────────────────────────────────────

impl Harness {
    async fn start_limited(
        limit: u32,
        timing: HostTiming,
    ) -> Self {
        Self::start_config(|config| {
            config.timing = timing;
            config.max_tenants_per_token = limit;
        })
        .await
    }

    /// `hello` over the public listener (`token`) or the socket (`None`).
    async fn hello(
        &self,
        token: Option<&str>,
    ) -> (u16, Value) {
        let body = json!({ "name": "c", "kind": "cli", "pid": 1, "protocol": 1 });
        let Some(token) = token else {
            return self.sock.send("POST", "/v1/hello", body).await;
        };
        let response = reqwest::Client::new()
            .post(format!("http://{}/v1/hello", self.addr))
            .header("authorization", format!("Bearer {token}"))
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or(Value::Null))
    }
}

fn assert_too_many(
    status: u16,
    reply: &Value,
) {
    assert_eq!(status, 429, "{reply}");
    let error = &reply["error"];
    assert_eq!(error["kind"], "too_many_tenants", "{reply}");
    assert!(error["hints"].as_array().is_some_and(|hints| hints.len() >= 2), "{reply}");
    assert!(error["hint"].as_str().unwrap().contains("DELETE /v1/mcp"), "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hello_over_the_limit_is_429_and_tokens_and_the_socket_are_separate() {
    let harness = Harness::start_limited(3, HostTiming::default()).await;
    let a = harness.sock.issue("a", &["query"]).await;
    let b = harness.sock.issue("b", &["query"]).await;
    for _ in 0..3 {
        assert_eq!(harness.hello(Some(&a)).await.0, 200);
    }
    let (status, reply) = harness.hello(Some(&a)).await;
    assert_too_many(status, &reply);
    // Another token is unaffected, and the socket is not limited.
    assert_eq!(harness.hello(Some(&b)).await.0, 200);
    for _ in 0..5 {
        assert_eq!(harness.hello(None).await.0, 200);
    }

    // Revoking the token ends its tenants: a token of the same name has
    // all its slots.
    let (status, _) = harness.sock.send("DELETE", "/v1/daemon/tokens/a", Value::Null).await;
    assert_eq!(status, 200);
    let a = harness.sock.issue("a", &["query"]).await;
    for _ in 0..3 {
        assert_eq!(harness.hello(Some(&a)).await.0, 200);
    }
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tenants_that_end_idle_free_their_slots() {
    let harness = Harness::start_limited(2, short_lease_idle()).await;
    let token = harness.sock.issue("a", &["query"]).await;
    assert_eq!(harness.hello(Some(&token)).await.0, 200);
    assert_eq!(harness.hello(Some(&token)).await.0, 200);
    // The limit holds until they end.
    let (status, reply) = harness.hello(Some(&token)).await;
    assert_too_many(status, &reply);
    let deadline = Instant::now() + WAIT;
    loop {
        let (status, reply) = harness.hello(Some(&token)).await;
        if status == 200 {
            break;
        }
        assert_too_many(status, &reply);
        assert!(Instant::now() < deadline, "the idle tenants never freed their slots");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn initialize_over_the_limit_is_429_and_delete_frees_a_slot() {
    let harness = Harness::start_limited(2, HostTiming::default()).await;
    let token = harness.sock.issue("agent", &["query", "write", "delete"]).await;
    let other = harness.sock.issue("other", &["query"]).await;
    let mut first = Raw::new(harness.url(), Some(&token));
    let mut second = Raw::new(harness.url(), Some(&token));
    let mut third = Raw::new(harness.url(), Some(&token));
    assert_eq!(first.initialize().await.status, StatusCode::OK);
    assert_eq!(second.initialize().await.status, StatusCode::OK);
    let refused = third.initialize().await;
    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS, "{}", refused.text);
    let reply: Value = serde_json::from_str(&refused.text).unwrap();
    assert_too_many(429, &reply);
    assert_eq!(mcp_tenants(&harness.sock.status().await).len(), 2);

    // Another token is unaffected; hello shares the token's slots.
    assert_eq!(Raw::new(harness.url(), Some(&other)).initialize().await.status, StatusCode::OK);
    let (status, reply) = harness.hello(Some(&token)).await;
    assert_too_many(status, &reply);

    assert_eq!(first.delete().await, StatusCode::ACCEPTED);
    assert_eq!(third.initialize().await.status, StatusCode::OK);
    assert_eq!(first.initialize().await.status, StatusCode::TOO_MANY_REQUESTS);

    // The socket is not limited.
    let mut socket = Raw::new("http://localhost/v1/mcp".into(), None);
    socket.http = reqwest::Client::builder().unix_socket(harness.sock.0.clone()).build().unwrap();
    for _ in 0..4 {
        assert_eq!(socket.initialize().await.status, StatusCode::OK);
    }
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_registrations_never_exceed_the_limit() {
    let harness = Arc::new(Harness::start_limited(7, HostTiming::default()).await);
    let token = harness.sock.issue("a", &["query"]).await;
    let tasks: Vec<_> = (0..100)
        .map(|_| {
            let harness = harness.clone();
            let token = token.clone();
            tokio::spawn(async move { harness.hello(Some(&token)).await })
        })
        .collect();
    let mut granted = 0;
    for task in tasks {
        let (status, reply) = task.await.unwrap();
        match status {
            200 => granted += 1,
            _ => assert_too_many(status, &reply),
        }
    }
    assert_eq!(granted, 7);
    let status = harness.sock.status().await;
    let live = status["tenants"].as_array().unwrap().len();
    assert_eq!(live, 7, "{status}");
    Arc::into_inner(harness).unwrap().stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_default_limit_is_64_and_configure_changes_it() {
    let harness = Harness::start().await;
    let token = harness.sock.issue("a", &["query"]).await;
    assert_eq!(harness.sock.status().await["settings"]["max_tenants_per_token"], 64);
    for _ in 0..64 {
        assert_eq!(harness.hello(Some(&token)).await.0, 200);
    }
    let (status, reply) = harness.hello(Some(&token)).await;
    assert_too_many(status, &reply);

    let (status, reply) = harness
        .sock
        .send("POST", "/v1/daemon/configure", json!({ "max_tenants_per_token": 66 }))
        .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["ok"]["settings"]["max_tenants_per_token"], 66);
    assert_eq!(harness.sock.status().await["settings"]["max_tenants_per_token"], 66);
    assert_eq!(harness.hello(Some(&token)).await.0, 200);
    assert_eq!(harness.hello(Some(&token)).await.0, 200);
    let (status, reply) = harness.hello(Some(&token)).await;
    assert_too_many(status, &reply);

    // Lowering keeps the live tenants; new ones wait for slots.
    let (status, _) = harness.sock.send("POST", "/v1/daemon/configure", json!({ "max_tenants_per_token": 1 })).await;
    assert_eq!(status, 200);
    let (status, reply) = harness.hello(Some(&token)).await;
    assert_too_many(status, &reply);
    let (status, reply) = harness.sock.send("POST", "/v1/daemon/configure", json!({ "max_tenants_per_token": 0 })).await;
    assert_eq!(status, 400, "{reply}");
    harness.stop().await;
}

/// Names of the `/v1/mcp` tenants in `status`.
fn mcp_names(status: &Value) -> Vec<String> {
    mcp_tenants(status).iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tenants_are_named_after_the_client_and_waits_report_the_name() {
    let harness = Harness::start().await;
    let token = harness.sock.issue("laptop", &["query", "write"]).await;
    let mut code = Raw::new(harness.url(), Some(&token));
    assert_eq!(code.initialize_as(json!("Visual Studio Code")).await.status, StatusCode::OK);
    let status = harness.sock.status().await;
    assert_eq!(mcp_names(&status), ["mcp-http:laptop:Visual Studio Code"], "{status}");

    let (created, is_error) = code.tool("context_create_graph", json!({ "graph": "g", "texts": ["abc"] })).await;
    assert!(!is_error, "{created}");
    let (opened, is_error) = code.tool("context_open_graph", json!({ "graph": "g", "mode": "exclusive" })).await;
    assert!(!is_error, "{opened}");
    let (status, reply) = harness.sock.send("POST", "/v1/daemon/shutdown", json!({})).await;
    assert_eq!(status, 409, "{reply}");
    assert_eq!(reply["error"]["holder"]["tenant"], "mcp-http:laptop:Visual Studio Code", "{reply}");
    assert!(
        reply["error"]["message"].as_str().unwrap().contains("mcp-http:laptop:Visual Studio Code"),
        "{reply}"
    );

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
        "mcp-http:laptop".to_string(),
        "mcp-http:laptop:badname".to_string(),
        format!("mcp-http:laptop:{}", "x".repeat(64)),
        format!("mcp-http:{long_token}:Claude Desktop"),
    ];
    expected.sort();
    assert_eq!(names, expected, "{status}");

    harness.stop().await;
}
