//! The MCP server as a client of the store daemon (plan §5.5, §5.9).
//!
//! [`DaemonClient`] is the backend of `context-mcp`'s stdio server. It
//! connects through [`context_api::connect`] lazily, before the first graph
//! tool call, and routes by `--daemon`. It never builds a session or a
//! socket client itself.
//!
//! Recovery happens at tool-call boundaries (a call is the unit that can be
//! repeated): before a call, a lost event channel ([`Connection::channel_lost`])
//! makes it [`Connection::reconnect`]. A request that failed because the
//! daemon could not be reached is repeated once on the new connection; a
//! request whose outcome is uncertain (it was sent, then the connection
//! broke) never is.

use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        Mutex,
        MutexGuard,
    },
    time::{
        Duration,
        Instant,
    },
};

use context_api::{
    ApiError,
    Backend,
    ConnectOptions,
    Connection,
    Control,
    ControlReply,
    DaemonMode,
    ErrorKind,
    ErrorResponse,
    Event,
    EventSink,
    Lifetime,
    Outcome,
    Request,
    Response,
    Route,
    TenantKind,
    connect,
    connect::daemon_running,
};
use serde_json::{
    Value,
    json,
};

use crate::{
    McpConfig,
    params::DaemonAction,
    server::Controls,
};

/// Failed start attempts are at least this far apart; a call inside the
/// interval gets the previous error (§5.5).
pub const START_SPACING: Duration = Duration::from_secs(2);

/// How long `context_daemon stop` waits for the daemon to exit.
const STOP_WAIT: Duration = Duration::from_secs(5);

const MCP_HINT: &str = "to run without a daemon in an MCP server: set \"--daemon\", \"off\" in its arguments (.mcp.json)";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Default)]
struct State {
    connection: Option<Connection>,
    /// A request found the daemon unreachable: connect again before the
    /// next one.
    stale: bool,
    /// Counts connections, so that only a failure of the current one makes
    /// it stale.
    generation: u64,
    /// The last failed attempt (spaced in mode `start`).
    failed: Option<(Instant, ErrorResponse)>,
    /// Graphs this server used: released when it ends.
    leased: BTreeSet<String>,
    notes: Vec<String>,
}

impl State {
    /// The connection if the next call can use it: not marked stale and
    /// its event channel intact.
    fn live(&self) -> Option<&Connection> {
        self.connection
            .as_ref()
            .filter(|connection| !self.stale && connection.channel_lost().is_none())
    }
}

/// The backend and daemon controls of one MCP server.
pub struct DaemonClient {
    options: ConnectOptions,
    state: Mutex<State>,
    /// Where waits of the connection (the daemon starting) go: the progress
    /// of the call that connects.
    observer: Arc<Mutex<Option<EventSink>>>,
}

impl DaemonClient {
    /// Nothing is connected until a call needs it.
    pub fn new(config: &McpConfig) -> Self {
        let observer: Arc<Mutex<Option<EventSink>>> = Arc::default();
        let mut options = ConnectOptions::new(
            &config.store_dir,
            "context-cli",
            TenantKind::Mcp,
        );
        options.daemon = config.daemon;
        options.lifetime = Lifetime::LongLived;
        options.tenant_name = config
            .tenant_name
            .clone()
            .unwrap_or_else(|| format!("pid-{}", std::process::id()));
        options.start_timeout = config.start_timeout;
        options.local.render_cap = config.render_cap;
        options.events = Some({
            let observer = observer.clone();
            Arc::new(move |event: &Event| {
                let sink = lock(&observer).clone();
                if let Some(sink) = sink {
                    sink(event);
                }
            })
        });
        Self {
            options,
            state: Mutex::new(State::default()),
            observer,
        }
    }

