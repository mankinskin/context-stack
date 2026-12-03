//! WebSocket protocol (`GET /v1/ws`).
//!
//! Text frames, one JSON message each:
//!
//! - `{"id": 1, "command": "info", "graph": "g"}` → `{"id": 1, "ok": ...}`
//!   or `{"id": 1, "error": ...}`; requests run concurrently, responses
//!   may arrive out of order;
//! - `{"id": 2, "subscribe": {"graph": "g", "topics": ["graph_changed"]}}`
//!   → `{"id": 2, "ok": {"subscribed": [...]}}` (no topics: all);
//! - `{"id": 3, "unsubscribe": {"graph": "g"}}` → `{"id": 3, "ok":
//!   {"unsubscribed": "g"}}` (no graph: all);
//! - events of subscribed graphs and topics: `{"event": "graph_changed",
//!   ...}`; a subscriber that falls behind gets `{"event": "lagged",
//!   "skipped": N}`;
//! - `{"id": 4, "control": "lease", ...}` → a control response (the
//!   daemon-wide controls only on the store socket); a command may carry
//!   `"wait_ms"` next to `"id"`.
//!
//! A WebSocket opened with `Authorization: Bearer <tenant_secret>`, or, from
//! a browser, with the subprotocol `context.bearer.<tenant_secret>`, is
//! that tenant's **event channel**: everything the host
//! routes to the tenant arrives without subscribing (progress, `wait` and
//! `wait_end` of its requests; `graph_changed`, `saved` and `graph_busy` of
//! the graphs it leases), and its requests run as the tenant. Subscriptions
//! add daemon-wide events; an event that arrives both ways is sent once.
//!
//! The server pings every connection every `keepalive` (15 s); a peer that
//! sends nothing (not even a pong) for two intervals is dropped, and its
//! tenant falls back to the idle rule.
//!
//! Commands and controls run as tasks of `AppState::requests`, so a
//! shutdown waits for their replies before it closes the WebSockets; a
//! WebSocket opened during a shutdown closes at once.

use std::{
    collections::{
        HashMap,
        HashSet,
        VecDeque,
    },
    sync::{
        atomic::{
            AtomicU64,
            Ordering,
        },
        Arc,
        Mutex,
    },
};

use axum::{
    extract::{
        ws::{
            Message,
            WebSocket,
            WebSocketUpgrade,
        },
        State,
    },
    response::Response as HttpResponse,
    Extension,
};
use context_api::{
    host::{
        Caller,
        ChannelId,
        TenantId,
    },
    ControlRequest,
    ErrorKind,
    Event,
    EventSink,
    Request,
    Topic,
};
use futures_util::{
    SinkExt,
    StreamExt,
};
use serde::Deserialize;
use serde_json::{
    json,
    Value,
};
use tokio::{
    sync::{
        broadcast,
        mpsc,
    },
    task::JoinHandle,
    time::Instant,
};

use crate::{
    routes::{
        error,
        WS_PROTOCOL,
    },
    state::{
        Access,
        AppState,
    },
};

/// Outgoing frames buffered per socket; a full buffer makes the event
/// forwarder wait, so the broadcast receiver lags instead of the server.
const OUTGOING_CAPACITY: usize = 256;
/// Events of a tenant channel buffered before they count as lagged.
const CHANNEL_CAPACITY: usize = 1024;
/// Recently sent events remembered to send an event that arrives through
/// both the tenant channel and a subscription once.
const RECENT_EVENTS: usize = 256;

/// How long a closing WebSocket waits for replies still being sent.
const CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

const ALL_TOPICS: [Topic; 3] =
    [Topic::GraphChanged, Topic::ReadProgress, Topic::Saved];

type Subscriptions = Arc<Mutex<HashMap<String, HashSet<Topic>>>>;

#[derive(Deserialize)]
struct Subscribe {
    graph: String,
    #[serde(default)]
    topics: Vec<Topic>,
}

#[derive(Deserialize)]
struct Unsubscribe {
    #[serde(default)]
    graph: Option<String>,
}

/// Where an event came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Channel,
    Subscription,
}

