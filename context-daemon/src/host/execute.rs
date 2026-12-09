//! Running graph commands: loading, observing reads, closing.

use std::sync::{
    Arc,
    Mutex,
};

use super::{
    Caller,
    ExecOptions,
    Host,
    Inner,
    TenantId,
    access::Access,
    admission::LeaseAction,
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
    input,
    types::SaveReport,
    util::sync::lock,
};
use crate::ops::read::{
    ReadSignal,
    SignalSink,
};
use crate::work::{
    Event as WorkEvent,
    Fixed,
    Work,
    needs_loaded_graph,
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
            self.with_running(key, run, |running| {
                running.work_tracker.load_ready(None, self.clock.now());
            });
            return Ok(());
        }
        let path = key.location.path.clone();
        let file_size = key.file_size();
        let mut waiter = Waiter::new(self, key, tenant, request, opts);
        let loader = self.wait_until(
            &mut waiter,
            |state, now, _| {
                let State {
                    sessions: tenants, access: graphs, ..
                } = state;
                let Some(graph) = graphs.get_mut(&path) else {
                    return Step::Done(false);
                };
                if graph.loaded {
                    return Step::Done(false);
                }
                match graph.loading {
                    Some(loader) => {
                        let loading = graph.run(loader).expect("the loader is running");
                        let holder = holder_of(tenants, loading.tenant, loading.request);
                        Step::Wait(Pending {
                            reason: WaitReason::Loading,
                            holder: Some(holder),
                            position: 0,
                            eta: Some(loading.work_tracker.loading_remaining(now)),
                        })
                    },
                    None => {
                        graph.run_mut(run).expect("the loader is admitted")
                            .work_tracker.begin_load(file_size, now);
                        graph.loading = Some(run);
                        Step::Done(true)
                    },
                }
            },
            |_| {},
        )?;
        if !loader {
            self.with_running(key, run, |running| {
                running.work_tracker.load_ready(None, self.clock.now());
            });
            return Ok(());
        }
        let start = self.clock.now();
        let result = self.graphs.load(&key.reference);
        let now = self.clock.now();
        let elapsed = now.saturating_duration_since(start);
        let mut state = self.lock();
        if let Some(graph) = state.access.get_mut(&path) {
            graph.loading = None;
            graph.loaded |= result.is_ok();
        }
        drop(state);
        if result.is_ok() {
            self.with_running(key, run, |running| {
                running.work_tracker.load_ready(Some((file_size, elapsed)), now);
            });
        }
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
        let key = key.clone();
        let progress = Mutex::new(ReadProgress::new(key.location.name.clone(), request));
        Arc::new(move |signal: &ReadSignal| {
            let now = inner.clock.now();
            inner.with_running(&key, run, |running| {
                running.work_tracker.update(WorkEvent::Read(signal), now);
            });
            let event = lock(&progress).update(signal);
            if let Some(event) = event {
                inner.deliver(tenant, on_event.as_ref(), &event);
            }
            inner.changed.notify_all();
        })
    }

    /// Tell the tenants leasing the graph that a write or exclusive lease
    /// started.
    pub(super) fn announce_busy(
        &self,
        key: &GraphKey,
        run: u64,
    ) {
        let event = {
            let state = self.lock();
            let now = self.clock.now();
            let State {
                sessions: tenants, access: graphs, ..
            } = &*state;
            let Some(running) = graphs.get(&key.location.path).and_then(|graph| graph.run(run)) else {
                return;
            };
            let tenant = running.tenant;
            let event = Event::GraphBusy {
                graph: key.location.name.clone(),
                holder: holder_of(tenants, tenant, running.request),
                eta_ms: Some(millis(running.work_tracker.remaining(now))),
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
        let request = Request {
            id: request.id,
            command: input::normalize(request.command)?,
        };
        let tenant = self.begin(caller)?;
        let _active = Active(self, tenant);
        let Some(graph) = request.command.graph().map(str::to_string) else {
            return Ok(self.execute_list(request));
        };
        let key = self.key(&graph)?;
        let id = request.id;
        let access = Access::of(&request.command);
        let context = self.work_context(&key)?;
        let work = Work::for_command_with_context(&request.command, context);
        if let Command::Close { save, .. } = request.command {
            let saved = self.close(tenant, &key, save, id, opts)?;
            return Ok(Response::from_result(id, Ok(CommandResult::Closed {
                graph: key.location.name,
                saved,
            })));
        }
        let needs_load = needs_loaded_graph(&request.command);
        if access == Access::Query {
            let run = self.admit_query(
                tenant,
                &key,
                LeaseAction::Implicit,
                Some(work),
                id,
                opts,
            )?;
            let mut guard = RunGuard::new(self, &key, run, tenant);
            if needs_load {
                self.ensure_loaded(tenant, &key, run, id, opts)?;
            }
            self.with_running(&key, run, |running| {
                running.work_tracker.update(WorkEvent::BeginFixed(Fixed::Operation), self.clock.now());
            });
            let operation_started = self.clock.now();
            let response = self.graphs.execute(request);
            guard.success = response.is_ok();
            guard.loaded = Some(self.graphs.is_open(&key.location));
            if guard.success {
                self.complete_operation(&key, run, operation_started);
            }
            return Ok(response);
        }
        let run = self.queue_write(
            tenant,
            &key,
            access,
            work,
            None,
            id,
            opts,
        )?;
        let mut guard = RunGuard::new(self, &key, run, tenant);
        if matches!(&request.command, Command::Read { create: true, .. }) {
            let bytes = super::work_context::graph_bytes(&key)?;
            let loaded = self
                .lock()
                .access
                .get(&key.location.path)
                .expect("an admitted graph")
                .loaded;
            self.with_running(&key, run, |running| {
                running.work_tracker.reconcile_read_create(loaded, bytes);
            })
            .expect("an admitted run");
        }
        if let Some(tenant) = tenant {
            let mut state = self.lock();
            let now = self.clock.now();
            if let Some(graph) = state.access.get_mut(&key.location.path) {
                graph.leases.entry(tenant).or_insert(Lease::new(LeaseMode::Shared, false, now));
            }
        }
        self.announce_busy(&key, run);
        if needs_load {
            self.ensure_loaded(tenant, &key, run, id, opts)?;
        }
        let fixed = match &request.command {
            Command::Create { .. } | Command::Read { .. } => None,
            Command::Save { .. } => Some(Fixed::Save),
            _ => Some(Fixed::Operation),
        };
        if let Some(phase) = fixed {
            self.with_running(&key, run, |running| {
                running.work_tracker.update(WorkEvent::BeginFixed(phase), self.clock.now());
            });
        }
        let delete = matches!(request.command, Command::Delete { .. });
        let observer = self.observer(&key, run, tenant, opts.on_event.clone(), id);
        let operation_started = self.clock.now();
        let response = self.graphs.execute_signals(request, observer);
        guard.success = response.is_ok();
        if guard.success && matches!(fixed, Some(Fixed::Operation)) {
            self.complete_operation(&key, run, operation_started);
        }
        let saved = match &response.outcome {
            Outcome::Ok(CommandResult::Saved(report)) => Some(report.bytes),
            Outcome::Ok(CommandResult::Read(report)) => report.saved.as_ref().map(|saved| saved.bytes),
            _ => None,
        };
        if let Some(bytes) = saved {
            self.with_running(&key, run, |running| {
                running.work_tracker.complete_save(bytes, self.clock.now());
            });
        }
        guard.loaded = Some(self.graphs.is_open(&key.location));
        guard.removed = delete && response.is_ok();
        Ok(response)
    }

    fn complete_operation(
        &self,
        key: &GraphKey,
        run: u64,
        started: std::time::Instant,
    ) {
        let now = self.clock.now();
        self.with_running(key, run, |running| {
            running.work_tracker.update(WorkEvent::CompleteFixed {
                phase: Fixed::Operation,
                size: None,
                elapsed: now.saturating_duration_since(started),
            }, now);
        });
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
        let work = Work::for_command_with_context(&command, self.work_context(key)?);
        let run = self.queue_write(
            tenant,
            key,
            Access::Close,
            work,
            None,
            request,
            opts,
        )?;
        let mut guard = RunGuard::new(self, key, run, tenant);
        let begin = if save { WorkEvent::CloseSaving } else { WorkEvent::BeginFixed(Fixed::Close) };
        self.with_running(key, run, |running| {
            running.work_tracker.update(begin, self.clock.now());
        });
        let start = self.clock.now();
        let result = self.graphs.unload(&key.reference, save);
        let now = self.clock.now();
        guard.loaded = Some(self.graphs.is_open(&key.location));
        if let Ok(saved) = &result {
            guard.success = true;
            guard.removed = true;
            self.with_running(key, run, |running| {
                if let Some(saved) = saved {
                    running.work_tracker.complete_save(saved.bytes, now);
                } else if !save {
                    running.work_tracker.update(WorkEvent::CompleteFixed {
                        phase: Fixed::Close,
                        size: None,
                        elapsed: now.saturating_duration_since(start),
                    }, now);
                }
            });
        }
        result
    }

}