    /// Whether a usable connection exists (nothing connects before the
    /// first graph tool call, and none is usable after a stop).
    pub fn is_connected(&self) -> bool {
        lock(&self.state).live().is_some()
    }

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
    fn establish(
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
                    error.hints.push(MCP_HINT.into());
                }
                if start {
                    state.failed = Some((Instant::now(), error.clone()));
                }
                Err(error)
            },
        }
    }

    fn run(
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
    fn remote(&self) -> Option<context_api::client::RemoteBackend> {
        lock(&self.state)
            .connection
            .as_ref()
            .and_then(|connection| connection.remote().cloned())
    }

    /// A control of the connection's tenant (connecting first).
    fn tenant_control(
        &self,
        control: &Control,
    ) -> Result<ControlReply, ErrorResponse> {
        let mut retried = false;
        loop {
            let (_, generation) = self.backend(None)?;
            let Some(remote) = self.remote() else {
                return Err(not_a_daemon(self.options.daemon));
            };
            match remote.control(control.clone()) {
                Err(error) if unreachable(&error) && !retried => {
                    retried = true;
                    self.mark_stale(generation);
                },
                other => return other,
            }
        }
    }

    /// The daemon's status, if one runs: through this connection's tenant,
    /// else an anonymous short connection that starts nothing.
    fn daemon_status(&self) -> Result<Value, ErrorResponse> {
        let remote = self.remote();
        let reply = match remote {
            Some(remote) => remote.control(Control::Status {}),
            None => self.anonymous(|remote| remote.control(Control::Status {})),
        }?;
        let ControlReply::Status { status } = reply else {
            return Err(unexpected("status"));
        };
        Ok(serde_json::to_value(status).expect("status serializes"))
    }

    /// Run `f` on an anonymous connection to the running daemon (mode
    /// `connect`).
    fn anonymous<T>(
        &self,
        f: impl FnOnce(&context_api::client::RemoteBackend) -> Result<T, ErrorResponse>,
    ) -> Result<T, ErrorResponse> {
        let mut options = self.options.clone();
        options.daemon = DaemonMode::Connect;
        options.lifetime = Lifetime::OneShot;
        options.accept_other_protocol = true;
        options.events = None;
        let connection = connect(options)?;
        match connection.remote() {
            Some(remote) => f(remote),
            None => Err(not_a_daemon(self.options.daemon)),
        }
    }

    fn report(&self) -> Result<Value, ErrorResponse> {
        let store = &self.options.store;
        let running = daemon_running(store).unwrap_or(false);
        let mut report = json!({
            "running": running,
            "mode": self.options.daemon.as_str(),
            "store": store,
            "connected": self.is_connected(),
        });
        if let Ok(socket) = context_api::daemon::socket_path(store) {
            report["socket"] = json!(socket);
        }
        if running {
            let status = self.daemon_status()?;
            // The socket of the daemon that runs, wherever it was started.
            if let Some(socket) = status["socket"].as_str().filter(|socket| !socket.is_empty()) {
                report["socket"] = json!(socket);
            }
            report["status"] = status;
        } else {
            report["hint"] = json!(match self.options.daemon {
                DaemonMode::Start => "the first graph tool call starts one; or call context_daemon with action start",
                DaemonMode::Auto => "graph tool calls run in this process without one; call context_daemon with action start to start one",
                DaemonMode::Connect => "graph tool calls fail until one runs: `context-cli daemon start`",
                DaemonMode::Off => "this server runs with --daemon off and uses no daemon",
            });
        }
        Ok(json!({ "ok": { "daemon": report } }))
    }

    fn start(&self) -> Result<(), ErrorResponse> {
        if self.options.daemon == DaemonMode::Off {
            return Err(not_a_daemon(DaemonMode::Off));
        }
        let mut state = lock(&self.state);
        let on_daemon = matches!(
            state.connection.as_ref().map(Connection::route),
            Some(Route::Daemon { .. })
        );
        let healthy = state.live().is_some();
        if on_daemon && healthy {
            return Ok(());
        }
        // Always in mode `start`: reconnecting in `auto` or `connect` after
        // a stop or crash would run in process or fail instead.
        self.establish(&mut state, true, None)
    }

    fn stop(&self) -> Result<Value, ErrorResponse> {
        if !daemon_running(&self.options.store).unwrap_or(false) {
            return self.report();
        }
        let shutdown = Control::Shutdown { force: false };
        let reply = match self.remote() {
            Some(remote) => remote.control(shutdown),
            None => self.anonymous(|remote| remote.control(shutdown)),
        }?;
        if !matches!(reply, ControlReply::ShuttingDown) {
            return Err(unexpected("shutdown"));
        }
        // This connection ends with the daemon; the next call connects anew.
        let mut state = lock(&self.state);
        if matches!(
            state.connection.as_ref().map(Connection::route),
            Some(Route::Daemon { .. })
        ) {
            state.stale = true;
        }
        drop(state);
        let deadline = Instant::now() + STOP_WAIT;
        while daemon_running(&self.options.store).unwrap_or(false)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        self.report()
    }
}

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

