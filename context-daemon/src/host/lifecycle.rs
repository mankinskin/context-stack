//! Reaping, interval saves, shutdown and idle exit.

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use super::{
    Caller,
    Host,
    Inner,
    Reaped,
    TenantId,
    progress::RequestProgress,
    state::{
        ModelKey,
        State,
        holder_of,
    },
    wait::assert_not_in_sink,
    work_context::graph_bytes,
};
use context_telemetry::emit;

use crate::signals::{
    Lifecycle,
    Reap,
};
use context_api::{
    command::Command,
    control::WaitHolder,
    error::{
        ApiError,
        ErrorResponse,
    },
    types::SaveReport,
};
use crate::work::{
    Event,
    Kind,
    Sample,
    Work,
    WorkContext,
};

impl Host {
    /// End tenants and leases that expired, and unload graphs without
    /// leases that were unused for `graph-idle` (saving them first). The
    /// daemon calls this periodically.
    pub fn reap(&self) -> Reaped {
        assert_not_in_sink();
        let _host = self.inner.span.enter();
        let reaped = self.inner.reap();
        if !(reaped.tenants.is_empty() && reaped.unloaded.is_empty() && reaped.failed.is_empty()) {
            emit!(Reap {
                tenants: reaped.tenants.len(),
                unloaded: reaped.unloaded.len(),
                failed: reaped.failed.len(),
            });
        }
        reaped
    }

    /// Save the dirty loaded graphs (`--save interval`) without counting as
    /// their use: idle times and leases stay as they are, clean graphs are
    /// skipped, and a graph a write is changing is left for the next call.
    /// Nothing while the host drains.
    pub fn save_dirty(&self) -> Vec<(String, Result<SaveReport, ApiError>)> {
        assert_not_in_sink();
        let _host = self.inner.span.enter();
        match self.inner.enter(None) {
            Ok(_call) => self.inner.graphs.save_dirty(),
            Err(_) => Vec::new(),
        }
    }

    /// Start a shutdown: stop admitting requests (new ones get
    /// `DaemonUnavailable`) while those already admitted, running or
    /// queued, go on. Unless `force`, it is refused while a tenant other
    /// than `caller` holds a lease or has a request in progress; the
    /// result names them, and requests are admitted as before. `force`
    /// ends all leases, so no queued request waits for one. `Ok(false)`:
    /// a shutdown already drains the host.
    pub fn begin_shutdown(
        &self,
        caller: Caller,
        force: bool,
    ) -> Result<bool, Vec<WaitHolder>> {
        assert_not_in_sink();
        let _host = self.inner.span.enter();
        let mut state = self.inner.lock();
        let now = self.inner.clock.now();
        self.inner.sweep(&mut state, now);
        if state.draining {
            return Ok(false);
        }
        if !force {
            let me = caller.tenant();
            let others: HashSet<TenantId> = state
                .access
                .values()
                .flat_map(|graph| graph.leases.keys().copied())
                .chain(state.calls.values().filter_map(|tenant| *tenant))
                .filter(|tenant| Some(*tenant) != me && state.sessions.contains_key(tenant))
                .collect();
            if !others.is_empty() {
                let mut holders: Vec<WaitHolder> =
                    others.into_iter().map(|tenant| holder_of(&state.sessions, Some(tenant), None)).collect();
                holders.sort_by(|a, b| a.public_id.cmp(&b.public_id));
                return Err(holders);
            }
        }
        state.draining = true;
        if force {
            for graph in state.access.values_mut() {
                graph.leases.clear();
            }
        }
        drop(state);
        self.inner.changed.notify_all();
        self.lifecycle("draining", 0);
        Ok(true)
    }

    /// Start the idle exit as [`Self::begin_shutdown`] does, if no graph is
    /// loaded and no request is in progress; `false` (and admitting as
    /// before) otherwise.
    pub fn begin_idle_exit(&self) -> bool {
        assert_not_in_sink();
        let _host = self.inner.span.enter();
        {
            let mut state = self.inner.lock();
            let now = self.inner.clock.now();
            self.inner.sweep(&mut state, now);
            let busy = state.access.values().any(|graph| {
                graph.loaded || !graph.running.is_empty() || !graph.queue.is_empty() || graph.loading.is_some()
            });
            if state.draining || busy || !state.calls.is_empty() {
                return false;
            }
            state.draining = true;
        }
        // No call runs, so none can load a graph now.
        if self.inner.graphs.open_graphs().is_empty() {
            self.lifecycle("draining", 0);
            return true;
        }
        self.end_shutdown();
        false
    }

