//! The messages of one WebSocket: commands, controls and subscriptions.

use axum::extract::ws::Message;
use context_api::{
    ControlRequest,
    util::sync::lock,
    ErrorKind,
    Request,
    Topic,
    TokenPermission,
};
use serde::Deserialize;
use serde_json::{
    json,
    Value,
};
use tokio::sync::mpsc;

use super::{
    channel::TraceStream,
    subscriptions::{
        Subscription,
        TraceFilter,
    },
    Connection,
};
use crate::{
    routes::error,
    state::Scope,
};

const ALL_TOPICS: [Topic; 3] =
    [Topic::GraphChanged, Topic::ReadProgress, Topic::Saved];

#[derive(Deserialize)]
struct Subscribe {
    graph: String,
    #[serde(default)]
    topics: Vec<Topic>,
    #[serde(default)]
    names: Vec<String>,
}

#[derive(Deserialize)]
struct Unsubscribe {
    #[serde(default)]
    graph: Option<String>,
}

async fn send_text(
    tx: &mpsc::Sender<Message>,
    text: String,
) {
    let _ = tx.send(Message::Text(text.into())).await;
}

pub(super) async fn send_error(
    tx: &mpsc::Sender<Message>,
    id: Value,
    message: impl Into<String>,
) {
    let reply =
        json!({ "id": id, "error": error(ErrorKind::InvalidInput, message) });
    send_text(tx, reply.to_string()).await;
}

impl Connection {
    pub(super) async fn handle(
        &self,
        text: &str,
    ) {
        let tx = &self.tx;
        let subscriptions = &self.subscriptions;
        let mut value: Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(err) =>
                return send_error(tx, Value::Null, format!("invalid JSON: {err}"))
                    .await,
        };
        let id = value.get("id").cloned().unwrap_or(Value::Null);
        if let Some(subscribe) = value.get("subscribe") {
            let Subscribe { graph, topics, names } =
                match Subscribe::deserialize(subscribe) {
                    Ok(subscribe) => subscribe,
                    Err(err) =>
                        return send_error(
                            tx,
                            id,
                            format!("invalid subscribe: {err}"),
                        )
                        .await,
                };
            // Events carry the progress and changes of a graph: reading them
            // needs what a query of the graph needs.
            if let Err(refused) = self.access.check(Some(TokenPermission::Query)) {
                let reply = json!({ "id": id, "error": refused });
                return send_text(tx, reply.to_string()).await;
            }
            // Trace records carry graph content: served like the trace-log
            // commands, on the store socket only.
            if topics.contains(&Topic::Trace) && self.access.scope() == Scope::Client {
                let refused = error(
                    ErrorKind::Forbidden,
                    "the trace topic is served on the store socket only (not on public listeners)",
                );
                return send_text(tx, json!({ "id": id, "error": refused }).to_string()).await;
            }
            let topics: Vec<Topic> = if topics.is_empty() {
                ALL_TOPICS.to_vec()
            } else {
                topics
            };
            lock(&subscriptions)
                .entry(graph)
                .or_default()
                .add(&topics, TraceFilter { names });
            if topics.contains(&Topic::Trace) {
                lock(&self.trace_stream).get_or_insert_with(|| {
                    TraceStream::start(&self.state, subscriptions.clone(), tx.clone())
                });
            }
            send_text(
                tx,
                json!({ "id": id, "ok": { "subscribed": topics } }).to_string(),
            )
            .await;
        } else if let Some(unsubscribe) = value.get("unsubscribe") {
            let Unsubscribe { graph } = match Unsubscribe::deserialize(unsubscribe)
            {
                Ok(unsubscribe) => unsubscribe,
                Err(err) =>
                    return send_error(
                        tx,
                        id,
                        format!("invalid unsubscribe: {err}"),
                    )
                    .await,
            };
            {
                let mut subscriptions =
                    lock(&subscriptions);
                match &graph {
                    Some(graph) => {
                        subscriptions.remove(graph);
                    },
                    None => subscriptions.clear(),
                }
                if !subscriptions.values().any(Subscription::traces) {
                    lock(&self.trace_stream).take();
                }
            }
            send_text(
                tx,
                json!({ "id": id, "ok": { "unsubscribed": graph } }).to_string(),
            )
            .await;
        } else if value.get("control").is_some() {
            let request = match ControlRequest::deserialize(&value) {
                Ok(request) => request,
                Err(err) =>
                    return send_error(tx, id, format!("invalid control: {err}"))
                        .await,
            };
            let (state, caller, access) = (self.state.clone(), self.caller, self.access.clone());
            let tx = tx.clone();
            self.state.requests().spawn(async move {
                let response = state.control(caller, &access, request).await;
                if let Ok(text) = serde_json::to_string(&response) {
                    send_text(&tx, text).await;
                }
            });
        } else {
            let wait_ms = match value.as_object_mut().and_then(|map| map.remove("wait_ms")) {
                None | Some(Value::Null) => None,
                Some(wait) => match wait.as_u64() {
                    Some(ms) => Some(ms),
                    None => {
                        let message = format!("invalid wait_ms {wait}: expected a number");
                        return send_error(tx, id, message).await;
                    },
                },
            };
            let request = match Request::deserialize(&value) {
                Ok(request) => request,
                Err(err) =>
                    return send_error(tx, id, format!("invalid request: {err}"))
                        .await,
            };
            let (state, caller, access) = (self.state.clone(), self.caller, self.access.clone());
            let tx = tx.clone();
            self.state.requests().spawn(async move {
                let response = state.execute_as(caller, &access, request, wait_ms).await;
                if let Ok(text) = serde_json::to_string(&response) {
                    send_text(&tx, text).await;
                }
            });
        }
    }
}
