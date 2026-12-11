//! Per-request progress subscriptions of a WebSocket (`observe`).

use std::{
    collections::HashMap,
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
    util::sync::lock,
    ApiError,
    Event,
    EventSink,
    ObserveToken,
};
use context_daemon::RequestObserver;
use tokio::{
    sync::mpsc,
    task::JoinHandle,
};

use crate::state::AppState;

/// Progress events of one connection's observed requests buffered before
/// they count as lagged.
const QUEUE_CAPACITY: usize = 256;
/// Requests one connection may observe at once.
pub(super) const MAX_OBSERVED: usize = 16;

/// The requests a connection observes and the task forwarding their events.
/// Dropping it ends the subscriptions.
pub(super) struct Observations {
    events: mpsc::Sender<Event>,
    lagged: Arc<AtomicU64>,
    held: Mutex<HashMap<ObserveToken, RequestObserver>>,
    task: JoinHandle<()>,
}

impl Observations {
    pub(super) fn new(tx: mpsc::Sender<Message>) -> Self {
        let (events, mut queued) = mpsc::channel::<Event>(QUEUE_CAPACITY);
        let lagged = Arc::new(AtomicU64::new(0));
        let dropped = lagged.clone();
        let task = tokio::spawn(async move {
            while let Some(event) = queued.recv().await {
                let skipped = dropped.swap(0, Ordering::Relaxed);
                let lag = (skipped > 0).then(|| Event::Lagged { skipped });
                for event in lag.into_iter().chain(Some(event)) {
                    let Ok(text) = serde_json::to_string(&event) else { continue };
                    if tx.send(Message::Text(text.into())).await.is_err() {
                        return;
                    }
                }
            }
        });
        Self { events, lagged, held: Mutex::default(), task }
    }

    pub(super) fn observe(
        &self,
        state: &AppState,
        token: ObserveToken,
    ) -> Result<(), ApiError> {
        let mut held = lock(&self.held);
        // A request's end ended its observation: only live ones count.
        held.retain(|_, observer| observer.is_live());
        if held.len() >= MAX_OBSERVED {
            return Err(ApiError::InvalidInput(format!(
                "a connection may observe at most {MAX_OBSERVED} requests; unobserve one first"
            )));
        }
        let events = self.events.clone();
        let lagged = self.lagged.clone();
        let sink: EventSink = Arc::new(move |event: &Event| {
            if events.try_send(event.clone()).is_err() {
                lagged.fetch_add(1, Ordering::Relaxed);
            }
        });
        let observer = state.host().observe_request(token.clone(), sink)?;
        held.insert(token, observer);
        Ok(())
    }

    pub(super) fn unobserve(
        &self,
        token: &ObserveToken,
    ) -> bool {
        lock(&self.held).remove(token).is_some()
    }
}

impl Drop for Observations {
    fn drop(&mut self) {
        self.task.abort();
    }
}
