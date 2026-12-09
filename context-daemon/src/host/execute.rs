//! Running graph commands: loading, observing reads, closing.

use std::{
    sync::{
        Arc,
        Mutex,
    },
    time::Duration,
};

use super::{
    Caller,
    ExecOptions,
    Host,
    Inner,
    TenantId,
    admission::LeaseAction,
    cost::{
        Access,
        Cost,
    },
    guards::{
        Active,
        RunGuard,
    },
    read_progress::ReadProgress,
    state::{
        GraphKey,
        Lease,
        State,
        holder_of,
        millis,
    },
    wait::{
        Pending,
        Step,
        Waiter,
        assert_not_in_sink,
        emit,
    },
};
use context_api::{
    command::{
        Command,
        CommandResult,
        Outcome,
        Request,
        Response,
    },
    control::{
        LeaseMode,
        WaitReason,
    },
    error::ApiError,
    event::{
        Event,
        EventSink,
    },
    types::SaveReport,
    util::sync::lock,
};
use crate::ops::read::{
    ReadSignal,
    SignalSink,
};
use crate::work::{
    Kind,
    Phase,
    Work,
};

impl Host {
    /// Run a graph command for `caller` under the lease rules: queries run
    /// concurrently, writes queue per graph, `close`, `delete` and
    /// overwrites are exclusive for the request.
    pub fn execute(
        &self,
        caller: Caller,
        request: Request,
        opts: &ExecOptions,
    ) -> Response {
        assert_not_in_sink();
        let id = request.id;
        self.inner
            .enter(caller.tenant())
            .and_then(|_call| self.inner.execute(caller, request, opts))
            .unwrap_or_else(|err| Response::from_result(id, Err(err)))
    }
}

impl Inner {
    /// Load the graph of an admitted request unless it is loaded; one
    /// request loads, the others wait for it.
    pub(super) fn ensure_loaded(
        &self,
        tenant: Option<TenantId>,
        key: &GraphKey,
        run: u64,
        request: Option<u64>,
        opts: &ExecOptions,
    ) -> Result<(), ApiError> {
        if !key.location.path.is_file() {
            return Ok(());
        }
        let path = key.location.path.clone();
        let file_size = key.file_size();
        let mut waiter = Waiter::new(self, key, tenant, request, opts);
        let loader = self.wait_until(
            &mut waiter,
            |state, now, _| {
                let rates = state.rates.get(&path).copied().unwrap_or_default();
                let State {
                    tenants, graphs, ..
                } = state;
                let Some(graph) = graphs.get_mut(&path) else {
                    return Step::Done(false);
                };
                if graph.loaded {
                    return Step::Done(false);
                }
                match graph.loading {
                    Some((loader, since)) => {
                        let holder = graph
                            .running
                            .iter()
                            .find(|r| r.id == loader)
                            .map(|r| holder_of(tenants, r.tenant, r.request));
                        let total = Duration::from_secs_f64(file_size as f64 / rates.load);
                        Step::Wait(Pending {
                            reason: WaitReason::Loading,
                            holder,
                            position: 0,
                            eta: Some(total.saturating_sub(now.saturating_duration_since(since))),
                        })
                    },
                    None => {
                        graph.loading = Some((run, now));
                        Step::Done(true)
                    },
                }
            },
            |_| {},
        )?;
        if !loader {
            return Ok(());
        }
        let start = self.clock.now();
        let result = self.session.load(&key.reference);
        let seconds = self.clock.now().saturating_duration_since(start).as_secs_f64();
        let mut state = self.lock();
        if result.is_ok() && seconds > 0.0 && file_size > 0 {
            state.rates.entry(path.clone()).or_default().load = file_size as f64 / seconds;
            state.models.entry(path.clone()).or_default().observe(
                Kind::Load,
                file_size as f64,
                seconds,
            );
        }
        if let Some(graph) = state.graphs.get_mut(&path) {
            graph.loading = None;
            graph.loaded |= result.is_ok();
        }
        drop(state);
        self.changed.notify_all();
        result
    }

