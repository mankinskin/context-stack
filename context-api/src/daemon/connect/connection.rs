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
    response,
};
use crate::{
    ApiError,
    Backend,
    Control,
    ControlReply,
    ErrorResponse,
    Event,
    Session,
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
        backend: Arc<dyn Backend>,
        session: Option<Arc<Session>>,
        remote: Option<RemoteBackend>,
        options: ConnectOptions,
        notes: Vec<String>,
    ) -> Self {
        Self {
            route,
            backend,
            session,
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

    /// Whether requests run in this process.
    pub fn is_in_process(&self) -> bool {
        self.route == Route::InProcess
    }

    /// The backend executing graph commands.
    pub fn backend(&self) -> Arc<dyn Backend> {
        self.backend.clone()
    }

    /// The HTTP client of the daemon or server (streamed reads, events).
    pub fn remote(&self) -> Option<&RemoteBackend> {
        self.remote.as_ref()
    }

    /// The store directory.
    pub fn store(&self) -> &Path {
        &self.options.store
    }

    /// Run a control of the daemon; an error in process.
    pub fn control(
        &self,
        control: Control,
    ) -> Result<ControlReply, ErrorResponse> {
        match &self.remote {
            Some(remote) => remote.control(control),
            None => Err(response(ApiError::Unsupported(
                "controls need the store daemon, and this connection runs in process".into(),
            ))),
        }
    }

    /// Register as a tenant if this connection is not registered yet
    /// (long-lived connections register in [`connect`] on the daemon, and
    /// with their first request on a server); needed for pinned and
    /// exclusive leases. Nothing to do in process.
    pub fn register(&self) -> Result<(), ErrorResponse> {
        match &self.remote {
            Some(remote) => remote.ensure_registered(&self.options.tenant_name, self.options.tenant_kind),
            None => Ok(()),
        }
    }

    /// Open this tenant's event channel (registering first) and call
    /// `on_event` for its events on a background thread: its requests'
    /// events, those of the graphs it leases; its pinned leases last while
    /// the channel is open. The connection keeps the channel, and
    /// [`Connection::reconnect`] reopens it. In process there is no
    /// channel, but the handler is kept for a reconnect that reaches a
    /// daemon.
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
        if let Some(remote) = &self.remote {
            self.register()?;
            *channel = Some(remote.watch_channel(move |event| (lock(&handler))(event))?);
        }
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
    /// mode (§5.7): `start` starts the daemon again, `connect` and `auto`
    /// use a running one (`auto` runs in process only if none runs now),
    /// `off` opens a new session (the old one saves first), a server is
    /// reached again. A long-lived client registers again (`hello`; pinned
    /// leases are lost, which a note says) and the event channel is
    /// reopened. On an error the connection stays as it was, apart from a
    /// closed in-process session; the call can be repeated.
    ///
    /// No request is resent here: a request that failed in transport after
    /// it was sent may have run (the error says its outcome is uncertain),
    /// so only the caller can decide to run it again.
    pub fn reconnect(&mut self) -> Result<(), ErrorResponse> {
        *lock(&self.channel) = None;
        if let Some(session) = &self.session {
            session.shutdown().map_err(response)?;
        }
        let fresh = connect(self.options.clone())?;
        let mut notes = self.take_notes();
        notes.extend(fresh.take_notes());
        if let Some(remote) = self.remote.as_ref().filter(|remote| remote.is_registered()) {
            notes.push(match remote.take_pinned_lost() {
                Some(lost) => format!("reconnected; {lost}"),
                None => "reconnected; registered again".into(),
            });
        }
        self.route = fresh.route;
        self.backend = fresh.backend;
        self.session = fresh.session;
        self.remote = fresh.remote;
        *lock(&self.notes) = notes;
        if let Some(handler) = lock(&self.channel_handler).clone() {
            self.reopen_channel(handler)?;
        }
        Ok(())
    }

    /// Receive `topics` of `graph` (none: no subscription) on a background
    /// thread, daemon and server only. For a registered tenant the
    /// WebSocket is also its event channel: its requests' events and those
    /// of the graphs it leases arrive without a subscription, and its
    /// pinned leases last while the channel is open.
    pub fn watch(
        &self,
        graph: Option<&str>,
        topics: &[Topic],
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<EventWatcher, ErrorResponse> {
        match (&self.remote, graph) {
            (Some(remote), Some(graph)) => remote.watch(graph, topics, on_event),
            (Some(remote), None) => remote.watch_channel(on_event),
            (None, _) => Err(response(ApiError::Unsupported(
                "events of other clients exist only on the daemon or a server".into(),
            ))),
        }
    }

    /// Notes for the user since the last call: another version of the
    /// daemon (once), a renewed registration.
    pub fn take_notes(&self) -> Vec<String> {
        let mut notes = std::mem::take(&mut *lock(&self.notes));
        if let Some(remote) = &self.remote {
            notes.extend(remote.take_notes());
        }
        notes
    }

    /// The load-time hint (§6), once per slow in-process load: `graph test
    /// loaded in 2.2 s; `--daemon start` keeps it loaded`.
    pub fn load_hint(&self) -> Option<String> {
        let (graph, took) = self.session.as_ref()?.take_load_time()?;
        (took > self.options.load_hint_after).then(|| {
            format!(
                "graph {graph} loaded in {:.1} s; `--daemon start` keeps it loaded",
                took.as_secs_f64()
            )
        })
    }

    /// Release the connection: an in-process session saves its graphs, and
    /// a registered long-lived tenant ends itself on the daemon or server
    /// (an error, e.g. from an older daemon, is only logged).
    pub fn close(&self) -> Result<(), ErrorResponse> {
        if self.options.lifetime == Lifetime::LongLived
            && let Some(remote) = self.remote.as_ref().filter(|remote| remote.is_registered())
            && let Err(err) = remote.control(Control::End {})
        {
            tracing::debug!("ending the tenant at exit: {}", err.message);
        }
        match &self.session {
            Some(session) => session.shutdown().map_err(response),
            None => Ok(()),
        }
    }
}
