//! The session manager of `/v1/mcp`: MCP sessions as tenants of the host.
//! Each MCP session registers one tenant, so it has one `TenantSession`.

use std::{
    collections::HashMap,
    pin::Pin,
    sync::{
        Arc,
        Mutex,
    },
    task::{
        Context,
        Poll,
    },
};

use context_api::{
    util::sync::lock,
    ApiError,
    Event,
    EventSink,
    Secret,
    TenantKind,
};
use context_daemon::{
    ChannelId,
    Host,
    TenantId,
};
use futures_util::Stream;
use rmcp::transport::{
    streamable_http_server::{
        session::local::{
            create_local_session,
            EventId,
            LocalSessionManager,
            LocalSessionManagerError,
            SessionConfig,
            SessionError,
        },
        SessionId,
        SessionManager,
    },
    WorkerTransport,
};

use super::{
    names::{
        clean_client_name,
        tenant_name,
    },
    SCOPE,
};
use crate::state::{
    Access,
    WeakState,
};

/// How long a session may take to send its `initialize` after the session
/// id was issued.
const INIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// One MCP session of the daemon.
pub(super) struct Entry {
    handle: rmcp::transport::streamable_http_server::session::local::LocalSessionHandle,
    tenant: TenantId,
    public_id: String,
    secret: Secret,
    /// Sessions belong to the token that created them.
    grant: Option<Arc<crate::tokens::Grant>>,
}

/// The session manager of `/v1/mcp`: rmcp's local session workers, with the
/// lifetime of each decided by the host's tenant rule.
pub(crate) struct Sessions {
    pub(super) state: WeakState,
    pub(super) local: LocalSessionManager,
    pub(super) entries: Mutex<HashMap<SessionId, Entry>>,
}

fn io_error(message: impl Into<String>) -> LocalSessionManagerError {
    LocalSessionManagerError::SessionError(SessionError::Io(std::io::Error::other(message.into())))
}

impl Sessions {
    fn host(&self) -> Option<Host> {
        self.state.upgrade().map(|state| state.host().clone())
    }

    /// Whether `id` is a live session of the request's token: its tenant
    /// has not ended. Counts as activity of the tenant.
    pub(super) async fn alive(
        &self,
        id: &SessionId,
        access: &Access,
    ) -> bool {
        let (tenant, secret, owned) = {
            let entries = lock(&self.entries);
            match entries.get(id) {
                Some(entry) => (
                    entry.tenant,
                    entry.secret.clone(),
                    match (&entry.grant, access.grant()) {
                        (None, None) => true,
                        (Some(own), Some(other)) => Arc::ptr_eq(own, other),
                        _ => false,
                    },
                ),
                None => return false,
            }
        };
        let Some(host) = self.host() else { return false };
        match host.authenticate(secret.expose()) {
            Ok(current) if current == tenant => {
                owned && host.touch(tenant).is_ok()
            },
            _ => {
                self.end(id).await;
                false
            },
        }
    }

    /// Name the session's tenant after its client (`initialize` is parsed).
    fn rename(
        &self,
        id: &SessionId,
        client: &str,
    ) {
        let Some(host) = self.host() else { return };
        let (tenant, name) = {
            let entries = lock(&self.entries);
            let Some(entry) = entries.get(id) else { return };
            (entry.tenant, tenant_name(entry.grant.as_ref(), Some(client)))
        };
        let _ = host.rename_tenant(tenant, &name);
    }

    /// Remove a session and end its tenant: its leases are released.
    async fn end(
        &self,
        id: &SessionId,
    ) {
        let Some(entry) = lock(&self.entries).remove(id) else { return };
        let _ = self.local.sessions.write().await.remove(id);
        let _ = entry.handle.close().await;
        if let Some(state) = self.state.upgrade() {
            let host = state.host().clone();
            let tenant = entry.tenant;
            let _ = tokio::task::spawn_blocking(move || host.end_tenant(tenant)).await;
            state.forget_tenants(&[entry.public_id]);
        }
    }

    /// End the sessions whose tenant ended (idle, revoked token).
    pub(crate) async fn sweep(&self) {
        let Some(host) = self.host() else { return };
        let sessions: Vec<(SessionId, Secret)> = lock(&self.entries)
            .iter()
            .map(|(id, entry)| (id.clone(), entry.secret.clone()))
            .collect();
        for (id, secret) in sessions {
            if host.authenticate(secret.expose()).is_err() {
                self.end(&id).await;
            }
        }
    }

    pub(crate) async fn end_all(&self) {
        let ids: Vec<SessionId> = lock(&self.entries).keys().cloned().collect();
        for id in ids {
            self.end(&id).await;
        }
    }
}

/// A stream that closes the tenant's event channel when dropped (the client
/// closed its `GET`, or the session ended). Without a channel it is the
/// stream of a request, which the tenant's lifetime does not depend on.
struct Channel<S> {
    inner: S,
    open: Option<(Host, TenantId, ChannelId)>,
}

impl<S: Stream + Unpin> Stream for Channel<S> {
    type Item = S::Item;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

impl<S> Drop for Channel<S> {
    fn drop(&mut self) {
        if let Some((host, tenant, id)) = self.open.take() {
            host.close_channel(tenant, id);
        }
    }
}

impl SessionManager for Sessions {
    type Error = LocalSessionManagerError;
    type Transport = WorkerTransport<rmcp::transport::streamable_http_server::session::local::LocalSessionWorker>;

