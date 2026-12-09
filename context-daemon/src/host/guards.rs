//! Guards of host calls and admitted requests, and the bookkeeping when
//! a request ends.

use std::{
    cell::Cell,
    path::PathBuf,
    sync::MutexGuard,
    time::Duration,
};

use super::{
    Inner,
    TenantId,
    cost::Access,
    state::{
        GraphKey,
        State,
    },
};
use context_api::{
    error::ApiError,
    util::sync::lock,
};

/// A host call admitted while not draining; dropping it lets a drain
/// go on.
pub(super) struct Call<'a>(&'a Inner, u64);

impl Drop for Call<'_> {
    fn drop(&mut self) {
        self.0.lock().calls.remove(&self.1);
        self.0.changed.notify_all();
    }
}

/// Marks a call of a tenant in progress (it keeps the tenant alive).
pub(super) struct Active<'a>(pub(super) &'a Inner, pub(super) Option<TenantId>);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        let Some(tenant) = self.1 else { return };
        let mut state = self.0.lock();
        let now = self.0.clock.now();
        if let Some(tenant) = state.tenants.get_mut(&tenant) {
            tenant.active = tenant.active.saturating_sub(1);
            tenant.last_active = now;
        }
    }
}

/// An admitted request; dropping it removes it from the graph.
pub(super) struct RunGuard<'a> {
    inner: &'a Inner,
    path: PathBuf,
    run: u64,
    tenant: Option<TenantId>,
    /// Whether the session holds the graph afterwards (`None`: unknown).
    pub(super) loaded: Option<bool>,
    /// The graph was closed or deleted: its leases end.
    pub(super) removed: bool,
    /// The request failed after pinning or upgrading the caller's lease:
    /// the lease it replaced comes back (or the new one goes).
    pub(super) rollback: bool,
    /// Chars read and bytes saved by a read.
    pub(super) read: Option<(usize, Option<u64>)>,
    /// Duration and bytes of a save outside a read.
    pub(super) saved: Option<(Duration, u64)>,
    /// Only successful requests contribute operation/read samples.
    pub(super) success: bool,
}

impl<'a> RunGuard<'a> {
    pub(super) fn new(
        inner: &'a Inner,
        key: &GraphKey,
        run: u64,
        tenant: Option<TenantId>,
    ) -> Self {
        Self {
            inner,
            path: key.location.path.clone(),
            run,
            tenant,
            loaded: None,
            removed: false,
            rollback: false,
            read: None,
            saved: None,
            success: false,
        }
    }
}

impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        self.inner.finish(self);
    }
}

/// A request between its admission and its [`RunGuard`]: its queued
/// ticket, or the run granted to it inside [`Inner::wait_until`]. Dropped
/// before [`Self::granted`] (a failed wait, or a sink that panicked), it
/// removes them, including the `closing` state of a close ticket.
pub(super) struct Admission<'a> {
    inner: &'a Inner,
    key: &'a GraphKey,
    tenant: Option<TenantId>,
    ticket: Option<u64>,
    run: Cell<Option<u64>>,
    /// The request pins or upgrades the caller's lease.
    rollback: bool,
}

impl<'a> Admission<'a> {
    pub(super) fn new(
        inner: &'a Inner,
        key: &'a GraphKey,
        tenant: Option<TenantId>,
        ticket: Option<u64>,
        rollback: bool,
    ) -> Self {
        Self {
            inner,
            key,
            tenant,
            ticket,
            run: Cell::new(None),
            rollback,
        }
    }

    /// Record the run granted inside the wait.
    pub(super) fn grant(
        &self,
        run: u64,
    ) {
        self.run.set(Some(run));
    }

    /// Disarm: the caller takes the run into a [`RunGuard`].
    pub(super) fn granted(mut self) -> u64 {
        self.ticket = None;
        self.run.take().expect("a granted request")
    }
}

impl Drop for Admission<'_> {
    fn drop(&mut self) {
        if let Some(run) = self.run.take() {
            let mut guard = RunGuard::new(self.inner, self.key, run, self.tenant);
            guard.rollback = self.rollback;
        } else if let Some(ticket) = self.ticket {
            if let Some(graph) = self.inner.lock().graphs.get_mut(&self.key.location.path) {
                graph.remove_ticket(ticket);
            }
            self.inner.changed.notify_all();
        }
    }
}

