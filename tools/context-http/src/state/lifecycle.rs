//! Exits, shutdown and drain, the periodic save, the preload and the idle
//! time of the daemon.

use context_telemetry::fields;
use std::{
    sync::atomic::Ordering,
    time::Duration,
};

use context_api::{
    holder_text,
    types::Limits,
    util::sync::lock,
    ApiError,
    Command,
    ControlReply,
    ErrorKind,
    ErrorResponse,
    Request,
};
use context_daemon::Caller;
use tracing::Instrument;
use tokio::{
    sync::mpsc,
    task::JoinHandle,
};

use super::{
    AppState,
    Exit,
};
use crate::Error;

/// How long a shutdown waits for WebSockets to send their last replies
/// and close.
const WEBSOCKET_CLOSE_WAIT: Duration = Duration::from_secs(5);

impl AppState {
    /// The exits the daemon's run loop handles (taken once).
    pub(crate) fn take_exits(&self) -> Option<mpsc::UnboundedReceiver<Exit>> {
        lock(&self.inner.daemon.exits_rx).take()
    }

    /// Ask the run loop to exit; the host already stopped admitting
    /// requests.
    pub(crate) fn request_exit(
        &self,
        exit: Exit,
    ) {
        let _ = self.inner.daemon.exits.send(exit);
    }

    /// Whether a forced `shutdown` arrived during another one (cleared).
    pub(crate) fn take_forced(&self) -> bool {
        self.inner.daemon.forced.swap(false, Ordering::SeqCst)
    }

    /// Record (and return) the error of an exit that could not save
    /// `failed`; `status` reports it.
    pub(crate) fn exit_failed(
        &self,
        failed: &[(String, ApiError)],
    ) -> ErrorResponse {
        let mut error = failed.first().map(|(_, err)| ErrorResponse::from(err)).unwrap_or_else(|| {
            ErrorResponse::from(&ApiError::Internal("no graph failed".into()))
        });
        let causes: Vec<String> = failed.iter().map(|(graph, err)| format!("{graph}: {err}")).collect();
        error.message = format!("saving failed, the graphs stay loaded: {}", causes.join("; "));
        error.hints = vec![
            "fix the cause (for example the permissions of the store directory); the daemon retries its exit".into(),
            "`shutdown` with force exits without saving them".into(),
        ];
        *lock(&self.inner.daemon.exit_error) = Some(error.clone());
        error
    }

    /// Close every open WebSocket once its requests have replied, waiting
    /// for them (at most [`WEBSOCKET_CLOSE_WAIT`]). WebSockets opened while
    /// the host drains close at once.
    async fn close_websockets(&self) {
        self.inner.closing.send_modify(|generation| *generation += 1);
        let connections = &self.inner.connections;
        connections.close();
        if tokio::time::timeout(WEBSOCKET_CLOSE_WAIT, connections.wait()).await.is_err() {
            tracing::warn!("websockets did not close in time");
        }
        connections.reopen();
    }

    /// The shutdown sequence once the host stopped admitting requests:
    /// wait for the requests admitted before (running and queued) and for
    /// the replies of WebSocket requests, close the WebSockets, then save
    /// and unload all graphs. Returns the graphs that failed to save; they
    /// stay loaded.
    pub(crate) async fn drain_and_unload(&self) -> Vec<(String, ApiError)> {
        let requests = &self.inner.requests;
        requests.close();
        requests.wait().await;
        requests.reopen();
        let host = self.inner.host.clone();
        let _ = tokio::task::spawn_blocking(move || host.wait_drained()).await;
        self.close_websockets().await;
        if let Some(mcp) = self.inner.mcp.get() {
            mcp.end_all().await;
        }
        let host = self.inner.host.clone();
        tokio::task::spawn_blocking(move || host.unload_all())
            .await
            .unwrap_or_else(|err| vec![("*".into(), ApiError::Internal(format!("unloading failed: {err}")))])
    }

    /// The idle time after which a daemon without loaded graphs and running
    /// requests exits.
    pub(crate) fn idle_exit(&self) -> Duration {
        *lock(&self.inner.daemon.idle_exit)
    }

    /// `shutdown`: refused while other tenants hold leases or have requests
    /// in progress, unless `force`. Checking them and stopping admissions
    /// is one step of the host, so no lease is taken in between.
    pub(super) async fn shutdown_control(
        &self,
        caller: Caller,
        force: bool,
    ) -> Result<ControlReply, ErrorResponse> {
        let host = self.inner.host.clone();
        let begun = tokio::task::spawn_blocking(move || host.begin_shutdown(caller, force))
            .await
            .map_err(|err| ErrorResponse::from(&ApiError::Internal(format!("shutdown task failed: {err}"))))?;
        match begun {
            Ok(true) => {
                tracing::info!(force, "shutdown requested");
                self.request_exit(Exit::Shutdown { caller, force });
                Ok(ControlReply::ShuttingDown)
            },
            Ok(false) => {
                if force {
                    self.inner.daemon.forced.store(true, Ordering::SeqCst);
                }
                Ok(ControlReply::ShuttingDown)
            },
            Err(holders) => {
                let names: Vec<String> = holders
                    .iter()
                    .map(|holder| {
                        format!(
                            "{} ({})",
                            holder_text(holder),
                            holder.public_id.as_deref().unwrap_or("?")
                        )
                    })
                    .collect();
                Err(ErrorResponse {
                    kind: ErrorKind::Locked,
                    message: format!("other tenants hold leases or run requests: {}", names.join(", ")),
                    hint: None,
                    hints: vec![
                        "wait until they release their leases (`status` shows them)".into(),
                        "or shut down with force, which ends their leases".into(),
                    ],
                    holder: holders.into_iter().next(),
                    eta_ms: None,
                })
            },
        }
    }

    /// Open the configured preload graphs (any query opens a graph when
    /// graphs are kept open).
    pub(crate) async fn preload(
        &self,
        graphs: &[String],
    ) -> Result<(), Error> {
        for graph in graphs.iter().cloned() {
            let request = Request::new(Command::Inputs {
                graph: graph.clone(),
                limits: Limits {
                    limit: Some(0),
                    ..Limits::default()
                },
            });
            if let Err(error) = self.execute(request).await.into_result() {
                return Err(Error::Preload { graph, error });
            }
        }
        Ok(())
    }

    /// Start the task of the periodic save policy. It follows `configure`:
    /// it saves dirty graphs every period while the policy is `interval`
    /// and sleeps otherwise. It saves without counting as use, so graphs
    /// still unload when idle.
    pub(crate) fn spawn_autosave(&self) -> JoinHandle<()> {
        let host = self.inner.host.clone();
        let mut policy = self.inner.daemon.autosave.subscribe();
        let span = host.span().clone();
        tokio::spawn(async move {
            loop {
                let period = *policy.borrow_and_update();
                let Some(period) = period else {
                    if policy.changed().await.is_err() {
                        return;
                    }
                    continue;
                };
                let mut interval = tokio::time::interval(period);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                interval.tick().await;
                loop {
                    tokio::select! {
                        changed = policy.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            break;
                        },
                        _ = interval.tick() => {
                            let host = host.clone();
                            let saved = tokio::task::spawn_blocking(move || host.save_dirty())
                                .await
                                .unwrap_or_default();
                            for (graph, result) in saved {
                                if let Err(err) = result {
                                    tracing::warn!({ fields::GRAPH } = %graph, %err, "periodic save failed");
                                }
                            }
                        },
                    }
                }
            }
        }.instrument(span))
    }
}