    async fn create_session(&self) -> Result<(SessionId, Self::Transport), Self::Error> {
        let scope = SCOPE
            .try_with(Arc::clone)
            .map_err(|_| io_error("a session is created outside a request"))?;
        let slot = lock(&scope.pending)
            .take()
            .ok_or_else(|| io_error("no session was prepared for this request"))?;
        let name = tenant_name(scope.access.grant(), None);
        let registration = scope
            .state
            .register(&name, TenantKind::McpHttp, 0, scope.state.info().protocol, &scope.access)
            .map_err(|err| {
                let message = err.message.clone();
                *lock(&scope.refused) = Some(err);
                io_error(message)
            })?;
        let id = SessionId::from(crate::tokens::generate());
        let mut config = SessionConfig::default();
        // The host's tenant rule decides when a session ends.
        config.keep_alive = None;
        config.init_timeout = Some(INIT_TIMEOUT);
        let (handle, worker) = create_local_session(id.clone(), config);
        self.local.sessions.write().await.insert(id.clone(), handle.clone());
        lock(&self.entries).insert(id.clone(), Entry {
            handle,
            tenant: registration.tenant,
            public_id: registration.public_id,
            secret: registration.secret,
            grant: scope.access.grant().cloned(),
        });
        let _ = slot.tenant.set(registration.tenant);
        Ok((id, WorkerTransport::spawn(worker)))
    }

    async fn initialize_session(
        &self,
        id: &SessionId,
        message: rmcp::model::ClientJsonRpcMessage,
    ) -> Result<rmcp::model::ServerJsonRpcMessage, Self::Error> {
        let client = serde_json::to_value(&message)
            .ok()
            .and_then(|message| message["params"]["clientInfo"]["name"].as_str().map(clean_client_name))
            .filter(|name| !name.is_empty());
        let reply = self.local.initialize_session(id, message).await;
        if let Some(client) = client {
            self.rename(id, &client);
        }
        reply
    }

    async fn has_session(
        &self,
        id: &SessionId,
    ) -> Result<bool, Self::Error> {
        let Ok(scope) = SCOPE.try_with(Arc::clone) else { return Ok(false) };
        Ok(self.alive(id, &scope.access).await)
    }

    async fn close_session(
        &self,
        id: &SessionId,
    ) -> Result<(), Self::Error> {
        self.end(id).await;
        Ok(())
    }

    async fn create_stream(
        &self,
        id: &SessionId,
        message: rmcp::model::ClientJsonRpcMessage,
    ) -> Result<
        impl Stream<Item = rmcp::transport::streamable_http_server::session::ServerSseMessage> + Send + Sync + 'static,
        Self::Error,
    > {
        self.local.create_stream(id, message).await
    }

    async fn accept_message(
        &self,
        id: &SessionId,
        message: rmcp::model::ClientJsonRpcMessage,
    ) -> Result<(), Self::Error> {
        self.local.accept_message(id, message).await
    }

    async fn create_standalone_stream(
        &self,
        id: &SessionId,
    ) -> Result<
        impl Stream<Item = rmcp::transport::streamable_http_server::session::ServerSseMessage> + Send + Sync + 'static,
        Self::Error,
    > {
        let stream = self.local.create_standalone_stream(id).await?;
        self.channel(id, stream)
    }

    async fn resume(
        &self,
        id: &SessionId,
        last_event_id: String,
    ) -> Result<
        impl Stream<Item = rmcp::transport::streamable_http_server::session::ServerSseMessage> + Send + Sync + 'static,
        Self::Error,
    > {
        last_event_id.parse::<EventId>()?;
        // An id with a request part (`<index>/<request>`) belongs to a
        // request's stream; the standalone stream is the tenant's channel.
        let standalone = !last_event_id.contains('/');
        let stream = self.local.resume(id, last_event_id).await?;
        if standalone {
            self.channel(id, stream)
        } else {
            Ok(Channel {
                inner: Box::pin(stream),
                open: None,
            })
        }
    }
}

impl Sessions {
    /// `stream` as the tenant's event channel. Channels of a tenant are
    /// counted one by one, so the previous stream of a reconnected client
    /// closing later does not close this one.
    fn channel<S: Stream + Send + Sync + 'static>(
        &self,
        id: &SessionId,
        stream: S,
    ) -> Result<Channel<Pin<Box<S>>>, LocalSessionManagerError> {
        let tenant = lock(&self.entries)
            .get(id)
            .map(|entry| entry.tenant)
            .ok_or_else(|| LocalSessionManagerError::SessionNotFound(id.clone()))?;
        let host = self.host().ok_or_else(|| io_error("the daemon is shutting down"))?;
        // The tools send their progress to their own requests; what the
        // channel carries is the tenant's liveness (§5.2).
        let sink: EventSink = Arc::new(|_: &Event| {});
        let channel = host
            .open_channel(tenant, sink)
            .map_err(|err: ApiError| io_error(err.to_string()))?;
        Ok(Channel {
            inner: Box::pin(stream),
            open: Some((host, tenant, channel)),
        })
    }
}
