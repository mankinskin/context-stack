//! Running graph commands: loading, reads in a request span, closing.

use super::{
    Caller,
    ExecOptions,
    Host,
    Inner,
    TenantId,
    access::Access,
    admission::{
        AdmitQuery,
        AdmitRequest,
        LeaseAction,
    },
    delivery::{
        GraphBusy,
        assert_not_in_sink,
    },
    guards::{
        Active,
        RunGuard,
    },
    progress::RequestProgress,
    request::{
        RequestRun,
        labels,
    },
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
    input,
    types::SaveReport,
};
use context_telemetry::emit;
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
        let received = self.inner.clock.now();
        self.inner.in_host(|| {
            self.inner.enter(caller.tenant())
                .and_then(|_call| self.inner.execute(caller, request, opts, received))
                .unwrap_or_else(|err| Response::from_result(id, Err(err)))
        })
    }
}

impl Inner {
    /// Load the graph of an admitted request unless it is loaded; one
    /// request loads, the others wait for it.
    pub(super) fn ensure_loaded(
        &self,
        run: &RequestRun<'_>,
    ) -> Result<(), ApiError> {
        let RequestRun { key, admitted, request, opts, .. } = *run;
        let progress = &admitted.progress;
        if !key.location.path.is_file() {
            progress.apply(WorkEvent::LoadReady { measured: None });
            return Ok(());
        }
        let path = key.location.path.clone();
        let file_size = key.file_size();
        let mut waiter = Waiter::new(self, key, request, opts)
            .loading(admitted.run);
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
                            eta: Some(loading.progress.loading_remaining(now)),
                        })
                    },
                    None => {
                        progress.begin_load(file_size, now);
                        graph.loading = Some(admitted.run);
                        Step::Done(true)
                    },
                }
            },
            |_| {},
        )?;
        if !loader {
            progress.apply(WorkEvent::LoadReady { measured: None });
            return Ok(());
        }
        progress.publish();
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
            progress.apply_at(WorkEvent::LoadReady { measured: Some((file_size, elapsed)) }, now);
        }
        self.changed.notify_all();
        result
    }

    /// Tell the tenants leasing the graph that a write or exclusive lease
    /// started.
    pub(super) fn announce_busy(
        &self,
        key: &GraphKey,
        run: u64,
    ) {
        let signal = {
            let state = self.lock();
            let State {
                sessions: tenants, access: graphs, ..
            } = &*state;
            let Some(running) = graphs.get(&key.location.path).and_then(|graph| graph.run(run)) else {
                return;
            };
            let tenant = running.tenant;
            GraphBusy {
                graph: key.location.name.clone(),
                path: key.location.path.to_str().map(str::to_owned),
                except: tenant.map(|tenant| tenant.0),
                holder: serde_json::to_string(&holder_of(tenants, tenant, running.request))
                    .expect("serializable wait holder"),
                eta_ms: millis(running.progress.remaining()),
            }
        };
        let GraphBusy { graph, path, except, holder, eta_ms } = signal;
        emit!(GraphBusy { graph, path, except, holder, eta_ms });
    }

    fn execute(
        &self,
        caller: Caller,
        request: Request,
        opts: &ExecOptions,
        received: std::time::Instant,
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
        let labels = match &request.command {
            Command::Read { inputs, .. } | Command::Create { inputs, .. } => labels(inputs),
            _ => Vec::new(),
        };
        let command = request.command.name();
        self.with_request(
            &key,
            tenant,
            request.id,
            command,
            labels,
            opts,
            received,
            Some(|result| result.as_ref().is_ok_and(Response::is_ok)),
            || self.execute_graph(tenant, request, opts, key.clone()),
        )
    }

    fn execute_graph(
        &self,
        tenant: Option<TenantId>,
        request: Request,
        opts: &ExecOptions,
        key: GraphKey,
    ) -> Result<Response, ApiError> {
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
            let admitted = self.admit_query(
                AdmitQuery {
                    key: &key,
                    tenant,
                    action: LeaseAction::Implicit,
                    work: Some(work),
                    request: id,
                },
                opts,
            )?;
            let mut guard = RunGuard::new(self, &key, &admitted, tenant);
            let run = RequestRun { key: &key, admitted: &admitted, tenant, request: id, opts };
            let progress = &admitted.progress;
            if needs_load {
                self.ensure_loaded(&run)?;
            }
            progress.apply(WorkEvent::BeginFixed(Fixed::Operation));
            progress.ensure_published();
            let operation_started = self.clock.now();
            let response = self.execute_in_span(&run, request);
            guard.success = response.is_ok();
            guard.loaded = Some(self.graphs.is_open(&key.location));
            if guard.success {
                self.complete_operation(progress, operation_started);
            }
            return Ok(response);
        }
        let admitted = self.queue_write(
            AdmitRequest {
                key: &key,
                tenant,
                access,
                work,
                lease: None,
                request: id,
            },
            opts,
        )?;
        let mut guard = RunGuard::new(self, &key, &admitted, tenant);
        let run = RequestRun { key: &key, admitted: &admitted, tenant, request: id, opts };
        let progress = &admitted.progress;
        if matches!(&request.command, Command::Read { create: true, .. }) {
            let bytes = super::work_context::graph_bytes(&key)?;
            let loaded = self
                .lock()
                .access
                .get(&key.location.path)
                .expect("an admitted graph")
                .loaded;
            progress.reconcile_read_create(loaded, bytes);
        }
        if let Some(tenant) = tenant {
            let mut state = self.lock();
            let now = self.clock.now();
            if let Some(graph) = state.access.get_mut(&key.location.path) {
                graph.leases.entry(tenant).or_insert(Lease::new(LeaseMode::Shared, false, now));
            }
        }
        self.announce_busy(&key, admitted.run);
        if needs_load {
            self.ensure_loaded(&run)?;
        }
        let fixed = match &request.command {
            Command::Create { .. } | Command::Read { .. } => None,
            Command::Save { .. } => Some(Fixed::Save),
            _ => Some(Fixed::Operation),
        };
        if let Some(phase) = fixed {
            progress.apply(WorkEvent::BeginFixed(phase));
        }
        progress.ensure_published();
        let delete = matches!(request.command, Command::Delete { .. });
        let operation_started = self.clock.now();
        let response = self.execute_in_span(&run, request);
        guard.success = response.is_ok();
        if guard.success && matches!(fixed, Some(Fixed::Operation)) {
            self.complete_operation(progress, operation_started);
        }
        let saved = match &response.outcome {
            Outcome::Ok(CommandResult::Saved(report)) => Some(report.bytes),
            Outcome::Ok(CommandResult::Read(report)) => report.saved.as_ref().map(|saved| saved.bytes),
            _ => None,
        };
        if let Some(bytes) = saved {
            progress.complete_save(bytes, self.clock.now());
        }
        guard.loaded = Some(self.graphs.is_open(&key.location));
        guard.removed = delete && response.is_ok();
        Ok(response)
    }

    fn complete_operation(
        &self,
        progress: &RequestProgress,
        started: std::time::Instant,
    ) {
        let now = self.clock.now();
        progress.apply_at(
            WorkEvent::CompleteFixed {
                phase: Fixed::Operation,
                size: None,
                elapsed: now.saturating_duration_since(started),
            },
            now,
        );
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
        let admitted = self.queue_write(
            AdmitRequest {
                key,
                tenant,
                access: Access::Close,
                work,
                lease: None,
                request,
            },
            opts,
        )?;
        let mut guard = RunGuard::new(self, key, &admitted, tenant);
        let progress = &admitted.progress;
        if let Some(span) = progress.events().and_then(|events| events.span.upgrade()) {
            self.attach_progress(&span, &admitted)?;
        }
        progress.apply(WorkEvent::BeginFixed(Fixed::Close));
        progress.ensure_published();
        let start = self.clock.now();
        let result = self.graphs.unload(&key.reference, save);
        let now = self.clock.now();
        guard.loaded = Some(self.graphs.is_open(&key.location));
        if let Ok(saved) = &result {
            guard.success = true;
            guard.removed = true;
            if let Some(saved) = saved {
                progress.complete_save(saved.bytes, now);
            } else if !save {
                progress.apply_at(
                    WorkEvent::CompleteFixed {
                        phase: Fixed::Close,
                        size: None,
                        elapsed: now.saturating_duration_since(start),
                    },
                    now,
                );
            }
        }
        result
    }

}
