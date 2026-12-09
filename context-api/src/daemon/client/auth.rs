//! Tenant registration (`hello`) and the credential of each request.

use std::sync::{
    Condvar,
    Mutex,
    MutexGuard,
};

use super::{
    RemoteBackend,
    reply::error,
};
use crate::{
    Control,
    ControlReply,
    DaemonInfo,
    ErrorKind,
    ErrorResponse,
    PROTOCOL_VERSION,
    Secret,
    TenantKind,
    util::sync::lock,
};

/// The tenant this client registered as (`hello`).
pub(super) struct Registration {
    pub(super) name: String,
    pub(super) kind: TenantKind,
    secret: Secret,
}

/// The registration shared by the clones of a [`RemoteBackend`].
///
/// A request chooses its credential only while no `hello` is under way, so
/// a renewal never lets a request of a registered client go out without
/// one: the old secret stays until the new one is there, and concurrent
/// callers wait for the renewal.
#[derive(Default)]
pub(super) struct TenantState {
    pub(super) registration: Option<Registration>,
    /// Register as this tenant before the first request (lazy start).
    pending: Option<(String, TenantKind)>,
    /// A `hello` is under way.
    renewing: bool,
    /// Counts registrations, so a rejected request knows whether its
    /// secret was renewed meanwhile.
    generation: u64,
}

#[derive(Default)]
pub(super) struct TenantCredential {
    pub(super) state: Mutex<TenantState>,
    changed: Condvar,
}

impl TenantCredential {
    /// The state once no `hello` is under way.
    fn settled(&self) -> MutexGuard<'_, TenantState> {
        let mut state = lock(&self.state);
        while state.renewing {
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state
    }
}

/// Ends a renewal whose `hello` panicked, so waiting callers go on.
struct Renewing<'a>(&'a TenantCredential);

impl Drop for Renewing<'_> {
    fn drop(&mut self) {
        lock(&self.0.state).renewing = false;
        self.0.changed.notify_all();
    }
}

/// The credential a request was sent with.
pub(super) struct Credential {
    pub(super) value: Option<String>,
    /// The registration whose secret `value` is.
    pub(super) generation: Option<u64>,
}

/// When [`RemoteBackend::hello`] sends a `hello`.
#[derive(Clone, Copy)]
pub(super) enum Renew {
    /// Always (an explicit `register`).
    Always,
    /// Unless registered (the first use of a lazy registration).
    IfUnregistered,
    /// Unless the registration `generation` was renewed meanwhile (after
    /// an `UnknownTenant` rejection of its secret).
    IfStill(u64),
}

impl RemoteBackend {
    /// The bearer credential of the next request: the tenant secret once
    /// registered, else the token. Waits while a `hello` is under way, and
    /// registers first if a lazy registration is pending.
    pub(super) fn credential(&self) -> Result<Credential, ErrorResponse> {
        loop {
            let state = self.tenant.settled();
            if let Some(registration) = &state.registration {
                return Ok(Credential {
                    value: Some(registration.secret.expose().to_string()),
                    generation: Some(state.generation),
                });
            }
            let Some((name, kind)) = state.pending.clone() else {
                return Ok(Credential {
                    value: self.token.clone(),
                    generation: None,
                });
            };
            drop(state);
            self.hello(&name, kind, Renew::IfUnregistered)?;
        }
    }

    /// Register as a tenant (`hello`): requests carry its secret from now
    /// on, and a daemon that no longer knows it gets a new `hello`.
    pub fn register(
        &self,
        name: &str,
        kind: TenantKind,
    ) -> Result<DaemonInfo, ErrorResponse> {
        self.hello(name, kind, Renew::Always)
            .map(|daemon| daemon.expect("an unconditional hello registers"))
    }

    /// Register as `name` before the first request that needs a credential
    /// (or at [`Self::ensure_registered`]), not now: a long-lived client
    /// starts without a round trip.
    pub fn register_lazily(
        &self,
        name: &str,
        kind: TenantKind,
    ) {
        let mut state = lock(&self.tenant.state);
        if state.registration.is_none() {
            state.pending = Some((name.to_string(), kind));
        }
    }

    /// Register as `name` unless registered (also completes a lazy
    /// registration).
    pub fn ensure_registered(
        &self,
        name: &str,
        kind: TenantKind,
    ) -> Result<(), ErrorResponse> {
        self.hello(name, kind, Renew::IfUnregistered).map(drop)
    }

    /// Whether this client registered as a tenant.
    pub fn is_registered(&self) -> bool {
        lock(&self.tenant.state).registration.is_some()
    }

    /// Send `hello` as `renew` says; `Ok(None)` if it was not needed (a
    /// concurrent caller registered). While it runs, requests wait for it
    /// and the old registration stays.
    pub(super) fn hello(
        &self,
        name: &str,
        kind: TenantKind,
        renew: Renew,
    ) -> Result<Option<DaemonInfo>, ErrorResponse> {
        {
            let mut state = self.tenant.settled();
            let needed = match renew {
                Renew::Always => true,
                Renew::IfUnregistered => state.registration.is_none(),
                Renew::IfStill(generation) => state.generation == generation,
            };
            if !needed {
                return Ok(None);
            }
            state.renewing = true;
        }
        let renewing = Renewing(&self.tenant);
        // `hello` carries the token (or nothing), never an old secret.
        let reply = self.control_once(
            Control::Hello {
                name: name.to_string(),
                kind,
                pid: std::process::id(),
                protocol: PROTOCOL_VERSION,
            },
            self.token.as_deref(),
        );
        // The new registration replaces the old one in the same critical
        // section that ends the renewal.
        std::mem::forget(renewing);
        let mut state = lock(&self.tenant.state);
        state.renewing = false;
        self.tenant.changed.notify_all();
        match reply? {
            ControlReply::Hello {
                tenant_secret,
                daemon,
                ..
            } => {
                state.registration = Some(Registration {
                    name: name.to_string(),
                    kind,
                    secret: tenant_secret,
                });
                state.pending = None;
                state.generation += 1;
                Ok(Some(daemon))
            },
            reply => Err(error(
                ErrorKind::Io,
                format!("unexpected reply to hello from {}: {reply:?}", self.url),
                None,
            )),
        }
    }
}
