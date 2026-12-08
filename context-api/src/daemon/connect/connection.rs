//! The methods of a [`Connection`]: controls, registration, the event
//! channel, reconnecting and closing.

use std::{
    path::Path,
    sync::{
        Arc,
        Mutex,
    },
};

use super::{
    ChannelHandler,
    ConnectOptions,
    Connection,
    Lifetime,
    Route,
    connect,
};
use crate::{
    Backend,
    Control,
    ControlReply,
    ErrorResponse,
    Event,
    Topic,
    client::{
        EventWatcher,
        RemoteBackend,
    },
    util::sync::lock,
};

impl Connection {
    pub(super) fn new(
        route: Route,
        remote: RemoteBackend,
        options: ConnectOptions,
        notes: Vec<String>,
    ) -> Self {
        Self {
            route,
            backend: Arc::new(remote.clone()),
            remote,
            options,
            notes: Mutex::new(notes),
            channel_handler: Mutex::new(None),
            channel: Mutex::new(None),
        }
    }

    pub fn route(&self) -> &Route {
        &self.route
    }

    /// The backend executing graph commands.
    pub fn backend(&self) -> Arc<dyn Backend> {
        self.backend.clone()
    }

    /// The HTTP client of the daemon or server (streamed reads, events).
    pub fn remote(&self) -> &RemoteBackend {
        &self.remote
    }

    /// The store directory.
    pub fn store(&self) -> &Path {
        &self.options.store
    }

    /// Run a control of the daemon or server.
    pub fn control(
        &self,
        control: Control,
    ) -> Result<ControlReply, ErrorResponse> {
        self.remote.control(control)
    }

    /// Register as a tenant if this connection is not registered yet
    /// (long-lived connections register in [`connect`] on the daemon, and
    /// with their first request on a server); needed for pinned and
    /// exclusive leases.
    pub fn register(&self) -> Result<(), ErrorResponse> {
        self.remote
            .ensure_registered(&self.options.tenant_name, self.options.tenant_kind)
    }

    /// Open this tenant's event channel (registering first) and call
    /// `on_event` for its events on a background thread: its requests'
    /// events, those of the graphs it leases; its pinned leases last while
    /// the channel is open. The connection keeps the channel, and
    /// [`Connection::reconnect`] reopens it.
    pub fn open_channel(
        &self,
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<(), ErrorResponse> {
        let handler: ChannelHandler = Arc::new(Mutex::new(Box::new(on_event)));
        *lock(&self.channel_handler) = Some(handler.clone());
        self.reopen_channel(handler)
    }

    fn reopen_channel(
        &self,
        handler: ChannelHandler,
    ) -> Result<(), ErrorResponse> {
        let mut channel = lock(&self.channel);
        *channel = None;
        self.register()?;
        *channel = Some(self.remote.watch_channel(move |event| (lock(&handler))(event))?);
        Ok(())
    }

    /// Why the event channel of [`Connection::open_channel`] broke (the
    /// daemon stopped or restarted); `None` while it is open or when none
    /// was opened. The owner then calls [`Connection::reconnect`].
    pub fn channel_lost(&self) -> Option<ErrorResponse> {
        lock(&self.channel).as_ref().and_then(EventWatcher::disconnected)
    }

    /// Connect again, for a long-lived front end at a request boundary
    /// (an MCP tool call) after the daemon went away (a request failed
    /// with `Io`, or [`Connection::channel_lost`]). Routes anew by the
    /// mode (§5.7): `start` starts the daemon again, `connect` uses a
    /// running one, a server is reached again. A long-lived client
    /// registers again (`hello`; pinned leases are lost, which a note says)
    /// and the event channel is reopened. On an error the connection stays
    /// as it was; the call can be repeated.
    ///
    /// No request is resent here: a request that failed in transport after
    /// it was sent may have run (the error says its outcome is uncertain),
    /// so only the caller can decide to run it again.
    pub fn reconnect(&mut self) -> Result<(), ErrorResponse> {
        *lock(&self.channel) = None;
        let fresh = connect(self.options.clone())?;
        let mut notes = self.take_notes();
        notes.extend(fresh.take_notes());
        if self.remote.is_registered() {
            notes.push(match self.remote.take_pinned_lost() {
                Some(lost) => format!("reconnected; {lost}"),
                None => "reconnected; registered again".into(),
            });
        }
        self.route = fresh.route;
        self.backend = fresh.backend;
        self.remote = fresh.remote;
        *lock(&self.notes) = notes;
        if let Some(handler) = lock(&self.channel_handler).clone() {
            self.reopen_channel(handler)?;
        }
        Ok(())
    }

    /// Receive `topics` of `graph` (none: no subscription) on a background
    /// thread. For a registered tenant the
    /// WebSocket is also its event channel: its requests' events and those
    /// of the graphs it leases arrive without a subscription, and its
    /// pinned leases last while the channel is open.
    pub fn watch(
        &self,
        graph: Option<&str>,
        topics: &[Topic],
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<EventWatcher, ErrorResponse> {
        match graph {
            Some(graph) => self.remote.watch(graph, topics, on_event),
            None => self.remote.watch_channel(on_event),
        }
    }

    /// Notes for the user since the last call: another version of the
    /// daemon (once), a renewed registration.
    pub fn take_notes(&self) -> Vec<String> {
        let mut notes = std::mem::take(&mut *lock(&self.notes));
        notes.extend(self.remote.take_notes());
        notes
    }

    /// Release the connection: a registered long-lived tenant ends itself
    /// on the daemon or server (an error, e.g. from an older daemon, is
    /// only logged).
    pub fn close(&self) -> Result<(), ErrorResponse> {
        if self.options.lifetime == Lifetime::LongLived
            && self.remote.is_registered()
            && let Err(err) = self.remote.control(Control::End {})
        {
            tracing::debug!("ending the tenant at exit: {}", err.message);
        }
        Ok(())
    }
}