    /// The sink of a write: read progress feeds the write's estimate.
    fn observer(
        self: &Arc<Self>,
        key: &GraphKey,
        run: u64,
        tenant: Option<TenantId>,
        on_event: Option<EventSink>,
        request: Option<u64>,
    ) -> SignalSink {
        let inner = self.clone();
        let path = key.location.path.clone();
        let progress = Mutex::new(ReadProgress::new(key.location.name.clone(), request));
        Arc::new(move |signal: &ReadSignal| {
            let now = inner.clock.now();
            {
                let mut state = inner.lock();
                let State { models, graphs, .. } = &mut *state;
                let models = models.entry(path.clone()).or_default();
                if let Some(running) = graphs.get_mut(&path).and_then(|graph| graph.run_mut(run)) {
                    running.work_tracker.signal(signal, now, models);
                    if matches!(signal, ReadSignal::Saving) {
                        running.saving_at.get_or_insert(now);
                    }
                }
            }
            let Some(event) = lock(&progress).update(signal) else {
                inner.changed.notify_all();
                return;
            };
            let event = &event;
            inner.deliver(tenant, on_event.as_ref(), event);
            if let Event::ReadProgress { .. } = event {
                let mut state = inner.lock();
                if let Some(running) = state.graphs.get_mut(&path).and_then(|graph| graph.run_mut(run)) {
                    if let Some(tracker) = &mut running.tracker {
                        tracker.update(event, now);
                    }
                }
                drop(state);
                inner.changed.notify_all();
            }
        })
    }

    /// Tell the tenants leasing the graph that a write or exclusive lease
    /// started.
    pub(super) fn announce_busy(
        &self,
        key: &GraphKey,
        run: u64,
    ) {
        let file_size = key.file_size();
        let event = {
            let mut state = self.lock();
            let now = self.clock.now();
            let rates = state.rates.get(&key.location.path).copied().unwrap_or_default();
            let State {
                tenants, graphs, ..
            } = &mut *state;
            let Some(graph) = graphs.get_mut(&key.location.path) else { return };
            let Some(running) = graph.run_mut(run) else { return };
            let (eta, _) = running.estimate(now, &rates, file_size);
            let tenant = running.tenant;
            let event = Event::GraphBusy {
                graph: key.location.name.clone(),
                holder: holder_of(tenants, tenant, running.request),
                eta_ms: eta.map(millis),
            };
            (event, tenant)
        };
        if let Some(sink) = &self.events {
            emit(sink, &event.0);
        }
        self.broadcast(&event.0, event.1);
    }

