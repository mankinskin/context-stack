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
//! - the topic `trace` (never in "all topics"; store socket only, and the
//!   token permission of a query) sends `{"event": "trace", "graph",
//!   "request", "trace", "record"}` with the trace/v1 lines of the requests
//!   that start after the subscription, as their trace files get them;
//!   `trace` identifies one request's stream (span ids repeat across
//!   streams) and equals `trace` in the file header. The records have their
//!   own queue: a subscriber that falls behind gets `lagged`, other
//!   subscribers do not. `subscribe` takes the optional filter `names`
//!   (span and event names);
//! - `{"id": 4, "observe": {"token": "..."}}` → `{"id": 4, "ok":
//!   {"observing": true}}` sends the `progress` events of the one request
//!   (any graph) that carries the same token (`X-Context-Observe` on
//!   `POST /v1/execute` and the read route, `"observe_token"` next to
//!   `"id"` of a command here), before or while it runs, and of
//!   no other request; `{"unobserve": {"token": "..."}}` ends it, and so does
//!   the request's end. The token (16 to 64 characters) is chosen by the
//!   requester and unguessable (`ObserveToken::generate`), so nobody sees
//!   another caller's progress. It needs the query permission and is served
//!   on public listeners too; a connection observes at most 16 requests, with
//!   a queue of its own (`lagged` when it overflows). The client needs no
//!   tenant;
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
//! Excess channels for a tenant are closed with a policy violation.
//!
//! The server pings every connection every `keepalive` (15 s); a peer that
//! sends nothing (not even a pong) for two intervals is dropped, and its
//! tenant falls back to the idle rule.
//!
//! Commands and controls run as tasks of `AppState::requests`, so a
//! shutdown waits for their replies before it closes the WebSockets; a
//! WebSocket opened during a shutdown closes at once.

mod channel;
mod connection;
mod observe;
mod subscriptions;

use context_telemetry::fields;
use std::sync::Mutex;

use axum::{
    extract::{
        ws::{
            CloseFrame,
            Message,
            WebSocket,
            WebSocketUpgrade,
            close_code,
        },
        State,
    },
    response::Response as HttpResponse,
    Extension,
};
use context_daemon::Caller;
use futures_util::{
    SinkExt,
    StreamExt,
};
use serde_json::Value;
use tokio::{
    sync::mpsc,
    time::Instant,
};

use self::{
    channel::{
        forward_events,
        open_channel,
        Channel,
        Recent,
        TraceStream,
    },
    connection::send_error,
    observe::Observations,
    subscriptions::Subscriptions,
};
use crate::{
    routes::WS_PROTOCOL,
    state::{
        Access,
        AppState,
    },
};

/// Outgoing frames buffered per socket; a full buffer makes the event
/// forwarder wait, so the broadcast receiver lags instead of the server.
const OUTGOING_CAPACITY: usize = 256;

/// How long a closing WebSocket waits for replies still being sent.
const CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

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
    /// Held while a `trace` subscription exists: requests are traced live.
    trace_stream: Mutex<Option<TraceStream>>,
    observations: Observations,
    tx: mpsc::Sender<Message>,
}

async fn run(
    state: AppState,
    caller: Caller,
    access: Access,
    mut socket: WebSocket,
) {
    // Read before the drain check: a socket that passes it was open before
    // the shutdown, and the shutdown's later close reaches it.
    let mut closing = state.closing_receiver();
    let generation = *closing.borrow_and_update();
    if state.host().is_draining() {
        let _ = socket.send(Message::Close(None)).await;
        return;
    }
    let (tx, mut rx) = mpsc::channel::<Message>(OUTGOING_CAPACITY);
    let recent = Recent::default();
    let channel = match caller {
        Caller::Tenant(tenant) => match open_channel(&state, tenant, &tx, &recent) {
            Ok(channel) => Some(channel),
            Err(error) => {
                let mut reason = error.to_string();
                reason.truncate(reason.floor_char_boundary(123));
                let _ = socket.send(Message::Close(Some(CloseFrame {
                    code: close_code::POLICY,
                    reason: reason.into(),
                }))).await;
                return;
            },
        },
        Caller::Anonymous => None,
    };
    let (mut sink, mut stream) = socket.split();
    let writer = tokio::spawn(async move {
        while let Some(message) = rx.recv().await {
            if sink.send(message).await.is_err() {
                return;
            }
        }
        let _ = sink.close().await;
    });
    let subscriptions = Subscriptions::default();
    let forwarder = tokio::spawn(forward_events(
        state.subscribe(),
        subscriptions.clone(),
        tx.clone(),
        recent.clone(),
    ));
    let connection = Connection {
        state: state.clone(),
        caller,
        access: access.clone(),
        subscriptions,
        trace_stream: Mutex::new(None),
        observations: Observations::new(tx.clone()),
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
                tracing::info!({ fields::TENANT } = %state.caller_label(caller), "websocket closed: its token was revoked or its listener closed");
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
        tracing::info!({ fields::TENANT } = %state.caller_label(caller), "event channel closed");
    }
    forwarder.abort();
    // The writer ends (and closes the socket) once running requests have
    // sent their responses.
    drop(connection);
    let _ = tokio::time::timeout(CLOSE_WAIT, writer).await;
}