    /// Wait until every request admitted before the drain has finished.
    pub fn wait_drained(&self) {
        assert_not_in_sink();
        let mut state = self.inner.lock();
        while !state.calls.is_empty() {
            state = self.inner.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The end of a shutdown, once drained: save the dirty graphs and
    /// unload all of them. Graphs that fail to save stay loaded with their
    /// changes and are returned with their errors.
    pub fn unload_all(&self) -> Vec<(String, ApiError)> {
        assert_not_in_sink();
        let _host = self.inner.span.enter();
        let failed = self.inner.graphs.close_all();
        let open: HashSet<PathBuf> =
            self.inner.graphs.open_locations().into_iter().map(|location| location.path).collect();
        let mut state = self.inner.lock();
        for graph in state.access.values_mut() {
            graph.loaded = open.contains(&graph.key.location.path);
        }
        drop(state);
        self.inner.changed.notify_all();
        self.lifecycle("unloaded", failed.len());
        failed
    }

    /// Admit requests again after a shutdown that did not complete.
    pub fn end_shutdown(&self) {
        let _host = self.inner.span.enter();
        self.inner.lock().draining = false;
        self.inner.changed.notify_all();
        self.lifecycle("resumed", 0);
    }

    fn lifecycle(
        &self,
        phase: &str,
        graphs: usize,
    ) {
        emit!(Lifecycle {
            phase: phase.into(),
            graphs,
        });
    }

    /// Whether a shutdown drains the host.
    pub fn is_draining(&self) -> bool {
        self.inner.lock().draining
    }

    /// Whether no graph is loaded and no request runs (`--idle-exit`).
    pub fn is_idle(&self) -> bool {
        let quiet = {
            let state = self.inner.lock();
            state.access.values().all(|graph| graph.running.is_empty() && graph.queue.is_empty())
        };
        quiet && self.inner.graphs.open_graphs().is_empty()
    }
}

impl Inner {
    fn reap(&self) -> Reaped {
        let (tenants, idle) = {
            let mut state = self.lock();
            let now = self.clock.now();
            let tenants = self.sweep(&mut state, now);
            let graph_idle = state.timing.graph_idle;
            let mut idle = Vec::new();
            let State {
                access: graphs,
                models,
                ..
            } = &mut *state;
            for (path, graph) in graphs {
                let unused = graph.loaded
                    && graph.leases.is_empty()
                    && graph.running.is_empty()
                    && graph.queue.is_empty()
                    && graph.loading.is_none()
                    && graph.closing.is_none()
                    && graph.unloading.is_none()
                    && now.saturating_duration_since(graph.last_used) >= graph_idle;
                if unused {
                    let command = Command::Close {
                        graph: graph.key.reference.clone(),
                        save: true,
                    };
                    let work = Work::for_command_with_context(&command, WorkContext {
                        graph_bytes: graph_bytes(&graph.key).ok().flatten(),
                        ..WorkContext::default()
                    });
                    let models = models.get(&ModelKey::graph(path)).cloned().unwrap_or_default();
                    let progress = RequestProgress::new(work, models, self.clock.clone(), now);
                    graph.unloading = Some(progress.clone());
                    idle.push((graph.key.clone(), progress));
                }
            }
            (tenants, idle)
        };
        let mut unloaded = Vec::new();
        let mut failed = Vec::new();
        for (key, progress) in idle {
            let start = self.clock.now();
            progress.apply_at(Event::CloseSaving, start);
            let result = self.graphs.unload(&key.reference, true);
            let elapsed = self.clock.now().saturating_duration_since(start);
            let loaded = self.graphs.is_open(&key.location);
            let sample = match &result {
                Ok(Some(saved)) if elapsed > Duration::ZERO => {
                    Sample::new(Kind::Save, saved.bytes as f64, elapsed)
                },
                _ => None,
            };
            if let Some(sample) = sample {
                progress.emit_samples(&key.location.name, &[sample]);
            }
            let mut state = self.lock();
            if let Some(sample) = sample {
                let models = state.models.entry(ModelKey::graph(&key.location.path)).or_default();
                Arc::make_mut(models).train([sample]);
            }
            if let Some(graph) = state.access.get_mut(&key.location.path) {
                graph.unloading = None;
                graph.loaded = loaded;
            }
            drop(state);
            self.changed.notify_all();
            match result {
                Err(err) => failed.push((key.location.name, ErrorResponse::from(&err))),
                Ok(_) if !loaded => unloaded.push(key.location.name),
                Ok(_) => {},
            }
        }
        Reaped {
            tenants,
            unloaded,
            failed,
        }
    }
}
