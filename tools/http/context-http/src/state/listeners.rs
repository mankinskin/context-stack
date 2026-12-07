//! The public TCP listeners.

use std::{
    net::SocketAddr,
    time::Duration,
};

use context_api::{
    util::sync::lock,
    ErrorKind,
    ErrorResponse,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use super::{
    AppState,
    Listener,
};
use crate::{
    args::parse_addr,
    routes::{
        error,
        public_router,
    },
};

/// How long a stopping public listener may take to finish its
/// connections.
const LISTENER_STOP_WAIT: Duration = Duration::from_secs(5);

impl AppState {
    /// Open a public listener on `addr` (client scope, every request needs
    /// a token); returns the bound address.
    pub(crate) async fn listen(
        &self,
        addr: &str,
        cors: Vec<String>,
    ) -> Result<SocketAddr, ErrorResponse> {
        let wanted = parse_addr(addr).map_err(|message| error(ErrorKind::InvalidInput, message))?;
        for origin in &cors {
            axum::http::HeaderValue::from_str(origin)
                .map_err(|_| error(ErrorKind::InvalidInput, format!("invalid CORS origin '{origin}'")))?;
        }
        if self.inner.host.is_draining() {
            return Err(error(ErrorKind::DaemonUnavailable, "the daemon is shutting down"));
        }
        let listener = TcpListener::bind(wanted)
            .await
            .map_err(|err| error(ErrorKind::Io, format!("cannot listen on {wanted}: {err}")))?;
        let local = listener
            .local_addr()
            .map_err(|err| error(ErrorKind::Io, format!("cannot read the address of {wanted}: {err}")))?;
        let stop = CancellationToken::new();
        let router = public_router(self.clone(), local, &cors, stop.clone());
        let signal = stop.clone();
        let task = tokio::spawn(async move {
            let served = axum::serve(listener, router)
                .with_graceful_shutdown(async move { signal.cancelled().await })
                .await;
            if let Err(err) = served {
                tracing::warn!(%err, "a public listener failed");
            }
        });
        lock(&self.inner.daemon.listeners).push(Listener {
            addr: local,
            cors,
            stop,
            task,
        });
        tracing::info!(addr = %local, "public listener opened");
        Ok(local)
    }

    /// Close the public listener on `addr`: it stops accepting and its
    /// WebSockets close.
    pub(crate) async fn unlisten(
        &self,
        addr: &str,
    ) -> Result<SocketAddr, ErrorResponse> {
        let wanted = parse_addr(addr).map_err(|message| error(ErrorKind::InvalidInput, message))?;
        let listener = {
            let mut listeners = lock(&self.inner.daemon.listeners);
            let index = listeners.iter().position(|listener| listener.addr == wanted);
            index.map(|index| listeners.remove(index))
        };
        let Some(listener) = listener else {
            return Err(error(ErrorKind::NotFound, format!("no public listener on {wanted}")));
        };
        stop_listener(listener).await;
        tracing::info!(addr = %wanted, "public listener closed");
        Ok(wanted)
    }

    /// Whether any public listener is open (the daemon then does not exit
    /// when idle).
    pub(crate) fn has_listeners(&self) -> bool {
        !lock(&self.inner.daemon.listeners).is_empty()
    }

    /// Stop every public listener (the daemon exits).
    pub(crate) async fn stop_listeners(&self) {
        let listeners = std::mem::take(&mut *lock(&self.inner.daemon.listeners));
        for listener in listeners {
            stop_listener(listener).await;
        }
    }
}

/// Stop a public listener: no new connections, its WebSockets close.
async fn stop_listener(listener: Listener) {
    listener.stop.cancel();
    let mut task = listener.task;
    if tokio::time::timeout(LISTENER_STOP_WAIT, &mut task).await.is_err() {
        tracing::warn!(addr = %listener.addr, "a public listener did not stop in time");
        task.abort();
    }
}
