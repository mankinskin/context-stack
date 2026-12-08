//! MCP over streamable HTTP at `/v1/mcp` (plan §5.6).
//!
//! The tools are the handlers of `context-mcp` ([`ContextServer`]) running
//! over the daemon's own host, so there is no second graph store. rmcp's
//! streamable-HTTP service does the protocol; [`Sessions`] is its session
//! manager:
//!
//! - every MCP session is a tenant of kind `mcp-http`, registered through
//!   [`AppState::register`] (bound to the request's token). The session id
//!   is a random value of its own, not the tenant's secret (the logs show
//!   session ids, and a secret is a credential); [`Sessions`] maps it to
//!   the tenant. Its name, `<token name>`, becomes
//!   `<token name>:<clientInfo.name>` (`<clientInfo.name>` without a token)
//!   when `initialize` is parsed ([`Host::rename_tenant`]); the kind is not
//!   part of the name, holder texts prefix it;
//! - the `GET` stream is the tenant's event channel, `DELETE` ends the
//!   tenant (its leases are released), and a session whose tenant ended
//!   (idle, revoked token, daemon exit) is unknown: `404`;
//! - a session belongs to the token that created it.
//!
//! Permissions come from the token (the tools' commands go through
//! [`AppState::execute_blocking`]), and the daemon reads no client paths:
//! the tools are served without their `files` parameter.

mod backend;
mod names;
mod sessions;

use std::{
    collections::HashMap,
    sync::{
        Arc,
        Mutex,
        OnceLock,
    },
};

use axum::{
    body::Body,
    extract::{
        Request as HttpRequest,
        State,
    },
    http::Method,
    response::Response as HttpResponse,
    Extension,
};
use context_api::{
    util::sync::lock,
    ErrorKind,
    ErrorResponse,
};
use context_daemon::{
    Caller,
    TenantId,
};
use context_mcp::{
    ContextServer,
    McpConfig,
};
use futures_util::StreamExt;
use rmcp::transport::{
    streamable_http_server::{
        session::local::LocalSessionManager,
        SessionId,
    },
    StreamableHttpServerConfig,
    StreamableHttpService,
};

use self::{
    backend::{
        SlotBackend,
        SlotControls,
        Unbound,
    },
    sessions::Sessions,
};
use crate::{
    routes::{
        error,
        error_reply,
        status_for,
    },
    state::{
        Access,
        AppState,
    },
};

/// What the rmcp service calls into during one HTTP request: the request's
/// state and access, and the session that `get_service` prepared for
/// `create_session` (they run one after the other for an `initialize`).
struct Scope {
    state: AppState,
    access: Access,
    pending: Mutex<Option<Arc<Slot>>>,
    /// Why `create_session` refused to register the session.
    refused: Mutex<Option<ErrorResponse>>,
}

tokio::task_local! {
    static SCOPE: Arc<Scope>;
}

/// The tenant of one MCP session, set once its session exists. Without one
/// (a request that rmcp serves without a session) the tools run as an
/// anonymous caller, with the token's permissions.
struct Slot {
    state: AppState,
    access: Access,
    tenant: OnceLock<TenantId>,
}

impl Slot {
    fn caller(&self) -> Caller {
        self.tenant.get().map_or(Caller::Anonymous, |tenant| Caller::Tenant(*tenant))
    }
}

type Service = StreamableHttpService<ContextServer, Sessions>;

/// The `/v1/mcp` endpoint of a daemon.
pub(crate) struct Mcp {
    service: Service,
    sessions: Arc<Sessions>,
}

impl Mcp {
    pub(crate) fn new(state: &AppState) -> Self {
        let config = state.config();
        // Policies of the daemon: no client paths, deletes by the token's
        // `delete` permission (checked with every command).
        let mut mcp = McpConfig::new(&config.store_dir);
        mcp.allow_delete = true;
        mcp.render_cap = config.render_cap;
        let template = ContextServer::with_backend(Arc::new(Unbound), mcp).without_files();
        let factory = move || {
            let scope = SCOPE
                .try_with(Arc::clone)
                .map_err(|_| std::io::Error::other("a session is prepared outside a request"))?;
            let slot = Arc::new(Slot {
                state: scope.state.clone(),
                access: scope.access.clone(),
                tenant: OnceLock::new(),
            });
            *lock(&scope.pending) = Some(slot.clone());
            Ok(template
                .for_backend(Arc::new(SlotBackend(slot.clone())))
                .with_controls(Arc::new(SlotControls(slot))))
        };
        let sessions = Arc::new(Sessions {
            state: state.downgrade(),
            local: LocalSessionManager::default(),
            entries: Mutex::new(HashMap::new()),
        });
        let mut service_config = StreamableHttpServerConfig::default().disable_allowed_hosts();
        // The origin and host guard of the listener runs before.
        service_config.sse_keep_alive = Some(config.keepalive);
        service_config.max_request_body_bytes = config.max_body;
        Self {
            service: StreamableHttpService::new(factory, sessions.clone(), service_config),
            sessions,
        }
    }

    pub(crate) async fn sweep(&self) {
        self.sessions.sweep().await;
    }

    pub(crate) async fn end_all(&self) {
        self.sessions.end_all().await;
    }
}

/// `/v1/mcp`: the rmcp service, within the request's access.
pub(crate) async fn route(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    request: HttpRequest,
) -> HttpResponse {
    let mcp = state.mcp();
    if request.method() == Method::DELETE {
        let id = request
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .map(|id| SessionId::from(id.to_string()));
        if let Some(id) = id {
            if !mcp.sessions.alive(&id, &access).await {
                return unknown_session();
            }
        }
    }
    let scope = Arc::new(Scope {
        state: state.clone(),
        access: access.clone(),
        pending: Mutex::new(None),
        refused: Mutex::new(None),
    });
    let response = SCOPE.scope(scope.clone(), mcp.service.handle(request)).await;
    if let Some(err) = lock(&scope.refused).take() {
        return error_reply(status_for(err.kind), err);
    }
    let (parts, body) = response.into_parts();
    // Streams end with the token or the listener.
    let ended = async move { access.ended().await };
    let body = Body::from_stream(Body::new(body).into_data_stream().take_until(ended));
    HttpResponse::from_parts(parts, body)
}

fn unknown_session() -> HttpResponse {
    let mut error = error(ErrorKind::UnknownTenant, "unknown or ended MCP session; send initialize again");
    error.hint = Some("the session ended (DELETE, idle or revoked token): start a new one with initialize".into());
    error_reply(status_for(ErrorKind::UnknownTenant), error)
}
