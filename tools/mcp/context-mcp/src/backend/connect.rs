//! Connecting, reconnecting and routing requests of a [`DaemonClient`].

use std::{
    sync::Arc,
    time::Instant,
};

use context_api::{
    Backend,
    Connection,
    Control,
    ControlReply,
    DaemonMode,
    ErrorKind,
    ErrorResponse,
    EventSink,
    Lifetime,
    Outcome,
    Request,
    Response,
    connect,
    util::sync::lock,
};

use super::{
    DaemonClient,
    START_SPACING,
    errors::{
        unexpected,
        unreachable,
    },
    state::State,
};


/// Opens the tenant's event channel (its pinned leases last while it is
/// open); without one the connection still works.
fn open_channel(connection: Connection) -> Connection {
    if let Err(err) = connection.open_channel(|event| {
        tracing::debug!(?event, "daemon event");
    }) {
        tracing::warn!("no event channel: {}", err.message);
    }
    connection
}

impl DaemonClient {
    /// The connection for the next call and its generation: the current one,
    /// or a new one when there is none, its event channel broke or a request
    /// found the daemon unreachable. Waits of connecting go to `sink`.
    fn backend(
        &self,
        sink: Option<EventSink>,
    ) -> Result<(Arc<dyn Backend>, u64), ErrorResponse> {
        let mut state = lock(&self.state);
        if let Some(connection) = state.live() {
            return Ok((connection.backend(), state.generation));
        }
        self.establish(&mut state, false, sink)?;
        let connection = state.connection.as_ref().expect("connected");
        Ok((connection.backend(), state.generation))
    }

    /// Connect, or reconnect an existing connection. `force_start`
    /// (`context_daemon start`) connects anew in mode `start`.
    pub(super) fn establish(
        &self,
        state: &mut State,
        force_start: bool,
        sink: Option<EventSink>,
    ) -> Result<(), ErrorResponse> {
        let start = force_start || self.options.daemon == DaemonMode::Start;
        if start
            && let Some((at, error)) = &state.failed
            && at.elapsed() < START_SPACING
        {
            return Err(error.clone());
        }
        *lock(&self.observer) = sink;
        let mut options = self.options.clone();
        if force_start {
            options.daemon = DaemonMode::Start;
        }
        let result = match &mut state.connection {
            Some(connection) if !force_start => connection.reconnect(),
            Some(connection) => connect(options).and_then(|fresh| {
                connection.close()?;
                *connection = open_channel(fresh);
                Ok(())
            }),
            None => connect(options).map(|connection| {
                state.connection = Some(open_channel(connection));
            }),
        };
        *lock(&self.observer) = None;
        match result {
            Ok(()) => {
                state.failed = None;
                state.stale = false;
                state.generation += 1;
                Ok(())
            },
            Err(mut error) => {
                if matches!(
                    error.kind,
                    ErrorKind::DaemonUnavailable | ErrorKind::DaemonIncompatible
                ) {
                    error.hints.push(format!(
                        "to troubleshoot from a terminal: context-cli --store {} daemon status",
                        self.options.store.display()
                    ));
                }
                if start {
                    state.failed = Some((Instant::now(), error.clone()));
                }
                Err(error)
            },
        }
    }

    pub(super) fn run(
        &self,
        request: Request,
        sink: Option<EventSink>,
    ) -> Response {
        let id = request.id;
        if let Some(graph) = request.command.graph() {
            lock(&self.state).leased.insert(graph.to_string());
        }
        let mut retried = false;
        loop {
            let (backend, generation) = match self.backend(sink.clone()) {
                Ok(connected) => connected,
                Err(error) => {
                    return Response {
                        id,
                        outcome: Outcome::Error(error),
                    };
                },
            };
            let response = match &sink {
                Some(sink) => backend.execute_observed(request.clone(), sink.clone()),
                None => backend.execute(request.clone()),
            };
            let unreachable = matches!(&response.outcome, Outcome::Error(error) if unreachable(error));
            if unreachable && !retried {
                retried = true;
                self.mark_stale(generation);
                continue;
            }
            return response;
        }
    }

    fn mark_stale(
        &self,
        generation: u64,
    ) {
        let mut state = lock(&self.state);
        if state.generation == generation {
            state.stale = true;
        }
    }

    /// The HTTP client of the connection, when it runs on a daemon or
    /// server.
    pub(super) fn remote(&self) -> Option<context_api::client::RemoteBackend> {
        lock(&self.state)
            .connection
            .as_ref()
            .map(|connection| connection.remote().clone())
    }

    /// A control of the connection's tenant (connecting first).
    pub(super) fn tenant_control(
        &self,
        control: &Control,
        sink: Option<EventSink>,
    ) -> Result<ControlReply, ErrorResponse> {
        let mut retried = false;
        loop {
            let (_, generation) = self.backend(sink.clone())?;
            let Some(remote) = self.remote() else {
                return Err(unexpected("connecting"));
            };
            let result = match &sink {
                Some(sink) => remote.control_observed(control.clone(), sink.clone()),
                None => remote.control(control.clone()),
            };
            match result {
                Err(error) if unreachable(&error) && !retried => {
                    retried = true;
                    self.mark_stale(generation);
                },
                other => return other,
            }
        }
    }

    /// Run `f` on an anonymous connection to the running daemon (mode
    /// `connect`).
    pub(super) fn anonymous<T>(
        &self,
        f: impl FnOnce(&context_api::client::RemoteBackend) -> Result<T, ErrorResponse>,
    ) -> Result<T, ErrorResponse> {
        let mut options = self.options.clone();
        options.daemon = DaemonMode::Connect;
        options.lifetime = Lifetime::OneShot;
        options.accept_other_protocol = true;
        options.events = None;
        let connection = connect(options)?;
        f(connection.remote())
    }
}
