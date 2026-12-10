//! The event channel of a tenant and the forwarding of subscribed events.

use context_telemetry::fields;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{
            AtomicU64,
            Ordering,
        },
        Arc,
        Mutex,
    },
};

use axum::extract::ws::Message;
use context_api::{
    ApiError,
    util::sync::lock,
    Event,
    EventSink,
};
use context_daemon::{
    Caller,
    ChannelId,
    TenantId,
    TraceWatch,
};
use tokio::{
    sync::{
        broadcast,
        mpsc,
    },
    task::JoinHandle,
};

use super::Subscriptions;
use crate::state::AppState;

/// Events of a tenant channel buffered before they count as lagged.
const CHANNEL_CAPACITY: usize = 1024;
/// Recently sent events remembered to send an event that arrives through
/// both the tenant channel and a subscription once.
const RECENT_EVENTS: usize = 256;

/// Where an event came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Channel,
    Subscription,
}

/// Events sent recently, by source.
#[derive(Clone, Default)]
pub(super) struct Recent(Arc<Mutex<VecDeque<(Source, String)>>>);

impl Recent {
    /// Whether to send `text`: not if the other source sent it recently.
    fn admit(
        &self,
        source: Source,
        text: &str,
    ) -> bool {
        let mut recent = lock(&self.0);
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

/// An open event channel of a tenant and the task forwarding its events.
pub(super) struct Channel {
    pub(super) tenant: TenantId,
    pub(super) id: ChannelId,
    pub(super) task: JoinHandle<()>,
}

/// Open the tenant's event channel: the host's sink only queues events
/// (it must not block or call back into the host); a task sends them.
pub(super) fn open_channel(
    state: &AppState,
    tenant: TenantId,
    tx: &mpsc::Sender<Message>,
    recent: &Recent,
) -> Result<Channel, ApiError> {
    let (events, mut queued) = mpsc::channel::<Event>(CHANNEL_CAPACITY);
    let lagged = Arc::new(AtomicU64::new(0));
    let dropped = lagged.clone();
    let sink: EventSink = Arc::new(move |event: &Event| {
        if events.try_send(event.clone()).is_err() {
            dropped.fetch_add(1, Ordering::Relaxed);
        }
    });
    let id = state.host().open_channel(tenant, sink)?;
    tracing::info!({ fields::TENANT } = %state.caller_label(Caller::Tenant(tenant)), "event channel opened");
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
    Ok(Channel { tenant, id, task })
}

pub(super) async fn forward_events(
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
                        lock(&subscriptions);
                    (matches!(&event, Event::Lagged { .. }) && !subscriptions.is_empty())
                    || event.graph().is_some_and(|graph| {
                        subscriptions.get(graph).is_some_and(|subscription| subscription.admits(&event))
                    })
                };
                if !wanted {
                    continue;
                }
                event
            },
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                let subscribed = !lock(&subscriptions).is_empty();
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

/// The live trace records of a connection: the host traces requests while
/// this is held, and a task forwards the records to the socket.
pub(super) struct TraceStream {
    _watch: TraceWatch,
    task: JoinHandle<()>,
}

impl TraceStream {
    pub(super) fn start(
        state: &AppState,
        subscriptions: Subscriptions,
        tx: mpsc::Sender<Message>,
    ) -> Self {
        let events = state.subscribe_traces();
        Self {
            _watch: state.host().watch_traces(),
            task: tokio::spawn(forward_traces(events, subscriptions, tx)),
        }
    }
}

impl Drop for TraceStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Only this connection lags when it cannot keep up with the records.
async fn forward_traces(
    mut events: broadcast::Receiver<Event>,
    subscriptions: Subscriptions,
    tx: mpsc::Sender<Message>,
) {
    loop {
        let event = match events.recv().await {
            Ok(event @ Event::Lagged { .. }) => event,
            Ok(event) => {
                let wanted = event.graph().is_some_and(|graph| {
                    lock(&subscriptions).get(graph).is_some_and(|subscription| subscription.admits(&event))
                });
                if !wanted {
                    continue;
                }
                event
            },
            Err(broadcast::error::RecvError::Lagged(skipped)) => Event::Lagged { skipped },
            Err(broadcast::error::RecvError::Closed) => return,
        };
        let Ok(text) = serde_json::to_string(&event) else {
            continue;
        };
        if tx.send(Message::Text(text.into())).await.is_err() {
            return;
        }
    }
}
