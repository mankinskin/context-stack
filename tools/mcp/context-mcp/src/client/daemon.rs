//! The `context_daemon` actions: status, start and stop.

use std::time::{
    Duration,
    Instant,
};

use context_api::{
    Connection,
    Control,
    ControlReply,
    DaemonMode,
    ErrorResponse,
    Route,
    connect::daemon_running,
    util::sync::lock,
};
use serde_json::{
    Value,
    json,
};

use super::{
    DaemonClient,
    errors::{
        not_a_daemon,
        unexpected,
    },
};

/// How long `context_daemon stop` waits for the daemon to exit.
const STOP_WAIT: Duration = Duration::from_secs(5);

impl DaemonClient {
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

    pub(super) fn report(&self) -> Result<Value, ErrorResponse> {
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

    pub(super) fn start(&self) -> Result<(), ErrorResponse> {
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

    pub(super) fn stop(&self) -> Result<Value, ErrorResponse> {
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
