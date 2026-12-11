//! The `control` entry point and the dispatch of the controls.

use context_telemetry::fields;
use std::{
    sync::{
        atomic::Ordering,
        Arc,
    },
    time::Duration,
};

use context_api::{
    util::sync::lock,
    ApiError,
    Control,
    ControlOutcome,
    ControlReply,
    ControlRequest,
    ControlResponse,
    ErrorKind,
    ErrorResponse,
    Secret,
};
use context_daemon::{
    Caller,
    ExecOptions,
    TenantId,
};

use super::{
    access::{
        control_permission,
        Access,
        Scope,
    },
    AppState,
};
use crate::{
    routes::error,
    tokens,
};

impl AppState {
    /// Run a control of `caller` arriving with `access`.
    pub async fn control(
        &self,
        caller: Caller,
        access: &Access,
        request: ControlRequest,
    ) -> ControlResponse {
        self.control_with(caller, access, request, ExecOptions::default()).await
    }

    pub(crate) async fn control_with(
        &self,
        caller: Caller,
        access: &Access,
        request: ControlRequest,
        opts: ExecOptions,
    ) -> ControlResponse {
        let id = request.id;
        let outcome = match self.run_control(caller, access, request, opts).await {
            Ok(reply) => ControlOutcome::Ok(reply),
            Err(mut error) => {
                self.add_log_tail(access, &mut error);
                ControlOutcome::Error(error)
            },
        };
        ControlResponse { id, outcome }
    }

    async fn run_control(
        &self,
        caller: Caller,
        access: &Access,
        request: ControlRequest,
        opts: ExecOptions,
    ) -> Result<ControlReply, ErrorResponse> {
        let ControlRequest { id, control } = request;
        let daemon = &self.inner.daemon;
        if access.scope == Scope::Client {
            let Some(needed) = control_permission(&control) else {
                return Err(error(
                    ErrorKind::Forbidden,
                    "this control is served on the store socket only (not on public listeners)",
                ));
            };
            access.check(needed)?;
        }
        let label = self.caller_label(caller);
        tracing::info!({ fields::TENANT } = %label, control = control_name(&control), "control");
        let host = self.inner.host.clone();
        let api = |err: ApiError| ErrorResponse::from(&err);
        match control {
            Control::Hello {
                name,
                kind,
                pid,
                protocol,
            } => {
                let registration = self.register(&name, kind, pid, protocol, access)?;
                tracing::info!(
                    { fields::TENANT } = %registration.public_id,
                    %name,
                    ?kind,
                    { fields::PID } = pid,
                    "tenant registered"
                );
                Ok(ControlReply::Hello {
                    tenant_secret: registration.secret,
                    public_id: registration.public_id,
                    daemon: self.info(),
                })
            },
            Control::Status {} => {
                self.touch(caller)?;
                let mut status = self.status().await;
                if access.scope == Scope::Client {
                    self.redact(caller, &mut status);
                }
                Ok(ControlReply::Status { status })
            },
            Control::End {} => {
                let Caller::Tenant(tenant) = caller else {
                    return Err(error(ErrorKind::InvalidInput, "ending a tenant needs a registered tenant (hello)"));
                };
                self.end_tenants(vec![tenant]).await;
                self.forget_tenants(&[label]);
                Ok(ControlReply::Ended)
            },
            Control::Shutdown { force } => {
                self.touch(caller)?;
                self.shutdown_control(caller, force).await
            },
            Control::Configure {
                graph_idle_ms,
                idle_exit_ms,
                save,
                save_interval_ms,
                max_tenants_per_token,
            } => {
                self.touch(caller)?;
                if max_tenants_per_token == Some(0) {
                    return Err(error(ErrorKind::InvalidInput, "max_tenants_per_token must be at least 1"));
                }
                self.set_save(save, save_interval_ms)?;
                if let Some(ms) = graph_idle_ms {
                    host.set_graph_idle(Duration::from_millis(ms));
                }
                if let Some(ms) = idle_exit_ms {
                    *lock(&daemon.idle_exit) = Duration::from_millis(ms);
                }
                if let Some(limit) = max_tenants_per_token {
                    daemon.max_tenants_per_token.store(limit, Ordering::Relaxed);
                }
                Ok(ControlReply::Configured {
                    settings: self.settings(),
                })
            },
            Control::Listen { addr, cors } => {
                self.touch(caller)?;
                let local = self.listen(&addr, cors).await?;
                Ok(ControlReply::Listening {
                    addr: local.to_string(),
                })
            },
            Control::Unlisten { addr } => {
                self.touch(caller)?;
                let local = self.unlisten(&addr).await?;
                Ok(ControlReply::Unlistened {
                    addr: local.to_string(),
                })
            },
            Control::TokenIssue {
                name,
                permissions,
                token,
            } => {
                self.touch(caller)?;
                let value = token.map_or_else(tokens::generate, |token| token.expose().to_string());
                lock(&daemon.tokens).issue(&name, &permissions, &value)?;
                tracing::info!(client = %name, "token issued");
                Ok(ControlReply::TokenIssued {
                    name,
                    token: Secret::new(value),
                })
            },
            Control::TokenRevoke { name } => {
                self.touch(caller)?;
                let Some(grant) = lock(&daemon.tokens).revoke(&name) else {
                    return Err(error(ErrorKind::NotFound, format!("no token named '{name}'")));
                };
                let ended: Vec<TenantId> = {
                    let mut tenants = lock(&daemon.tenants);
                    let ended: Vec<TenantId> = tenants
                        .iter()
                        .filter(|(_, meta)| meta.grant.as_ref().is_some_and(|g| Arc::ptr_eq(g, &grant)))
                        .map(|(tenant, _)| *tenant)
                        .collect();
                    tenants.retain(|tenant, _| !ended.contains(tenant));
                    ended
                };
                tracing::info!(client = %name, tenants = ended.len(), "token revoked");
                self.end_tenants(ended).await;
                Ok(ControlReply::TokenRevoked { name })
            },
            Control::TokenList {} => {
                self.touch(caller)?;
                Ok(ControlReply::Tokens {
                    tokens: lock(&daemon.tokens).entries(),
                })
            },
            control => {
                let request = ControlRequest { id, control };
                tokio::task::spawn_blocking(move || host.control(caller, request, &opts))
                    .await
                    .map_err(|err| api(ApiError::Internal(format!("control task failed: {err}"))))?
                    .into_result()
            },
        }
    }
}

fn control_name(control: &Control) -> &'static str {
    match control {
        Control::Hello { .. } => "hello",
        Control::Lease { .. } => "lease",
        Control::Release { .. } => "release",
        Control::Load { .. } => "load",
        Control::Close { .. } => "close",
        Control::Status {} => "status",
        Control::End {} => "end",
        Control::Shutdown { .. } => "shutdown",
        Control::Configure { .. } => "configure",
        Control::Listen { .. } => "listen",
        Control::Unlisten { .. } => "unlisten",
        Control::TokenIssue { .. } => "token_issue",
        Control::TokenRevoke { .. } => "token_revoke",
        Control::TokenList {} => "token_list",
    }
}
