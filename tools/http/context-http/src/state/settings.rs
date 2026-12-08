//! The save policy, the settings and the `status` of the daemon.

use std::{
    sync::atomic::Ordering,
    time::Duration,
};

use context_api::{
    util::{
        sync::lock,
        time::unix_ms,
    },
    DaemonSave,
    DaemonSettings,
    DaemonStatus,
    ErrorKind,
    ErrorResponse,
    ListenerInfo,
};
use context_daemon::SaveMode;

use super::AppState;
use crate::routes::error;


fn into_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

impl AppState {
    /// Change the save policy of the whole daemon: the session's mode and
    /// the autosave task. Nothing changes if the request is invalid.
    pub(super) fn set_save(
        &self,
        save: Option<DaemonSave>,
        interval_ms: Option<u64>,
    ) -> Result<(), ErrorResponse> {
        if save.is_none() && interval_ms.is_none() {
            return Ok(());
        }
        let daemon = &self.inner.daemon;
        let mut state = lock(&daemon.save);
        let policy = save.unwrap_or(state.policy);
        if interval_ms == Some(0) {
            return Err(error(ErrorKind::InvalidInput, "the save interval must be positive"));
        }
        if interval_ms.is_some() && policy != DaemonSave::Interval {
            return Err(error(ErrorKind::InvalidInput, "save_interval_ms needs the save policy interval"));
        }
        let interval = interval_ms.map_or(state.interval, Duration::from_millis);
        state.policy = policy;
        state.interval = interval;
        self.inner.host.session().set_save_mode(match policy {
            DaemonSave::OnRead => SaveMode::OnWrite,
            DaemonSave::Interval | DaemonSave::Manual => SaveMode::Manual,
        });
        daemon.autosave.send_replace((policy == DaemonSave::Interval).then_some(interval));
        tracing::info!(?policy, interval_ms = into_millis(interval), "save policy set");
        Ok(())
    }

    pub(super) fn settings(&self) -> DaemonSettings {
        let save = lock(&self.inner.daemon.save);
        DaemonSettings {
            graph_idle_ms: into_millis(self.inner.host.timing().graph_idle),
            idle_exit_ms: into_millis(self.idle_exit()),
            save: save.policy,
            save_interval_ms: (save.policy == DaemonSave::Interval).then(|| into_millis(save.interval)),
            max_tenants_per_token: Some(self.inner.daemon.max_tenants_per_token.load(Ordering::Relaxed)),
        }
    }

    /// `status`: the daemon, its tenants and its graphs.
    pub async fn status(&self) -> DaemonStatus {
        let host = self.inner.host.clone();
        let (tenants, graphs) = tokio::task::spawn_blocking(move || (host.tenants(), host.graph_status()))
            .await
            .unwrap_or_default();
        let daemon = &self.inner.daemon;
        DaemonStatus {
            daemon: self.info(),
            uptime_ms: unix_ms().saturating_sub(self.inner.info.started_at),
            socket: daemon.socket.display().to_string(),
            settings: self.settings(),
            listeners: lock(&daemon.listeners)
                .iter()
                .map(|listener| ListenerInfo {
                    addr: listener.addr.to_string(),
                    cors: listener.cors.clone(),
                })
                .collect(),
            tenants,
            tokens: lock(&daemon.tokens).entries(),
            graphs,
            exit_error: lock(&daemon.exit_error).clone(),
        }
    }
}