/// Events sent recently, by source.
#[derive(Clone, Default)]
struct Recent(Arc<Mutex<VecDeque<(Source, String)>>>);

impl Recent {
    /// Whether to send `text`: not if the other source sent it recently.
    fn admit(
        &self,
        source: Source,
        text: &str,
    ) -> bool {
        let mut recent = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = recent
            .iter()
            .position(|(from, sent)| *from != source && sent == text)
        {
            recent.remove(index);
            return false;
        }
        recent.push_back((source, text.to_string()));
        if recent.len() > RECENT_EVENTS {
            recent.pop_front();
        }
        true
    }
}

pub(crate) async fn handler(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    upgrade: WebSocketUpgrade,
) -> HttpResponse {
    let max = state.config().max_body;
    let connections = state.connections().clone();
    // A browser needs one of the offered subprotocols echoed; the one that
    // carries the credential is not, so the credential is not repeated.
    upgrade
        .protocols([WS_PROTOCOL])
        .max_message_size(max)
        .max_frame_size(max)
        .on_upgrade(move |socket| connections.track_future(run(state, caller, access, socket)))
}

/// The connection of one WebSocket.
struct Connection {
    state: AppState,
    caller: Caller,
    access: Access,
    subscriptions: Subscriptions,
    tx: mpsc::Sender<Message>,
}

async fn run(
    state: AppState,
    caller: Caller,
    access: Access,
    socket: WebSocket,
) {
    // Read before the drain check: a socket that passes it was open before
    // the shutdown, and the shutdown's later close reaches it.
    let mut closing = state.closing_receiver();
    let generation = *closing.borrow_and_update();
    if state.host().is_draining() {
        let mut socket = socket;
        let _ = socket.send(Message::Close(None)).await;
        return;
    }
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::channel::<Message>(OUTGOING_CAPACITY);
    let writer = tokio::spawn(async move {
        while let Some(message) = rx.recv().await {
            if sink.send(message).await.is_err() {
                return;
            }
        }
        let _ = sink.close().await;
    });
    let recent = Recent::default();
    let subscriptions = Subscriptions::default();
    let forwarder = tokio::spawn(forward_events(
        state.subscribe(),
        subscriptions.clone(),
        tx.clone(),
        recent.clone(),
    ));
    let channel = match caller {
        Caller::Tenant(tenant) => open_channel(&state, tenant, &tx, &recent),
        Caller::Anonymous => None,
    };
    let connection = Connection {
        state: state.clone(),
        caller,
        access: access.clone(),
        subscriptions,
        tx,
    };
    let keepalive = state.config().keepalive;
    let mut ticker =
        tokio::time::interval_at(Instant::now() + keepalive, keepalive);
    let mut last_seen = Instant::now();
    loop {
        let message = tokio::select! {
            message = stream.next() => message,
            _ = ticker.tick() => {
                if last_seen.elapsed() >= keepalive * 2 {
                    tracing::info!(
                        tenant = %state.caller_label(caller),
                        "websocket missed its keep-alives; dropped"
                    );
                    break;
                }
                // A full buffer means the peer does not read: it will miss
                // the deadline above.
                let _ = connection.tx.try_send(Message::Ping(Default::default()));
                continue;
            },
            _ = closing.wait_for(|current| *current != generation) => break,
            _ = access.ended() => {
                tracing::info!(tenant = %state.caller_label(caller), "websocket closed: its token was revoked or its listener closed");
                break;
            },
        };
        last_seen = Instant::now();
        match message {
            Some(Ok(Message::Text(text))) =>
                connection.handle(text.as_str()).await,
            Some(Ok(Message::Binary(_))) =>
                send_error(
                    &connection.tx,
                    Value::Null,
                    "binary frames are not supported; send JSON text frames",
                )
                .await,
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {},
            Some(Ok(Message::Close(_)) | Err(_)) | None => break,
        }
    }
    if let Some(Channel { tenant, id, task }) = channel {
        state.host().close_channel(tenant, id);
        task.abort();
        tracing::info!(tenant = %state.caller_label(caller), "event channel closed");
    }
    forwarder.abort();
    // The writer ends (and closes the socket) once running requests have
    // sent their responses.
    drop(connection);
    let _ = tokio::time::timeout(CLOSE_WAIT, writer).await;
}

