//! The messages of one WebSocket: commands, controls and subscriptions.

use axum::extract::ws::Message;
use context_api::{
    ControlRequest,
    util::sync::lock,
    ErrorKind,
    ErrorResponse,
    ObserveToken,
    Request,
    Topic,
    TokenPermission,
};
use context_daemon::ExecOptions;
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

const ALL_TOPICS: [Topic; 2] = [Topic::GraphChanged, Topic::Saved];

#[derive(Deserialize)]
struct Subscribe {
    graph: String,
    #[serde(default)]
    topics: Option<Vec<Value>>,
    #[serde(default)]
    names: Vec<String>,
}

fn accepted_topics(requested: Option<Vec<Value>>) -> Vec<Topic> {
    let Some(requested) = requested else {
        return ALL_TOPICS.to_vec();
    };
    if requested.is_empty() {
        return ALL_TOPICS.to_vec();
    }
    let mut accepted = Vec::new();
    for value in requested {
        let Some(name) = value.as_str() else { continue };
        let topic = match name {
            "graph_changed" => Topic::GraphChanged,
            "progress" => Topic::Progress,
            "saved" => Topic::Saved,
            "trace" => Topic::Trace,
            "graph_busy" | "wait" => Topic::GraphBusy,
            _ => continue,
        };
        if !accepted.contains(&topic) {
            accepted.push(topic);
        }
    }
    accepted
}

#[derive(Deserialize)]
struct Observe {
    token: String,
}

impl Observe {
    fn token(value: &Value) -> Result<ObserveToken, String> {
        let observe = Self::deserialize(value).map_err(|err| err.to_string())?;
        ObserveToken::parse(&observe.token)
    }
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
            let Subscribe { graph, topics: requested, names } =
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
            let topics = accepted_topics(requested);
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
        } else if let Some(observe) = value.get("observe") {
            let token = match Observe::token(observe) {
                Ok(token) => token,
                Err(err) => return send_error(tx, id, format!("invalid observe: {err}")).await,
            };
            let reply = match self.access.check(Some(TokenPermission::Query)) {
                Err(refused) => json!({ "id": id, "error": refused }),
                Ok(()) => match self.observations.observe(&self.state, token) {
                    Ok(()) => json!({ "id": id, "ok": { "observing": true } }),
                    Err(err) => json!({ "id": id, "error": ErrorResponse::from(&err) }),
                },
            };
            send_text(tx, reply.to_string()).await;
        } else if let Some(unobserve) = value.get("unobserve") {
            let token = match Observe::token(unobserve) {
                Ok(token) => token,
                Err(err) => return send_error(tx, id, format!("invalid unobserve: {err}")).await,
            };
            let reply = json!({ "id": id, "ok": { "unobserved": self.observations.unobserve(&token) } });
            send_text(tx, reply.to_string()).await;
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
            let observe = match value.as_object_mut().and_then(|map| map.remove("observe_token")) {
                None | Some(Value::Null) => None,
                Some(token) => match token.as_str().map(ObserveToken::parse) {
                    Some(Ok(token)) => Some(token),
                    _ => return send_error(tx, id, "invalid observe_token: expected an observe token").await,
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
                let opts = ExecOptions { wait_ms, observe, ..ExecOptions::default() };
                let response = state.execute_with(caller, &access, request, opts).await;
                if let Ok(text) = serde_json::to_string(&response) {
                    send_text(&tx, text).await;
                }
            });
        }
    }
}
