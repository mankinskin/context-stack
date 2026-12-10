//! Running the daemon: the serve loop, the timers and the exit sequence.

use context_telemetry::fields;
use std::{
    future::Future,
    path::Path,
    time::Duration,
};

use context_daemon::Caller;
use fs2::FileExt;
use tracing::Instrument;
use tokio::{
    sync::oneshot,
    time::Instant,
};

use super::{
    config::DEFAULT_IDLE_EXIT,
    Daemon,
    DaemonConfig,
};
use crate::{
    joined,
    routes::daemon_router,
    state::{
        AppState,
        Exit,
    },
    Error,
};

/// Longest wait before an exit that failed to save is tried again.
const EXIT_RETRY_MAX: Duration = Duration::from_secs(60);
/// How long the listener may take to finish its connections at the end.
const SERVER_STOP_WAIT: Duration = Duration::from_secs(5);

impl Daemon {
    /// The socket clients connect to.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn state(&self) -> &AppState {
        &self.state
    }

    /// Serve until `shutdown` completes (a forced exit), a `shutdown`
    /// control or the idle exit; then finish the admitted requests, close
    /// the WebSockets, save and release the graphs, remove the socket and
    /// release the lock. When saving fails, the idle exit and an unforced
    /// `shutdown` keep serving and retry later.
    pub async fn run(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), Error> {
        let Self {
            state,
            listener,
            socket,
            lock,
        } = self;
        let mut exits = state.take_exits().expect("a daemon runs once");
        let (stop_serving, serving) = oneshot::channel::<()>();
        let router = daemon_router(state.clone());
        let mut server = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = serving.await;
                })
                .await
        });
        let reaper = tokio::spawn(reap(state.clone()).instrument(state.host().span().clone()));
        let autosave = state.spawn_autosave();
        let mut shutdown = std::pin::pin!(shutdown);
        let mut signalled = false;
        let mut served = None;
        let mut retry: Option<(Exit, Instant)> = None;
        let mut delay = tick(&state);
        let closed = loop {
            let retry_at = retry.map_or_else(Instant::now, |(_, at)| at);
            let exit = tokio::select! {
                _ = &mut shutdown, if !signalled => {
                    signalled = true;
                    forced_exit(&state).await
                },
                result = &mut server, if served.is_none() => {
                    tracing::error!("the listener stopped");
                    served = Some(result);
                    forced_exit(&state).await
                },
                Some(exit) = exits.recv() => exit,
                _ = tokio::time::sleep_until(retry_at), if retry.is_some() => {
                    let Some((exit, _)) = retry.take() else { continue };
                    let host = state.host().clone();
                    let begun = tokio::task::spawn_blocking(move || match exit {
                        Exit::Idle => host.begin_idle_exit(),
                        Exit::Shutdown { caller, force } => host.begin_shutdown(caller, force) == Ok(true),
                    })
                    .await
                    .unwrap_or(false);
                    if !begun {
                        tracing::info!(?exit, "exit not retried: the daemon is in use");
                        continue;
                    }
                    tracing::info!(?exit, "retrying the exit");
                    exit
                },
            };
            let force = exit.force() || state.take_forced();
            let failed = state.drain_and_unload().await;
            if failed.is_empty() {
                break Ok(());
            }
            let graphs: Vec<&str> = failed.iter().map(|(graph, _)| graph.as_str()).collect();
            let error = state.exit_failed(&failed);
            if force {
                tracing::error!(?graphs, kind = ?error.kind, "exiting without saving these graphs");
                break Err(Error::Shutdown(error));
            }
            tracing::error!(
                ?graphs,
                kind = ?error.kind,
                retry_in_ms = delay.as_millis() as u64,
                "saving failed: the graphs stay loaded and the daemon keeps running"
            );
            state.host().end_shutdown();
            retry = Some((exit, Instant::now() + delay));
            delay = (delay * 2).min(EXIT_RETRY_MAX);
        };
        let _ = stop_serving.send(());
        state.stop_listeners().await;
        let served = match served {
            Some(result) => result,
            None => match tokio::time::timeout(SERVER_STOP_WAIT, &mut server).await {
                Ok(result) => result,
                Err(_) => {
                    server.abort();
                    let _ = (&mut server).await;
                    Ok(Ok(()))
                },
            },
        };
        // Wait for the aborted tasks to drop their handles on the host:
        // while one lives, graphs that failed to save keep their locks. The
        // wait does not cover a `spawn_blocking` closure that is already
        // running: it keeps its handle until it returns.
        reaper.abort();
        autosave.abort();
        let _ = reaper.await;
        let _ = autosave.await;
        if let Err(err) = std::fs::remove_file(&socket) {
            tracing::warn!(%err, "cannot remove the socket");
        }
        let _ = FileExt::unlock(&lock);
        drop(lock);
        tracing::info!("daemon stopped");
        joined(served)?;
        closed
    }
}