/// An open event channel of a tenant and the task forwarding its events.
struct Channel {
    tenant: TenantId,
    id: ChannelId,
    task: JoinHandle<()>,
}

/// Open the tenant's event channel: the host's sink only queues events
/// (it must not block or call back into the host); a task sends them.
fn open_channel(
    state: &AppState,
    tenant: TenantId,
    tx: &mpsc::Sender<Message>,
    recent: &Recent,
) -> Option<Channel> {
    let (events, mut queued) = mpsc::channel::<Event>(CHANNEL_CAPACITY);
    let lagged = Arc::new(AtomicU64::new(0));
    let dropped = lagged.clone();
    let sink: EventSink = Arc::new(move |event: &Event| {
        if events.try_send(event.clone()).is_err() {
            dropped.fetch_add(1, Ordering::Relaxed);
        }
    });
    let id = state.host().open_channel(tenant, sink).ok()?;
    tracing::info!(tenant = %state.caller_label(Caller::Tenant(tenant)), "event channel opened");
    let tx = tx.clone();
    let recent = recent.clone();
    let task = tokio::spawn(async move {
        while let Some(event) = queued.recv().await {
            let skipped = lagged.swap(0, Ordering::Relaxed);
            if skipped > 0 {
                let lag = serde_json::to_string(&Event::Lagged { skipped })
                    .unwrap_or_default();
                if tx.send(Message::Text(lag.into())).await.is_err() {
                    return;
                }
            }
            let Ok(text) = serde_json::to_string(&event) else {
                continue;
            };
            if recent.admit(Source::Channel, &text)
                && tx.send(Message::Text(text.into())).await.is_err()
            {
                return;
            }
        }
    });
    Some(Channel { tenant, id, task })
}

async fn send_text(
    tx: &mpsc::Sender<Message>,
    text: String,
) {
    let _ = tx.send(Message::Text(text.into())).await;
}

async fn send_error(
    tx: &mpsc::Sender<Message>,
    id: Value,
    message: impl Into<String>,
) {
    let reply =
        json!({ "id": id, "error": error(ErrorKind::InvalidInput, message) });
    send_text(tx, reply.to_string()).await;
}

impl Connection {
    async fn handle(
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
            let Subscribe { graph, topics } =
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
            let topics: Vec<Topic> = if topics.is_empty() {
                ALL_TOPICS.to_vec()
            } else {
                topics
            };
            subscriptions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(graph)
                .or_default()
                .extend(topics.iter().copied());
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
                    subscriptions.lock().unwrap_or_else(|e| e.into_inner());
                match &graph {
                    Some(graph) => {
                        subscriptions.remove(graph);
                    },
                    None => subscriptions.clear(),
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

async fn forward_events(
    mut events: broadcast::Receiver<Event>,
    subscriptions: Subscriptions,
    tx: mpsc::Sender<Message>,
    recent: Recent,
) {
    loop {
        let event = match events.recv().await {
            Ok(event) => {
                let wanted = {
                    let subscriptions =
                        subscriptions.lock().unwrap_or_else(|e| e.into_inner());
                    event.graph().zip(event.topic()).is_some_and(
                        |(graph, topic)| {
                            subscriptions
                                .get(graph)
                                .is_some_and(|topics| topics.contains(&topic))
                        },
                    )
                };
                if !wanted {
                    continue;
                }
                event
            },
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                let subscribed = !subscriptions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty();
                if !subscribed {
                    continue;
                }
                Event::Lagged { skipped }
            },
            Err(broadcast::error::RecvError::Closed) => return,
        };
        let Ok(text) = serde_json::to_string(&event) else {
            continue;
        };
        if !recent.admit(Source::Subscription, &text) {
            continue;
        }
        if tx.send(Message::Text(text.into())).await.is_err() {
            return;
        }
    }
}
