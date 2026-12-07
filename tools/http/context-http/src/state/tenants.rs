//! Tenants of the daemon: registration, the public ids and tokens they
//! hold, and who a credential identifies.

use std::{
    collections::{
        HashMap,
        HashSet,
    },
    sync::{
        atomic::Ordering,
        Arc,
    },
};

use context_api::{
    host::{
        Caller,
        Registration,
        TenantId,
    },
    util::sync::lock,
    DaemonStatus,
    ErrorKind,
    ErrorResponse,
    TenantKind,
};

use super::{
    access::Access,
    AppState,
    TenantMeta,
};
use crate::{
    routes::error,
    tokens::{
        Grant,
        Lookup,
    },
};

impl AppState {
    /// Public id of a tenant, `anonymous` without one (for logs).
    pub(crate) fn caller_label(
        &self,
        caller: Caller,
    ) -> String {
        match caller {
            Caller::Anonymous => "anonymous".into(),
            Caller::Tenant(tenant) => lock(&self.inner.daemon.tenants)
                .get(&tenant)
                .map_or_else(|| "unknown".into(), |meta| meta.public_id.clone()),
        }
    }

    /// Forget the public ids of ended tenants.
    pub(crate) fn forget_tenants(
        &self,
        ended: &[String],
    ) {
        lock(&self.inner.daemon.tenants).retain(|_, meta| !ended.contains(&meta.public_id));
    }

    /// Register a tenant that holds the token of `access` (`hello`, and the
    /// sessions of `/v1/mcp`): revoking the token ends it.
    pub(crate) fn register(
        &self,
        name: &str,
        kind: TenantKind,
        pid: u32,
        protocol: u32,
        access: &Access,
    ) -> Result<Registration, ErrorResponse> {
        // The tenant map stays locked from the count to the insert, so
        // concurrent registrations cannot overshoot the limit.
        let mut tenants = lock(&self.inner.daemon.tenants);
        if let Some(grant) = &access.grant {
            let limit = self.inner.daemon.max_tenants_per_token.load(Ordering::Relaxed) as usize;
            let holds = |tenants: &HashMap<TenantId, TenantMeta>| {
                tenants
                    .values()
                    .filter(|meta| meta.grant.as_ref().is_some_and(|g| Arc::ptr_eq(g, grant)))
                    .count()
            };
            if holds(&tenants) >= limit {
                // Tenants that ended idle may not be reaped yet.
                let live: HashSet<String> =
                    self.inner.host.tenants().into_iter().map(|tenant| tenant.public_id).collect();
                tenants.retain(|_, meta| live.contains(&meta.public_id));
                if holds(&tenants) >= limit {
                    let mut err = error(
                        ErrorKind::TooManyTenants,
                        format!("token '{}' already has {limit} live tenants", grant.name),
                    );
                    err.hints = vec![
                        "end idle sessions (`DELETE /v1/mcp`, or let them expire)".into(),
                        "or raise the limit (`--max-tenants-per-token`, or `configure`)".into(),
                    ];
                    err.hint = err.hints.first().cloned();
                    return Err(err);
                }
            }
        }
        let registration = self
            .inner
            .host
            .hello(name, kind, pid, protocol)
            .map_err(|err| ErrorResponse::from(&err))?;
        tenants.insert(registration.tenant, TenantMeta {
            public_id: registration.public_id.clone(),
            grant: access.grant.clone(),
        });
        drop(tenants);
        if access.check(None).is_err() {
            // The token was revoked while the tenant registered.
            self.inner.host.end_tenant(registration.tenant);
            lock(&self.inner.daemon.tenants).remove(&registration.tenant);
            return Err(error(ErrorKind::Forbidden, "the token was revoked"));
        }
        Ok(registration)
    }

    /// End tenants (and their leases) now.
    pub(super) async fn end_tenants(
        &self,
        tenants: Vec<TenantId>,
    ) {
        let host = self.inner.host.clone();
        let _ = tokio::task::spawn_blocking(move || {
            for tenant in tenants {
                host.end_tenant(tenant);
            }
        })
        .await;
    }

    /// What a public client may see of `status`: the graphs it leases, and
    /// neither the socket, the listeners, the tokens nor a failed exit.
    pub(super) fn redact(
        &self,
        caller: Caller,
        status: &mut DaemonStatus,
    ) {
        let own = match caller {
            Caller::Anonymous => None,
            Caller::Tenant(_) => Some(self.caller_label(caller)),
        };
        status
            .graphs
            .retain(|graph| own.as_ref().is_some_and(|own| graph.leases.iter().any(|lease| &lease.public_id == own)));
        status.socket.clear();
        status.listeners.clear();
        status.tokens.clear();
        status.exit_error = None;
    }

    pub(super) fn touch(
        &self,
        caller: Caller,
    ) -> Result<(), ErrorResponse> {
        match caller {
            Caller::Anonymous => Ok(()),
            Caller::Tenant(tenant) => self.inner.host.touch(tenant).map_err(|err| ErrorResponse::from(&err)),
        }
    }

    /// The identity behind a credential of a public listener: a client
    /// token (an anonymous caller), or the secret of a tenant that
    /// registered with one.
    pub(crate) fn identify(
        &self,
        credential: &str,
    ) -> Identity {
        match lock(&self.inner.daemon.tokens).find(credential) {
            Lookup::Token(grant) => return Identity::Granted(Caller::Anonymous, grant),
            Lookup::Revoked => return Identity::Revoked,
            Lookup::Unknown => {},
        }
        let Ok(tenant) = self.inner.host.authenticate(credential) else {
            return Identity::Unknown;
        };
        let grant = lock(&self.inner.daemon.tenants).get(&tenant).and_then(|meta| meta.grant.clone());
        match grant {
            Some(grant) => Identity::Granted(Caller::Tenant(tenant), grant),
            None => Identity::Unknown,
        }
    }
}

/// What a credential of a public listener identifies.
pub(crate) enum Identity {
    /// A caller with the token that grants its permissions.
    Granted(Caller, Arc<Grant>),
    /// The value of a revoked token.
    Revoked,
    Unknown,
}
