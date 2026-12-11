//! Registration, authentication, channels and expiry of tenants.

use std::{
    collections::HashSet,
    fs,
    io::Read,
    time::{
        Instant,
        SystemTime,
        UNIX_EPOCH,
    },
};

use super::{
    Caller,
    ChannelId,
    Host,
    Inner,
    Registration,
    TenantId,
    state::{
        State,
        TenantSession,
        millis,
    },
    wait::assert_not_in_sink,
};
use context_telemetry::emit;

use crate::signals::{
    LeaseChange,
    Session,
};
use context_api::{
    control::{
        Secret,
        TenantInfo,
        TenantKind,
    },
    error::ApiError,
    util::sync::lock,
};
use super::delivery::{
    EventChannel,
    Observer,
};

impl Host {
    /// Register a tenant; `DaemonIncompatible` for another protocol.
    pub fn hello(
        &self,
        name: &str,
        kind: TenantKind,
        pid: u32,
        protocol: u32,
    ) -> Result<Registration, ApiError> {
        self.inner.hello(name, kind, pid, protocol)
    }

    /// The tenant of a secret; `UnknownTenant` if it ended or never existed.
    pub fn authenticate(
        &self,
        secret: &str,
    ) -> Result<TenantId, ApiError> {
        let mut state = self.inner.lock();
        self.inner.sweep(&mut state, self.inner.clock.now());
        state.secrets.get(secret).copied().ok_or(ApiError::UnknownTenant)
    }

    /// Record activity of a tenant (any request counts).
    pub fn touch(
        &self,
        tenant: TenantId,
    ) -> Result<(), ApiError> {
        let mut state = self.inner.lock();
        let now = self.inner.clock.now();
        self.inner.sweep(&mut state, now);
        let tenant = state.sessions.get_mut(&tenant).ok_or(ApiError::UnknownTenant)?;
        tenant.last_active = now;
        Ok(())
    }

    /// Change the name of a tenant (status, wait messages, `graph_busy` and
    /// `locked` errors); nothing else of it changes. `UnknownTenant` if it
    /// ended.
    pub fn rename_tenant(
        &self,
        tenant: TenantId,
        name: &str,
    ) -> Result<(), ApiError> {
        let mut state = self.inner.lock();
        self.inner.sweep(&mut state, self.inner.clock.now());
        let tenant = state.sessions.get_mut(&tenant).ok_or(ApiError::UnknownTenant)?;
        tenant.name = name.to_string();
        Ok(())
    }

    /// The tenant's event channel opened: it stays alive while the channel
    /// is open, and receives events of its leased graphs and of requests
    /// sent without their own sink. A bounded worker runs the sink; a slow
    /// consumer can miss events. A tenant at its channel limit must close
    /// one before opening another. Opening a channel removes the caps that
    /// closing the tenant's last one put on its pinned leases.
    pub fn open_channel(
        &self,
        tenant: TenantId,
        sink: Observer,
    ) -> Result<ChannelId, ApiError> {
        let mut state = self.inner.lock();
        let now = self.inner.clock.now();
        self.inner.sweep(&mut state, now);
        let id = state.next_id();
        let entry = state.sessions.get_mut(&tenant).ok_or(ApiError::UnknownTenant)?;
        let limit = self.inner.max_event_channels;
        if lock(&entry.channels).len() >= limit {
            return Err(ApiError::InvalidInput(format!(
                "tenant already has the maximum of {limit} open event channels; close one first"
            )));
        }
        let channel = EventChannel::new(sink).map_err(ApiError::from)?;
        lock(&entry.channels).insert(id, channel);
        entry.last_active = now;
        for lease in state.access.values_mut().filter_map(|graph| graph.leases.get_mut(&tenant)) {
            lease.channel_cap = None;
        }
        Ok(ChannelId(id))
    }

    /// The channel closed: the tenant falls back to the idle rule
    /// (`lease-idle` from now). When it was the tenant's last channel, its
    /// pinned leases end `lease-idle` from now, unless a channel opens
    /// again before.
    pub fn close_channel(
        &self,
        tenant: TenantId,
        channel: ChannelId,
    ) {
        let mut state = self.inner.lock();
        let now = self.inner.clock.now();
        let State {
            timing,
            sessions: tenants,
            access: graphs,
            ..
        } = &mut *state;
        let Some(entry) = tenants.get_mut(&tenant) else { return };
        let (closed, empty) = {
            let mut channels = lock(&entry.channels);
            let closed = channels.remove(&channel.0);
            (closed, channels.is_empty())
        };
        entry.last_active = now;
        if let Some(closed) = closed {
            closed.close();
        } else {
            return;
        }
        if empty {
            let cap = now + timing.lease_idle;
            for lease in graphs.values_mut().filter_map(|graph| graph.leases.get_mut(&tenant)) {
                if lease.pinned {
                    lease.channel_cap = Some(cap);
                }
            }
        }
    }

    /// End a tenant now (`DELETE /v1/mcp`, revoked token): its leases end.
    pub fn end_tenant(
        &self,
        tenant: TenantId,
    ) {
        assert_not_in_sink();
        let mut state = self.inner.lock();
        if let Some(tenant) = Inner::remove_tenant(&mut state, tenant) {
            self.inner.span.in_scope(|| {
                emit!(Session {
                    tenant,
                    event: "ended".into(),
                })
            });
        }
        drop(state);
        self.inner.changed.notify_all();
    }

