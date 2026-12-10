//! `observe`: the progress of one request goes to the subscriber that named
//! the request's token, on public listeners too, and to nobody else.

mod common;

use std::time::Duration;

use common::*;
use serde_json::{
    json,
    Value,
};

const A: &str = "aaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbb";
const GUESSED: &str = "1234567890123456";

fn read(
    id: u64,
    graph: &str,
) -> Value {
    json!({
        "id": id, "command": "read", "graph": graph, "create": true,
        "inputs": [{ "kind": "text", "text": "abcabd".repeat(200) }]
    })
}

async fn execute_with(
    server: &TestServer,
    token: Option<&str>,
    body: Value,
) -> Value {
    let mut request = server.client.post(server.url("/v1/execute")).json(&body);
    if let Some(token) = token {
        request = request.header("x-context-observe", token);
    }
    decode(request.send().await.unwrap()).await.1
}

async fn observe(
    ws: &mut Ws,
    id: u64,
    token: &str,
) -> Value {
    ws.send(json!({ "id": id, "observe": { "token": token } })).await;
    ws.until_id(id).await.1
}

/// Every message that arrives within `quiet` of the previous one.
async fn drain(
    ws: &mut Ws,
    quiet: Duration,
) -> Vec<Value> {
    let mut messages = Vec::new();
    while let Ok(message) = tokio::time::timeout(quiet, ws.recv()).await {
        messages.push(message);
    }
    messages
}

fn progress_of(messages: &[Value]) -> Vec<(Value, Value)> {
    messages
        .iter()
        .filter(|message| message["event"] == "progress")
        .map(|message| (message["request_id"].clone(), message["graph"].clone()))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_anonymous_requests_progress_reaches_only_its_observer() {
    let server = TestServer::start().await;
    let mut owner = server.ws().await;
    let mut other = server.ws().await;
    let mut neighbour = server.ws().await;
    assert_eq!(observe(&mut owner, 1, A).await["ok"]["observing"], true);
    assert_eq!(observe(&mut other, 1, GUESSED).await["ok"]["observing"], true);
    assert_eq!(observe(&mut neighbour, 1, B).await["ok"]["observing"], true);

    // The same wire id on two graphs: the tokens tell the requests apart.
    let (first, second, untagged) = tokio::join!(
        execute_with(&server, Some(A), read(7, "g")),
        execute_with(&server, Some(B), read(7, "h")),
        execute_with(&server, None, read(7, "i")),
    );
    for reply in [&first, &second, &untagged] {
        assert!(reply.get("ok").is_some(), "{reply}");
    }

    let owner = progress_of(&drain(&mut owner, Duration::from_millis(400)).await);
    assert!(!owner.is_empty(), "the observer got no progress");
    assert!(owner.iter().all(|(id, graph)| *id == 7 && graph == "g"), "{owner:?}");
    let neighbour = progress_of(&drain(&mut neighbour, Duration::from_millis(100)).await);
    assert!(!neighbour.is_empty() && neighbour.iter().all(|(_, graph)| graph == "h"), "{neighbour:?}");
    let other = drain(&mut other, Duration::from_millis(100)).await;
    assert!(other.is_empty(), "a guessed token received progress: {other:?}");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn websocket_requests_carry_their_token_too() {
    let server = TestServer::start().await;
    let mut observer = server.ws().await;
    observe(&mut observer, 1, A).await;
    let mut requester = server.ws().await;
    let mut request = read(5, "g");
    request["observe_token"] = json!(A);
    requester.send(request).await;
    let reply = requester.until_id(5).await.1;
    assert!(reply.get("ok").is_some(), "{reply}");
    let seen = progress_of(&drain(&mut observer, Duration::from_millis(400)).await);
    assert!(!seen.is_empty() && seen.iter().all(|(id, graph)| *id == 5 && graph == "g"), "{seen:?}");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn observations_are_capped_and_end_with_the_subscriber() {
    let server = TestServer::start().await;
    let mut ws = server.ws().await;
    let tokens: Vec<String> = (0..16).map(|n| format!("token-{n:02}-xxxxxxxx")).collect();
    for (n, token) in tokens.iter().enumerate() {
        assert_eq!(observe(&mut ws, n as u64 + 1, token).await["ok"]["observing"], true);
    }
    assert_eq!(error_kind(&observe(&mut ws, 100, A).await), "invalid_input");
    ws.send(json!({ "id": 101, "unobserve": { "token": tokens[0] } })).await;
    assert_eq!(ws.until_id(101).await.1["ok"]["unobserved"], true);
    assert_eq!(observe(&mut ws, 102, A).await["ok"]["observing"], true);

    let mut second = server.ws().await;
    assert_eq!(error_kind(&observe(&mut second, 1, A).await), "invalid_input", "a taken token");
    assert_eq!(error_kind(&observe(&mut second, 2, "short").await), "invalid_input");
    drop(ws);
    // The closed connection gave its tokens back.
    let mut freed = false;
    for id in 3..60 {
        if observe(&mut second, id, A).await.get("ok").is_some() {
            freed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(freed, "tokens of a closed connection stayed taken");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn observing_needs_the_query_permission() {
    let server = TestServer::start().await;
    let writer = issue_token(&server, "writer", &["write"]).await;
    let reader = issue_token(&server, "reader", &["query"]).await;
    let url = format!("{}/v1/ws", server.url.replacen("http", "ws", 1));
    let mut ws = Ws::connect_with(&url, Some(&writer)).await;
    assert_eq!(error_kind(&observe(&mut ws, 1, A).await), "forbidden");
    let mut ws = Ws::connect_with(&url, Some(&reader)).await;
    assert_eq!(observe(&mut ws, 1, A).await["ok"]["observing"], true);

    let bad = server.client.post(server.url("/v1/execute")).header("x-context-observe", "short").json(&read(1, "g")).send().await.unwrap();
    assert_eq!(bad.status(), 400);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finished_requests_free_their_places_on_a_long_lived_connection() {
    let server = TestServer::start().await;
    let mut ws = server.ws().await;
    for n in 0..20u64 {
        let token = format!("sequential-token-{n:02}");
        assert_eq!(observe(&mut ws, 100 + n, &token).await["ok"]["observing"], true, "request {n}");
        let reply = execute_with(&server, Some(&token), read(n, "g")).await;
        assert!(reply.get("ok").is_some(), "{reply}");
        // The place is free once the host has dropped the finished request.
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    server.stop().await;
}