impl Inner {
    pub(super) fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Admit a host call of `tenant`; `DaemonUnavailable` while a shutdown
    /// drains the host.
    pub(super) fn enter(
        &self,
        tenant: Option<TenantId>,
    ) -> Result<Call<'_>, ApiError> {
        let mut state = self.lock();
        if state.draining {
            return Err(ApiError::DaemonUnavailable {
                store: self.session.store().dir().display().to_string(),
                reason: "the daemon is shutting down".into(),
                hints: vec![
                    "send the request again once the daemon has exited; a client in mode `start` starts a new one"
                        .into(),
                ],
            });
        }
        let id = state.next_id();
        state.calls.insert(id, tenant);
        Ok(Call(self, id))
    }

    pub(super) fn key(
        &self,
        graph: &str,
    ) -> Result<GraphKey, ApiError> {
        self.session.check_graph_ref(graph)?;
        Ok(GraphKey {
            location: self.session.store().resolve(graph)?,
            reference: graph.to_string(),
        })
    }

    /// Remove a finished request and record what it measured.
    fn finish(
        &self,
        guard: &RunGuard<'_>,
    ) {
        let mut state = self.lock();
        let now = self.clock.now();
        let State {
            tenants,
            graphs,
            rates,
            models,
            ..
        } = &mut *state;
        if let Some(graph) = graphs.get_mut(&guard.path) {
            let run = graph
                .running
                .iter()
                .position(|run| run.id == guard.run)
                .map(|i| graph.running.swap_remove(i));
            if graph.writer == Some(guard.run) {
                graph.writer = None;
            }
            if graph.loading.is_some_and(|(loader, _)| loader == guard.run) {
                graph.loading = None;
            }
            if let Some(loaded) = guard.loaded {
                graph.loaded = loaded;
            }
            if guard.rollback
                && let Some(tenant) = guard.tenant.filter(|tenant| tenants.contains_key(tenant))
            {
                match run.as_ref().and_then(|run| run.replaced.clone()) {
                    Some(replaced) => graph.leases.insert(tenant, replaced),
                    None => graph.leases.remove(&tenant),
                };
            }
            if guard.removed {
                graph.leases.clear();
            } else if let Some(lease) = guard.tenant.and_then(|tenant| graph.leases.get_mut(&tenant)) {
                lease.last_used = now;
            }
            graph.last_used = now;
            if let Some(mut run) = run {
                if run.access == Access::Close {
                    graph.closing = None;
                    if guard.removed {
                        // The close committed: tickets queued before it fail.
                        graph.epoch += 1;
                    }
                }
                let rates = rates.entry(guard.path.clone()).or_default();
                let graph_models = models.entry(guard.path.clone()).or_default();
                run.work_tracker.finish(now, graph_models, guard.success);
                if guard.success
                    && let Some((chars, saved)) = guard.read
                {
                    let reading = run.saving_at.unwrap_or(now).saturating_duration_since(run.started);
                    if chars > 0 && reading > Duration::ZERO {
                        rates.read = Some(chars as f64 / reading.as_secs_f64());
                    }
                    if let (Some(at), Some(bytes)) = (run.saving_at, saved) {
                        let saving = now.saturating_duration_since(at);
                        if saving > Duration::ZERO {
                            rates.save = Some(bytes as f64 / saving.as_secs_f64());
                            graph_models.observe(
                                crate::work::Kind::Save,
                                bytes as f64,
                                saving.as_secs_f64(),
                            );
                        }
                    }
                }
                if guard.success
                    && let Some((saving, bytes)) = guard.saved
                    && saving > Duration::ZERO
                {
                    rates.save = Some(bytes as f64 / saving.as_secs_f64());
                    graph_models.observe(
                        crate::work::Kind::Save,
                        bytes as f64,
                        saving.as_secs_f64(),
                    );
                }
            }
        }
        if let Some(tenant) = guard.tenant.and_then(|tenant| tenants.get_mut(&tenant)) {
            tenant.last_active = now;
        }
        drop(state);
        self.changed.notify_all();
    }
}
