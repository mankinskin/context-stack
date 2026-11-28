//! MCP proxy mode (plan 05 §5.3): the MCP tools over a `RemoteBackend`
//! give the same results as a local MCP server, and their reads reach the
//! server's other clients as events.

#![cfg(all(feature = "server", feature = "mcp"))]

mod common;

use std::{
    borrow::Cow,
    sync::{
        Arc,
        Mutex,
    },
    time::Duration,
};

use common::ServerProcess;
use context_api::{
    Event,
    Topic,
    client::RemoteBackend,
};
use context_mcp::{
    ContextServer,
    McpConfig,
};
use rmcp::{
    ClientHandler,
    RoleClient,
    ServiceExt,
    model::{
        CallToolRequestParams,
        ClientRequest,
        Meta,
        NumberOrString,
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

type Client = RunningService<RoleClient, ()>;

async fn connect(server: ContextServer) -> Client {
    let (server_io, client_io) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let service = server.serve(server_io).await.expect("server starts");
        let _ = service.waiting().await;
    });
    ().serve(client_io).await.expect("client connects")
}

/// The text result of a tool call.
async fn call(
    client: &Client,
    tool: &str,
    arguments: Value,
) -> String {
    let Value::Object(arguments) = arguments else {
        panic!("arguments must be an object")
    };
    let result = client
        .call_tool(CallToolRequestParams {
            meta: None,
            name: Cow::Owned(tool.to_string()),
            arguments: Some(arguments),
            task: None,
        })
        .await
        .unwrap_or_else(|e| panic!("{tool}: protocol error {e}"));
    let text = result.content[0]
        .as_text()
        .expect("text content")
        .text
        .clone();
    assert_ne!(result.is_error, Some(true), "{tool}: {text}");
    text
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_proxy() {
    let local_dir = tempfile::tempdir().unwrap();
    let remote_dir = tempfile::tempdir().unwrap();
    let server = ServerProcess::start(remote_dir.path(), &[]);

    let local =
        connect(ContextServer::new(McpConfig::new(local_dir.path()))).await;
    // The proxy's own store is unused: every call goes to the server.
    let proxy_config = McpConfig::new(local_dir.path().join("unused"));
    let remote = RemoteBackend::new(server.url.clone(), None);
    let proxy = connect(ContextServer::with_backend(
        Arc::new(remote.clone()),
        proxy_config,
    ))
    .await;

    let create =
        json!({"graph": "g", "texts": ["the brown fox", "the brown dog"]});
    let search = json!({"graph": "g", "query": "brown", "view": "occurrences"});
    for client in [&local, &proxy] {
        call(client, "context_create_graph", create.clone()).await;
    }
    let local_search = call(&local, "context_search", search.clone()).await;
    let proxy_search = call(&proxy, "context_search", search.clone()).await;
    assert_eq!(local_search, proxy_search);
    assert!(local_search.contains(r#""occurrences""#), "{local_search}");

    // A read through the proxy is a graph change for other clients.
    let mut events = tokio::task::spawn_blocking(move || {
        remote.subscribe("g", &[Topic::GraphChanged]).unwrap()
    })
    .await
    .unwrap();
    call(
        &proxy,
        "context_read",
        json!({"graph": "g", "texts": ["a brown cow"]}),
    )
    .await;
    let event = tokio::task::spawn_blocking(move || {
        events.recv_timeout(Some(Duration::from_secs(10))).unwrap()
    })
    .await
    .unwrap();
    match event {
        Some(Event::GraphChanged {
            graph, new_inputs, ..
        }) => {
            assert_eq!(graph, "g");
            assert_eq!(new_inputs, [2]);
        },
        other => panic!("{other:?}"),
    }

    // MCP-side policies still apply in proxy mode.
    let Value::Object(arguments) = json!({"graph": "g", "overwrite": true})
    else {
        unreachable!()
    };
    let refused = proxy
        .call_tool(CallToolRequestParams {
            meta: None,
            name: Cow::Borrowed("context_create_graph"),
            arguments: Some(arguments),
            task: None,
        })
        .await
        .unwrap();
    assert_eq!(refused.is_error, Some(true));
    let _ = local.cancel().await;
    let _ = proxy.cancel().await;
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

/// Read progress reaches MCP clients in proxy mode too (through the
/// server's events), and the result keeps `id` absent.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_proxy_progress() {
    let local_dir = tempfile::tempdir().unwrap();
    let remote_dir = tempfile::tempdir().unwrap();
    let server = ServerProcess::start(remote_dir.path(), &[]);
    let proxy = ContextServer::with_backend(
        Arc::new(RemoteBackend::new(server.url.clone(), None)),
        McpConfig::new(local_dir.path().join("unused")),
    );
    let (server_io, client_io) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let service = proxy.serve(server_io).await.expect("server starts");
        let _ = service.waiting().await;
    });
    let handler = ProgressClient::default();
    let client = handler.clone().serve(client_io).await.expect("client connects");

    let text = "the quick brown fox jumps over the lazy dog. ".repeat(80);
    let chars = text.chars().count();
    let token = ProgressToken(NumberOrString::String("proxy".into()));
    let Value::Object(arguments) =
        json!({"graph": "g", "texts": [text], "create": true})
    else {
        unreachable!()
    };
    let request = ClientRequest::CallToolRequest(rmcp::model::Request::new(
        CallToolRequestParams {
            meta: None,
            name: Cow::Borrowed("context_read"),
            arguments: Some(arguments),
            task: None,
        },
    ));
    // The token goes into the options: rmcp sets a request's progress
    // token itself, and a `meta` in the params would be a second `_meta`.
    let options = PeerRequestOptions {
        meta: Some(Meta::with_progress_token(token.clone())),
        ..PeerRequestOptions::no_options()
    };
    let response = client
        .send_request_with_option(request, options)
        .await
        .unwrap()
        .await_response()
        .await
        .unwrap();
    let ServerResult::CallToolResult(result) = response else {
        panic!("unexpected response {response:?}")
    };
    let text = result.content[0].as_text().expect("text content").text.clone();
    assert_ne!(result.is_error, Some(true), "{text}");
    let value: Value = serde_json::from_str(&text).unwrap();
    assert!(value.get("id").is_none(), "{text}");
    assert_eq!(value["ok"]["read"]["inputs"][0]["chars"], chars);

    // rmcp runs `on_progress` in independent tasks: wait until they ran.
    let total = (chars + 1) as f64;
    let mut received = Vec::new();
    for _ in 0..40 {
        received = handler.received.lock().unwrap().clone();
        if received.iter().any(|param| param.progress == total) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!received.is_empty(), "no progress notifications");
    for param in &received {
        assert_eq!(param.progress_token, token);
        assert_eq!(param.total, Some(total), "{param:?}");
        assert!(param.progress <= total, "{param:?}");
    }
    let mut progress: Vec<f64> = received.iter().map(|param| param.progress).collect();
    progress.sort_by(f64::total_cmp);
    progress.dedup();
    assert_eq!(progress.len(), received.len(), "repeated progress: {received:?}");
    assert!(
        received
            .iter()
            .any(|param| param.progress == total
                && param.message.as_deref() == Some("saving graph")),
        "no saving notification: {received:?}"
    );
    let _ = client.cancel().await;
}