/// A failure to reach the daemon (not an error the daemon answered), which
/// the client did not mark as having an uncertain outcome: the request did
/// not run, or is a query.
fn unreachable(error: &ErrorResponse) -> bool {
    error.kind == ErrorKind::Io
        && error.message.starts_with("cannot reach ")
        && !error.message.contains("outcome is uncertain")
}

fn not_a_daemon(mode: DaemonMode) -> ErrorResponse {
    let mut error = ErrorResponse::from(&ApiError::Unsupported(match mode {
        DaemonMode::Off => "this MCP server runs with --daemon off and uses no daemon".into(),
        _ => "this MCP server runs its graphs in process (no daemon runs, and mode auto starts none)".into(),
    }));
    error.hint = Some("call context_daemon with action start, or run the server with --daemon start".into());
    error
}

fn unexpected(what: &str) -> ErrorResponse {
    ErrorResponse::from(&ApiError::Internal(format!(
        "unexpected reply to {what}"
    )))
}

impl Backend for DaemonClient {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        self.run(request, None)
    }

    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        self.run(request, Some(on_event))
    }
}

impl Controls for DaemonClient {
    fn daemon(
        &self,
        action: DaemonAction,
    ) -> Result<Value, ErrorResponse> {
        match action {
            DaemonAction::Status => self.report(),
            DaemonAction::Start => {
                self.start()?;
                self.report()
            },
            DaemonAction::Stop => self.stop(),
        }
    }

    fn control(
        &self,
        control: Control,
    ) -> Result<ControlReply, ErrorResponse> {
        if self.options.daemon == DaemonMode::Off {
            return Err(not_a_daemon(DaemonMode::Off));
        }
        if let Some(graph) = match &control {
            Control::Lease { graph, .. } | Control::Load { graph } => Some(graph),
            _ => None,
        } {
            lock(&self.state).leased.insert(graph.clone());
        }
        self.tenant_control(&control)
    }

    fn take_notes(&self) -> Vec<String> {
        let mut state = lock(&self.state);
        let mut notes = std::mem::take(&mut state.notes);
        if let Some(connection) = &state.connection {
            notes.extend(connection.take_notes());
        }
        notes
    }

    fn shutdown(&self) {
        let mut state = lock(&self.state);
        let leased = std::mem::take(&mut state.leased);
        let Some(connection) = state.connection.take() else {
            return;
        };
        drop(state);
        if let Some(remote) = connection.remote() {
            for graph in leased {
                if let Err(err) = remote.control(Control::Release { graph }) {
                    tracing::debug!("release at exit: {}", err.message);
                }
            }
        }
        if let Err(err) = connection.close() {
            tracing::warn!("closing the connection: {}", err.message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn io(message: &str) -> ErrorResponse {
        ErrorResponse {
            kind: ErrorKind::Io,
            message: message.into(),
            hint: None,
            hints: Vec::new(),
            holder: None,
            eta_ms: None,
        }
    }

    #[test]
    fn only_unreachable_requests_are_repeated() {
        assert!(unreachable(&io("cannot reach the store daemon at /s: refused")));
        assert!(!unreachable(&io(
            "cannot reach the store daemon at /s: reset; the request was sent, so its outcome is uncertain (it may or may not have run) and it was not retried"
        )));
        assert!(!unreachable(&io("disk full")));
    }
}