    fn execute(
        self: &Arc<Self>,
        caller: Caller,
        request: Request,
        opts: &ExecOptions,
    ) -> Result<Response, ApiError> {
        let tenant = self.begin(caller)?;
        let _active = Active(self, tenant);
        let Some(graph) = request.command.graph().map(str::to_string) else {
            return Ok(self.execute_list(request));
        };
        let key = self.key(&graph)?;
        let id = request.id;
        let access = Access::of(&request.command);
        let context = self.work_context(&key, &request.command)?;
        let work = Work::for_command_with_context(&request.command, context);
        if let Command::Close { save, .. } = request.command {
            let saved = self.close(tenant, &key, save, id, opts)?;
            return Ok(Response::from_result(id, Ok(CommandResult::Closed {
                graph: key.location.name,
                saved,
            })));
        }
        let needs_load = matches!(
            request.command,
            Command::Search { .. }
                | Command::Vertex { .. }
                | Command::Inputs { .. }
                | Command::Validate { .. }
                | Command::Render { .. }
                | Command::Export { .. }
                | Command::Read { .. }
                | Command::Save { .. }
        );
        if access == Access::Query {
            let run = self.admit_query(
                tenant,
                &key,
                LeaseAction::Implicit,
                Some(work.clone()),
                id,
                opts,
            )?;
            let mut guard = RunGuard::new(self, &key, run, tenant);
            if needs_load {
                self.ensure_loaded(tenant, &key, run, id, opts)?;
            }
            if let Some(running) = self
                .lock()
                .graphs
                .get_mut(&key.location.path)
                .and_then(|graph| graph.run_mut(run))
            {
                running
                    .work_tracker
                    .enter_phase(Phase::Running, self.clock.now());
            }
            let operation_started = self.clock.now();
            let response = self.session.execute(request);
            guard.success = response.is_ok();
            guard.loaded = Some(self.session.is_open(&key.location));
            if guard.success
                && let Some(phase) = work
                    .phases
                    .iter()
                    .find(|phase| phase.phase == Phase::Running)
                && let Some(running) = self
                    .lock()
                    .graphs
                    .get_mut(&key.location.path)
                    .and_then(|graph| graph.run_mut(run))
            {
                running.work_tracker.record_phase(
                    phase.kind,
                    phase.sample_size(),
                    self.clock
                        .now()
                        .saturating_duration_since(operation_started),
                );
            }
            return Ok(response);
        }
        let (cost, plan) = Cost::of(&request.command);
        let run = self.queue_write(
            tenant,
            &key,
            access,
            cost,
            work.clone(),
            plan,
            None,
            id,
            opts,
        )?;
        let mut guard = RunGuard::new(self, &key, run, tenant);
        if matches!(&request.command, Command::Read { create: true, .. }) {
            let bytes = super::work_context::graph_bytes(&key)?;
            let mut state = self.lock();
            let graph = state
                .graphs
                .get_mut(&key.location.path)
                .expect("an admitted graph");
            let loaded = graph.loaded;
            graph
                .run_mut(run)
                .expect("an admitted run")
                .work_tracker
                .reconcile_read_create(loaded, bytes);
        }
        if let Some(tenant) = tenant {
            let mut state = self.lock();
            let now = self.clock.now();
            if let Some(graph) = state.graphs.get_mut(&key.location.path) {
                graph.leases.entry(tenant).or_insert(Lease::new(LeaseMode::Shared, false, now));
            }
        }
        self.announce_busy(&key, run);
        if needs_load {
            self.ensure_loaded(tenant, &key, run, id, opts)?;
        }
        if matches!(&request.command, Command::Save { .. }) {
            if let Some(running) = self
                .lock()
                .graphs
                .get_mut(&key.location.path)
                .and_then(|graph| graph.run_mut(run))
            {
                running
                    .work_tracker
                    .enter_phase(Phase::Saving, self.clock.now());
            }
        }
        let delete = matches!(request.command, Command::Delete { .. });
        let observer = self.observer(&key, run, tenant, opts.on_event.clone(), id);
        let operation_started = self.clock.now();
        let response = self.session.execute_signals(request, observer);
        guard.success = response.is_ok();
        if guard.success {
            if let Some(phase) = work
                .phases
                .iter()
                .find(|phase| phase.phase == Phase::Running)
            {
                if !matches!(phase.kind, Kind::Create | Kind::ReadCreate) {
                    if let Some(running) = self
                        .lock()
                        .graphs
                        .get_mut(&key.location.path)
                        .and_then(|graph| graph.run_mut(run))
                    {
                        running.work_tracker.record_phase(
                            phase.kind,
                            phase.sample_size(),
                            self.clock
                                .now()
                                .saturating_duration_since(operation_started),
                        );
                    }
                }
            }
        }
        if let Outcome::Ok(CommandResult::Saved(report)) = &response.outcome {
            guard.saved = Some((
                self.clock
                    .now()
                    .saturating_duration_since(operation_started),
                report.bytes,
            ));
        }
        guard.loaded = Some(self.session.is_open(&key.location));
        if let Outcome::Ok(CommandResult::Read(report)) = &response.outcome {
            let chars = report.inputs.iter().map(|input| input.chars).sum();
            guard.read = Some((chars, report.saved.as_ref().map(|saved| saved.bytes)));
        }
        guard.removed = delete && response.is_ok();
        Ok(response)
    }
    pub(super) fn close(
        &self,
        tenant: Option<TenantId>,
        key: &GraphKey,
        save: bool,
        request: Option<u64>,
        opts: &ExecOptions,
    ) -> Result<Option<SaveReport>, ApiError> {
        let command = Command::Close {
            graph: key.reference.clone(),
            save,
        };
        let work = Work::for_command_with_context(&command, self.work_context(key, &command)?);
        let run = self.queue_write(
            tenant,
            key,
            Access::Close,
            Cost::Save,
            work,
            None,
            None,
            request,
            opts,
        )?;
        let mut guard = RunGuard::new(self, key, run, tenant);
        if save {
            if let Some(running) = self
                .lock()
                .graphs
                .get_mut(&key.location.path)
                .and_then(|graph| graph.run_mut(run))
            {
                running
                    .work_tracker
                    .enter_phase(Phase::Saving, self.clock.now());
            }
        }
        let start = self.clock.now();
        let result = self.session.unload(&key.reference, save);
        let elapsed = self.clock.now().saturating_duration_since(start);
        guard.loaded = Some(self.session.is_open(&key.location));
        if let Ok(saved) = &result {
            guard.success = true;
            guard.removed = true;
            guard.saved = saved.as_ref().map(|saved| (elapsed, saved.bytes));
            if !save
                && let Some(running) = self
                    .lock()
                    .graphs
                    .get_mut(&key.location.path)
                    .and_then(|graph| graph.run_mut(run))
            {
                running
                    .work_tracker
                    .record_phase(Kind::Close, 1.0, elapsed);
            }
        }
        result
    }

}