    pub fn tenants(&self) -> Vec<TenantInfo> {
        let mut state = self.inner.lock();
        let now = self.inner.clock.now();
        self.inner.sweep(&mut state, now);
        let mut tenants: Vec<_> = state
            .sessions
            .values()
            .map(|t| TenantInfo {
                public_id: t.public_id.clone(),
                name: t.name.clone(),
                kind: t.kind,
                pid: t.pid,
                channel_open: !lock(&t.channels).is_empty(),
                idle_ms: millis(now.saturating_duration_since(t.last_active)),
            })
            .collect();
        tenants.sort_by(|a, b| a.public_id.cmp(&b.public_id));
        tenants
    }
}

impl Inner {
    fn hello(
        &self,
        name: &str,
        kind: TenantKind,
        pid: u32,
        protocol: u32,
    ) -> Result<Registration, ApiError> {
        // The reported protocol: a test hook of the daemon may raise it.
        if protocol != self.daemon.protocol {
            return Err(ApiError::DaemonIncompatible {
                daemon: format!(
                    "{} (protocol {}, pid {})",
                    self.daemon.version, self.daemon.protocol, self.daemon.pid
                ),
                client: format!("protocol {protocol}"),
                hints: vec![
                    "use a client of the daemon's version, or stop the daemon when it is idle: `context-cli daemon stop`".into(),
                ],
            });
        }
        let mut state = self.lock();
        let now = self.clock.now();
        self.sweep(&mut state, now);
        let secret = random_hex(16);
        let public_id = loop {
            let id = random_hex(4);
            if state.sessions.values().all(|t| t.public_id != id) {
                break id;
            }
        };
        let id = TenantId(super::NEXT_TENANT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        self.span.in_scope(|| {
            emit!(Session {
                tenant: public_id.clone(),
                event: "hello".into(),
            })
        });
        state.secrets.insert(secret.clone(), id);
        state.sessions.insert(id, TenantSession {
            secret: secret.clone(),
            public_id: public_id.clone(),
            name: name.to_string(),
            kind,
            pid,
            channels: Default::default(),
            last_active: now,
            active: 0,
        });
        Ok(Registration {
            tenant: id,
            secret: Secret::new(secret),
            public_id,
        })
    }

    fn remove_tenant(
        state: &mut State,
        tenant: TenantId,
    ) -> Option<String> {
        let removed = state.sessions.remove(&tenant)?;
        for (_, channel) in std::mem::take(&mut *lock(&removed.channels)) {
            channel.close();
        }
        state.secrets.remove(&removed.secret);
        for graph in state.access.values_mut() {
            graph.leases.remove(&tenant);
        }
        Some(removed.public_id)
    }

    /// End expired tenants and leases; forget idle unloaded graphs.
    /// Returns the public ids of ended tenants.
    pub(super) fn sweep(
        &self,
        state: &mut State,
        now: Instant,
    ) -> Vec<String> {
        let timing = state.timing.clone();
        let ended: Vec<TenantId> = state
            .sessions
            .iter()
            .filter(|(_, tenant)| !tenant.alive(now, &timing))
            .map(|(id, _)| *id)
            .collect();
        let ended: Vec<String> = ended
            .into_iter()
            .filter_map(|tenant| Self::remove_tenant(state, tenant))
            .collect();
        let _host = self.span.enter();
        for tenant in &ended {
            emit!(Session {
                tenant: tenant.clone(),
                event: "expired".into(),
            });
        }
        let mut expired = false;
        let State {
            sessions,
            access,
            ..
        } = &mut *state;
        for graph in access.values_mut() {
            let busy: HashSet<TenantId> = graph
                .running
                .iter()
                .filter_map(|run| run.tenant)
                .chain(graph.queue.iter().filter_map(|ticket| ticket.tenant))
                .collect();
            let before = graph.leases.len();
            let name = graph.name().to_string();
            graph.leases.retain(|tenant, lease| {
                let keep = busy.contains(tenant) || lease.valid(now, &timing);
                if !keep {
                    emit!(LeaseChange {
                        tenant: sessions.get(tenant).map(|session| session.public_id.clone()).unwrap_or_default(),
                        graph: name.clone(),
                        action: "expired".into(),
                        mode: format!("{:?}", lease.mode),
                    });
                }
                keep
            });
            expired |= graph.leases.len() != before;
        }
        state.access.retain(|_, graph| !graph.idle());
        if expired || !ended.is_empty() {
            self.changed.notify_all();
        }
        ended
    }

    /// Mark a call of `caller` in progress; `UnknownTenant` for an ended
    /// tenant.
    pub(super) fn begin(
        &self,
        caller: Caller,
    ) -> Result<Option<TenantId>, ApiError> {
        let Some(tenant) = caller.tenant() else {
            return Ok(None);
        };
        let mut state = self.lock();
        let now = self.clock.now();
        self.sweep(&mut state, now);
        let entry = state.sessions.get_mut(&tenant).ok_or(ApiError::UnknownTenant)?;
        entry.active += 1;
        entry.last_active = now;
        Ok(Some(tenant))
    }
}

/// `bytes` random bytes as hex, from the OS where available.
fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    let filled = fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut buffer))
        .is_ok();
    if !filled {
        use std::hash::{
            BuildHasher,
            Hasher,
        };
        for chunk in buffer.chunks_mut(8) {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u128(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or_default(),
            );
            let value = hasher.finish().to_le_bytes();
            let len = chunk.len();
            chunk.copy_from_slice(&value[..len]);
        }
    }
    buffer.iter().map(|byte| format!("{byte:02x}")).collect()
}
