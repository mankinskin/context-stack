//! Controls of a host: leases, loads and closes.

use std::time::Duration;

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
    guards::{
        Active,
        RunGuard,
    },
    request::RequestRun,
    state::{
        GraphKey,
        Lease,
        millis,
    },
    wait::assert_not_in_sink,
};
use context_telemetry::emit;

use crate::{
    signals::LeaseChange,
    work::{
    Event as WorkEvent,
    Fixed,
    Work,
    },
};
use context_api::{
    control::{
        Control,
        ControlOutcome,
        ControlReply,
        ControlRequest,
        ControlResponse,
        LeaseMode,
    },
    error::{
        ApiError,
        ErrorResponse,
    },
    util::sync::lock,
};

impl Host {
    /// Run the controls a host implements (`hello`, `lease`, `release`,
    /// `load`, `close`); the daemon-wide ones (`status`, `shutdown`,
    /// `configure`, listeners, tokens) are `Unsupported` here.
    pub fn control(
        &self,
        caller: Caller,
        request: ControlRequest,
        opts: &ExecOptions,
    ) -> ControlResponse {
        assert_not_in_sink();
        let id = request.id;
        let need_tenant = || {
            caller.tenant().ok_or_else(|| {
                ApiError::InvalidInput("leases need a registered tenant (hello)".into())
            })
        };
        let result = match request.control {
            Control::Hello {
                name,
                kind,
                pid,
                protocol,
            } => self.hello(&name, kind, pid, protocol).map(|registration| ControlReply::Hello {
                tenant_secret: registration.secret,
                public_id: registration.public_id,
                daemon: self.inner.daemon.clone(),
            }),
            Control::Lease {
                graph,
                mode,
                wait_ms,
                ttl_ms,
            } => need_tenant()
                .and_then(|tenant| self.lease(tenant, &graph, mode, ttl_ms, &opts.with_wait(wait_ms))),
            Control::Release { graph } => need_tenant().and_then(|tenant| self.release(tenant, &graph)),
            Control::Load { graph } => self.load(caller, &graph, opts),
            Control::Close {
                graph,
                save,
                wait_ms,
                force,
            } => self.close(caller, &graph, save, force, &opts.with_wait(wait_ms)),
            _ => Err(ApiError::Unsupported("this control is handled by the daemon".into())),
        };
        ControlResponse {
            id,
            outcome: match result {
                Ok(reply) => ControlOutcome::Ok(reply),
                Err(err) => ControlOutcome::Error(ErrorResponse::from(&err)),
            },
        }
    }

    /// Take, renew, upgrade or downgrade a pinned lease and load the graph.
    /// The ttl counts from the grant (after any wait and the load), and
    /// without an open event channel it is capped at `lease-idle` (`capped`
    /// in the reply); the reply has the remaining ttl in effect. If the
    /// request fails, the tenant's previous lease stays as it was.
    pub fn lease(
        &self,
        tenant: TenantId,
        graph: &str,
        mode: LeaseMode,
        ttl_ms: Option<u64>,
        opts: &ExecOptions,
    ) -> Result<ControlReply, ApiError> {
        assert_not_in_sink();
        let _call = self.inner.enter(Some(tenant))?;
        self.inner.lease(tenant, graph, mode, ttl_ms, opts)
    }

    pub fn release(
        &self,
        tenant: TenantId,
        graph: &str,
    ) -> Result<ControlReply, ApiError> {
        assert_not_in_sink();
        let key = self.inner.key(graph)?;
        let mut state = self.inner.lock();
        let now = self.inner.clock.now();
        self.inner.sweep(&mut state, now);
        let session = state.sessions.get_mut(&tenant).ok_or(ApiError::UnknownTenant)?;
        session.last_active = now;
        let public_id = session.public_id.clone();
        let removed = state
            .access
            .get_mut(&key.location.path)
            .and_then(|graph| graph.leases.remove(&tenant));
        if let Some(lease) = removed {
            self.inner.span.in_scope(|| {
                emit!(LeaseChange {
                    tenant: public_id,
                    graph: key.location.name.clone(),
                    action: "released".into(),
                    mode: format!("{:?}", lease.mode),
                })
            });
        }
        drop(state);
        self.inner.changed.notify_all();
        Ok(ControlReply::Released {
            graph: key.location.name,
        })
    }

    /// Load a graph without a lease.
    pub fn load(
        &self,
        caller: Caller,
        graph: &str,
        opts: &ExecOptions,
    ) -> Result<ControlReply, ApiError> {
        assert_not_in_sink();
        let _call = self.inner.enter(caller.tenant())?;
        self.inner.load(caller, graph, opts)
    }

    /// Save (if `save`), unload and drop the file lock and all leases, as
    /// one exclusive operation: running requests finish first, queued
    /// writers and new requests get `Closed`. `Busy` while another tenant
    /// holds an exclusive lease (or after `wait_ms`). An exclusive lease
    /// past `exclusive-idle` has already ended, so `force` needs no
    /// separate takeover; before that time a forced close is refused like
    /// any other.
    pub fn close(
        &self,
        caller: Caller,
        graph: &str,
        save: bool,
        force: bool,
        opts: &ExecOptions,
    ) -> Result<ControlReply, ApiError> {
        assert_not_in_sink();
        let _ = force;
        let _call = self.inner.enter(caller.tenant())?;
        let key = self.inner.key(graph)?;
        let tenant = self.inner.begin(caller)?;
        let _active = Active(&self.inner, tenant);
        let saved = self.inner.close(tenant, &key, save, None, opts)?;
        Ok(ControlReply::Closed {
            graph: key.location.name,
            saved,
        })
    }
}

