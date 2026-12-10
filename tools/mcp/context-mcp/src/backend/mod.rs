//! The MCP server's backend: a client of the store daemon (plan §5.5,
//! §5.9).
//!
//! [`DaemonClient`] is the backend of `context-mcp`'s stdio server. It
//! connects through [`context_api::connect`] lazily, before the first graph
//! tool call, and routes by `--daemon`. It never builds a session or a
//! socket client itself.
//!
//! Recovery happens at tool-call boundaries (a call is the unit that can be
//! repeated): before a call, a lost event channel ([`context_api::Connection::channel_lost`])
//! makes it [`context_api::Connection::reconnect`]. A request that failed because the
//! daemon could not be reached is repeated once on the new connection; a
//! request whose outcome is uncertain (it was sent, then the connection
//! broke) never is.

mod connect;
mod daemon;
mod errors;
mod state;
#[cfg(test)]
mod tests;

use std::{
    sync::{
        Arc,
        Mutex,
    },
    time::Duration,
};

use context_api::{
    Backend,
    ConnectOptions,
    Control,
    ControlReply,
    ErrorResponse,
    Event,
    EventSink,
    Lifetime,
    Request,
    Response,
    TenantKind,
    util::sync::lock,
};
use serde_json::Value;

use self::state::State;
use crate::{
    McpConfig,
    params::DaemonAction,
    server::Controls,
};

/// Failed start attempts are at least this far apart; a call inside the
/// interval gets the previous error (§5.5).
pub const START_SPACING: Duration = Duration::from_secs(2);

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

    fn run_control(
        &self,
        control: Control,
        sink: Option<EventSink>,
    ) -> Result<ControlReply, ErrorResponse> {
        if let Control::Lease { graph, .. } | Control::Load { graph } = &control {
            lock(&self.state).leased.insert(graph.clone());
        }
        self.tenant_control(&control, sink)
    }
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
        self.run_control(control, None)
    }

    fn control_observed(
        &self,
        control: Control,
        on_event: EventSink,
    ) -> Result<ControlReply, ErrorResponse> {
        self.run_control(control, Some(on_event))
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
        for graph in leased {
            if let Err(err) = connection.control(Control::Release { graph }) {
                tracing::debug!("release at exit: {}", err.message);
            }
        }
        if let Err(err) = connection.close() {
            tracing::warn!("closing the connection: {}", err.message);
        }
    }
}
