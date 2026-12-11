//! Event subscriptions of a [`RemoteBackend`] and the [`EventWatcher`]
//! threads that run them.

use std::{
    sync::{
        Arc,
        Mutex,
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
    thread::JoinHandle,
    time::Duration,
};

use super::{
    RemoteBackend,
    WATCH_POLL,
    events::EventStream,
    transport::Endpoint,
};
use crate::{
    ErrorResponse,
    Event,
    ObserveToken,
    Topic,
    util::sync::lock,
};

impl RemoteBackend {
    /// Open a WebSocket and subscribe to `topics` (all if empty) of `graph`.
    /// A registered tenant's WebSocket is also its event channel: it
    /// receives the tenant's request events and the events of the graphs
    /// it leases.
    pub fn subscribe(
        &self,
        graph: &str,
        topics: &[Topic],
    ) -> Result<EventStream, ErrorResponse> {
        let mut stream = self.events()?;
        stream.subscribe(graph, topics)?;
        Ok(stream)
    }

    /// A WebSocket without subscriptions.
    pub fn events(&self) -> Result<EventStream, ErrorResponse> {
        self.send(|credential| match &self.endpoint {
            Endpoint::Tcp => EventStream::connect(&self.url, credential),
            #[cfg(unix)]
            Endpoint::Unix { socket, uid } => EventStream::connect_unix(socket, *uid, credential),
        })
    }

    /// Subscribe and call `on_event` for every event on a background
    /// thread until the returned watcher is dropped. The subscription is
    /// active when this returns.
    pub fn watch(
        &self,
        graph: &str,
        topics: &[Topic],
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<EventWatcher, ErrorResponse> {
        Ok(EventWatcher::spawn(self.subscribe(graph, topics)?, on_event))
    }

    /// Open a WebSocket without subscriptions and call `on_event` for its
    /// events until the watcher is dropped: for a registered tenant, its
    /// event channel (its requests' events, events of the graphs it
    /// leases), which also keeps its pinned leases.
    pub fn watch_channel(
        &self,
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<EventWatcher, ErrorResponse> {
        Ok(EventWatcher::spawn(self.events()?, on_event))
    }

    /// Watch the `progress` events of the one request that carries `token`
    /// (send it with [`Self::execute_with`], [`Self::read_framed_with`] or
    /// [`Self::control_observed`]). The daemon delivers them to the
    /// subscriber that named the token, so the client needs no tenant; the
    /// socket is the client's own (no tenant channel) and the subscription
    /// is active when this returns.
    pub fn watch_request(
        &self,
        token: &ObserveToken,
        mut on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<EventWatcher, ErrorResponse> {
        let mut stream = match &self.endpoint {
            Endpoint::Tcp => EventStream::connect(&self.url, self.token.as_deref()),
            #[cfg(unix)]
            Endpoint::Unix { socket, uid } => EventStream::connect_unix(socket, *uid, None),
        }?;
        stream.observe(token)?;
        Ok(EventWatcher::spawn(stream, move |event| {
            if matches!(event, Event::Progress { .. }) {
                on_event(event);
            }
        }))
    }
}

/// A background subscription started by [`RemoteBackend::watch`]; stops
/// (and closes its WebSocket) when dropped. If the connection breaks (the
/// daemon stopped), the watcher ends and [`EventWatcher::disconnected`]
/// reports why; its owner reconnects (`Connection::reconnect`).
pub struct EventWatcher {
    stop: Arc<AtomicBool>,
    lost: Arc<Mutex<Option<ErrorResponse>>>,
    thread: Option<JoinHandle<()>>,
}

impl EventWatcher {
    fn spawn(
        mut stream: EventStream,
        mut on_event: impl FnMut(Event) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let lost = Arc::new(Mutex::new(None));
        let report = lost.clone();
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                match stream.recv_timeout(Some(WATCH_POLL)) {
                    Ok(Some(event)) => on_event(event),
                    Ok(None) => {},
                    Err(err) => {
                        tracing::warn!("event channel to {} lost: {}", stream.url, err.message);
                        *lock(&report) = Some(err);
                        return;
                    },
                }
            }
            // Deliver what already arrived (events sent before the reply
            // that ended the watch), for at most one more poll interval.
            let drain = std::time::Instant::now() + WATCH_POLL;
            while std::time::Instant::now() < drain
                && let Ok(Some(event)) = stream.recv_timeout(Some(Duration::from_millis(5)))
            {
                on_event(event);
            }
            stream.close();
        });
        Self {
            stop,
            lost,
            thread: Some(thread),
        }
    }

    /// Why the event channel ended, once the connection broke (`None`
    /// while it is open). Events of that channel no longer arrive, and a
    /// tenant's pinned leases may lapse.
    pub fn disconnected(&self) -> Option<ErrorResponse> {
        lock(&self.lost).clone()
    }
}

impl Drop for EventWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