impl Inner {
    fn lease(
        &self,
        tenant: TenantId,
        graph: &str,
        mode: LeaseMode,
        ttl_ms: Option<u64>,
        opts: &ExecOptions,
    ) -> Result<ControlReply, ApiError> {
        let key = self.key(graph)?;
        if !key.location.path.is_file() {
            return Err(ApiError::GraphNotFound {
                graph: key.location.name,
            });
        }
        let tenant = self.begin(Caller::Tenant(tenant))?.expect("a tenant");
        let _active = Active(self, Some(tenant));
        let (now, holds_exclusive) = {
            let state = self.lock();
            let holds = state
                .access
                .get(&key.location.path)
                .and_then(|graph| graph.leases.get(&tenant))
                .is_some_and(|lease| lease.mode == LeaseMode::Exclusive);
            (self.clock.now(), holds)
        };
        let work = Work::lease(self.graphs.is_open(&key.location), key.file_size());
        // Its ttl starts when it is granted, after any wait and the load.
        let lease = Lease::new(mode, true, now);
        let upgrade = mode == LeaseMode::Exclusive && !holds_exclusive;
        let admitted = if upgrade {
            self.queue_write(
                AdmitRequest {
                    key: &key,
                    tenant: Some(tenant),
                    access: Access::Upgrade,
                    work,
                    lease: Some(lease),
                    request: None,
                },
                opts,
            )?
        } else {
            self.admit_query(
                AdmitQuery {
                    key: &key,
                    tenant: Some(tenant),
                    action: LeaseAction::Pin(lease),
                    work: Some(work),
                    request: None,
                },
                opts,
            )?
        };
        let run = RequestRun { key: &key, admitted: &admitted, tenant: Some(tenant), request: None, opts };
        let progress = &admitted.progress;
        let mut guard = RunGuard::new(self, &key, &admitted, Some(tenant));
        guard.rollback = true;
        if upgrade {
            self.announce_busy(&key, admitted.run);
        }
        self.ensure_loaded(&run)?;
        guard.loaded = Some(self.graphs.is_open(&key.location));
        progress.apply(WorkEvent::BeginFixed(Fixed::Open));
        let opened_at = self.clock.now();
        let (ttl_ms, capped) = self.grant(tenant, &key, ttl_ms)?;
        guard.success = true;
        let now = self.clock.now();
        progress.apply_at(
            WorkEvent::CompleteFixed {
                phase: Fixed::Open,
                size: None,
                elapsed: now.saturating_duration_since(opened_at),
            },
            now,
        );
        guard.rollback = false;
        Ok(ControlReply::Lease {
            graph: key.location.name,
            mode,
            pinned: true,
            ttl_ms,
            capped,
        })
    }

    /// Start the ttl of a pinned lease that was admitted and loaded: without
    /// an open event channel it is capped at `lease-idle`. Returns the
    /// remaining ttl in effect and whether it was capped.
    fn grant(
        &self,
        tenant: TenantId,
        key: &GraphKey,
        ttl_ms: Option<u64>,
    ) -> Result<(Option<u64>, bool), ApiError> {
        let mut state = self.lock();
        let now = self.clock.now();
        let lease_idle = state.timing.lease_idle;
        let channel_open = !lock(&state.sessions.get(&tenant).ok_or(ApiError::UnknownTenant)?.channels).is_empty();
        let ttl = ttl_ms.map(Duration::from_millis);
        let (ttl, capped) = match (channel_open, ttl) {
            (true, ttl) => (ttl, false),
            (false, Some(ttl)) if ttl <= lease_idle => (Some(ttl), false),
            (false, _) => (Some(lease_idle), true),
        };
        let lease = state
            .access
            .get_mut(&key.location.path)
            .and_then(|graph| graph.leases.get_mut(&tenant))
            .ok_or(ApiError::UnknownTenant)?;
        lease.expires_at = ttl.map(|ttl| now + ttl);
        lease.last_used = now;
        let mode = lease.mode;
        let remaining = lease.expiry().map(|at| millis(at.saturating_duration_since(now)));
        self.span.in_scope(|| {
            emit!(LeaseChange {
                tenant: state.sessions[&tenant].public_id.clone(),
                graph: key.location.name.clone(),
                action: "granted".into(),
                mode: format!("{mode:?}"),
            })
        });
        Ok((remaining, capped))
    }

    fn load(
        &self,
        caller: Caller,
        graph: &str,
        opts: &ExecOptions,
    ) -> Result<ControlReply, ApiError> {
        let key = self.key(graph)?;
        if !key.location.path.is_file() {
            return Err(ApiError::GraphNotFound {
                graph: key.location.name,
            });
        }
        let tenant = self.begin(caller)?;
        let _active = Active(self, tenant);
        let admitted = self.admit_query(
            AdmitQuery {
                key: &key,
                tenant,
                action: LeaseAction::None,
                work: Some(Work::load(self.graphs.is_open(&key.location), key.file_size())),
                request: None,
            },
            opts,
        )?;
        let mut guard = RunGuard::new(self, &key, &admitted, tenant);
        self.ensure_loaded(&RequestRun { key: &key, admitted: &admitted, tenant, request: None, opts })?;
        guard.loaded = Some(self.graphs.is_open(&key.location));
        guard.success = true;
        Ok(ControlReply::Loaded {
            graph: key.location.name,
        })
    }
}