/// Stop admitting requests for an exit without conditions (a signal, or
/// the listener failed).
async fn forced_exit(state: &AppState) -> Exit {
    tracing::info!("stopping");
    let host = state.host().clone();
    let _ = tokio::task::spawn_blocking(move || host.begin_shutdown(Caller::Anonymous, true)).await;
    Exit::Shutdown {
        caller: Caller::Anonymous,
        force: true,
    }
}

/// Run a store daemon until `shutdown` completes, a `shutdown` control or
/// its idle exit (the library entry point of every daemon host).
pub async fn run_daemon(
    config: DaemonConfig,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Error> {
    Daemon::bind(config).await?.run(shutdown).await
}

/// How often the timers run: a quarter of the shortest expiry, between
/// 10 ms and 1 s.
fn tick(state: &AppState) -> Duration {
    let timing = state.host().timing();
    [
        timing.lease_idle,
        timing.exclusive_idle,
        timing.graph_idle,
        state.idle_exit(),
    ]
    .into_iter()
    .min()
    .unwrap_or(DEFAULT_IDLE_EXIT)
    .div_f64(4.0)
    .clamp(Duration::from_millis(10), Duration::from_secs(1))
}

/// End expired tenants and leases, unload idle graphs, and start the exit
/// once the daemon was idle for `idle_exit`.
async fn reap(state: AppState) {
    let mut idle_since: Option<Instant> = None;
    loop {
        tokio::time::sleep(tick(&state)).await;
        let host = state.host().clone();
        let Ok((reaped, idle)) = tokio::task::spawn_blocking(move || {
            let reaped = host.reap();
            (reaped, host.is_idle())
        })
        .await
        else {
            continue;
        };
        if !reaped.tenants.is_empty() {
            tracing::info!(tenants = ?reaped.tenants, "tenants ended");
            state.forget_tenants(&reaped.tenants);
        }
        state.sweep_mcp_sessions().await;
        if !reaped.unloaded.is_empty() {
            tracing::info!(graphs = ?reaped.unloaded, "idle graphs unloaded");
        }
        for (graph, error) in &reaped.failed {
            tracing::warn!(
                { fields::GRAPH } = %graph,
                kind = ?error.kind,
                "unloading an idle graph failed"
            );
        }
        // A daemon with a public listener (`serve`) stays up until it is
        // closed; after `unlisten` the normal idle exit applies again.
        if !idle || state.has_listeners() {
            idle_since = None;
            continue;
        }
        let since = *idle_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= state.idle_exit() {
            idle_since = None;
            let host = state.host().clone();
            // Checked again with admissions stopped: a request may have come.
            if tokio::task::spawn_blocking(move || host.begin_idle_exit()).await.unwrap_or(false) {
                if state.has_listeners() {
                    // A listener opened meanwhile.
                    state.host().end_shutdown();
                    continue;
                }
                tracing::info!("idle: exiting");
                state.request_exit(Exit::Idle);
            }
        }
    }
}
