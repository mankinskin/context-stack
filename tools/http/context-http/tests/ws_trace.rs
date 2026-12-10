//! The live `trace` topic over WebSocket: served on the store socket only,
//! with the lines of the request trace file.

mod common;

use std::{collections::BTreeMap, time::Duration};

use context_http::EVENT_CAPACITY;

use common::*;
use futures_util::{
    SinkExt,
    StreamExt,
};
use serde_json::{
    json,
    Value,
};
use tokio::net::UnixStream;
use tokio_tungstenite::{
    tungstenite::Message,
    WebSocketStream,
};

async fn admin_ws(server: &TestServer) -> WebSocketStream<UnixStream> {
    let stream = UnixStream::connect(server.store().join(".daemon.sock")).await.unwrap();
    let (ws, _) = tokio_tungstenite::client_async("ws://localhost/v1/ws", stream).await.expect("ws connects");
    ws
}

async fn send(
    ws: &mut WebSocketStream<UnixStream>,
    value: Value,
) {
    ws.send(Message::Text(value.to_string().into())).await.unwrap();
}

async fn recv(ws: &mut WebSocketStream<UnixStream>) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(60), ws.next())
            .await
            .expect("ws message in time")
            .expect("ws open")
            .expect("ws message");
        if let Message::Text(text) = message {
            return serde_json::from_str(text.as_str()).unwrap();
        }
    }
}

fn read(
    id: u64,
    text: &str,
) -> Value {
    json!({ "id": id, "command": "read", "graph": "g", "create": true, "inputs": [{ "kind": "text", "text": text }] })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trace_subscriptions_are_refused_on_public_listeners() {
    let server = TestServer::start().await;
    let mut ws = server.ws().await;
    ws.send(json!({ "id": 1, "subscribe": { "graph": "g", "topics": ["trace"] } })).await;
    let (_, reply) = ws.until_id(1).await;
    assert_eq!(error_kind(&reply), "forbidden", "{reply}");

    let reader = issue_token(&server, "reader", &["query", "write", "delete"]).await;
    let url = format!("{}/v1/ws", server.url.replacen("http", "ws", 1));
    let mut ws = Ws::connect_with(&url, Some(&reader)).await;
    ws.send(json!({ "id": 1, "subscribe": { "graph": "g", "topics": ["saved", "trace"] } })).await;
    let (_, reply) = ws.until_id(1).await;
    assert_eq!(error_kind(&reply), "forbidden", "{reply}");

    // Nothing was subscribed, and the refused topic started no live tracing.
    ws.send(read(2, "abcabcab")).await;
    let (events, _) = ws.until_id(2).await;
    assert!(events.iter().all(|event| event["event"] != "trace"), "{events:?}");
    server.stop().await;
}

/// Collects trace events until `streams` streams ended and `replies`
/// replies arrived; returns the records by `trace` and the other events.
async fn collect(
    ws: &mut WebSocketStream<UnixStream>,
    streams: usize,
    replies: usize,
) -> (BTreeMap<u64, Vec<Value>>, Vec<Value>) {
    let mut records: BTreeMap<u64, Vec<Value>> = BTreeMap::new();
    let mut others = Vec::new();
    let (mut ended, mut answered) = (0, 0);
    while ended < streams || answered < replies {
        let message = recv(ws).await;
        match message["event"].as_str() {
            Some("trace") => {
                let record = message["record"].clone();
                ended += usize::from(record["rec"] == "span_close" && record["span"] == 1);
                records.entry(message["trace"].as_u64().unwrap()).or_default().push(record);
            },
            Some(_) => others.push(message),
            None => answered += 1,
        }
    }
    (records, others)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_are_separate_streams() {
    let server = TestServer::start().await;
    let mut ws = admin_ws(&server).await;
    send(&mut ws, json!({ "id": 1, "subscribe": { "graph": "g", "topics": ["trace"] } })).await;
    assert_eq!(recv(&mut ws).await["ok"]["subscribed"], json!(["trace"]));

    // The same request id twice: the stream id tells the requests apart.
    send(&mut ws, read(5, "abcabcab")).await;
    send(&mut ws, read(5, "xyzxyzxy")).await;
    let (streams, _) = collect(&mut ws, 2, 2).await;
    assert_eq!(streams.len(), 2);
    for records in streams.values() {
        assert_eq!((records[0]["rec"].as_str(), records[0]["name"].as_str()), (Some("span_new"), Some("request")));
        assert_eq!(records.iter().filter(|record| record["rec"] == "span_close" && record["span"] == 1).count(), 1);
        let names: Vec<_> = records.iter().filter_map(|record| record["name"].as_str()).collect();
        assert!(names.contains(&"read.step"), "{names:?}");
    }

    send(&mut ws, json!({ "id": 2, "unsubscribe": { "graph": "g" } })).await;
    send(&mut ws, read(6, "abcabcab")).await;
    loop {
        let message = recv(&mut ws).await;
        assert_ne!(message["event"], "trace", "{message}");
        if message["id"] == 6 {
            break;
        }
    }
    server.stop().await;
}

/// A burst of records larger than the event broadcast arrives complete, and
/// the event broadcast (which other subscribers read) sees none of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_trace_burst_neither_lags_the_trace_subscriber_nor_other_subscribers() {
    let server = TestServer::start().await;
    let mut watcher = admin_ws(&server).await;
    send(&mut watcher, json!({ "id": 1, "subscribe": { "graph": "g", "topics": ["trace"] } })).await;
    recv(&mut watcher).await;
    // Never read during the burst: it lags if the burst enters its channel.
    let mut others = server.state.subscribe();

    send(&mut watcher, read(2, &corpus(400))).await;
    let (streams, events) = collect(&mut watcher, 1, 1).await;
    let records = streams.into_values().next().unwrap();
    assert!(records.len() > EVENT_CAPACITY + 256, "the burst is larger than the event channel: {}", records.len());
    assert!(events.iter().all(|event| event["event"] != "lagged"), "trace subscriber lagged");

    loop {
        match others.try_recv() {
            Ok(event) => assert!(!matches!(event, context_api::Event::Trace { .. }), "{event:?}"),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
            Err(error) => panic!("other subscribers lag: {error}"),
        }
    }
    server.stop().await;
}
