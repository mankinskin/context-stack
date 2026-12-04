//! Control requests of the store daemon and their replies.
//!
//! Controls are a request family separate from graph [`crate::Command`]s:
//! they register tenants, take leases, and manage the daemon. They are
//! additive, and the data model does not change.
//!
//! Compatibility (protocol [`PROTOCOL_VERSION`]): strict for requests a
//! daemon executes ([`Control`] and [`crate::Command`] reject unknown fields,
//! so an option is never silently dropped), tolerant for what peers receive
//! (replies, events and error responses ignore unknown fields, and unknown
//! events, error kinds, replies, wait reasons and tenant kinds deserialize
//! to their `Unknown` variant).
//!
//! JSON shapes:
//! - request: `{"id": 1, "control": "lease", "graph": "g", "mode": "exclusive"}`
//! - success: `{"id": 1, "ok": {"reply": "released", "graph": "g"}}`
//! - failure: `{"id": 1, "error": {"kind": "unknown_tenant", "message": "..."}}`

use serde::{
    Deserialize,
    Serialize,
};

use crate::{
    error::ErrorResponse,
    ts_export,
    types::SaveReport,
};

/// Version of the wire protocol. Raised only for a breaking change;
/// additive changes keep it.
pub const PROTOCOL_VERSION: u32 = 1;

/// A credential (tenant secret or token value). Debug output hides it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(
        &self,
        f: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        f.write_str("***")
    }
}

ts_export! {
    /// What kind of client a tenant is.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub enum TenantKind {
        #[serde(rename = "mcp")]
        Mcp,
        #[serde(rename = "mcp-http")]
        McpHttp,
        #[serde(rename = "cli")]
        Cli,
        #[serde(rename = "shell")]
        Shell,
        #[serde(rename = "viewer")]
        Viewer,
        /// A kind this version does not know (a newer peer).
        #[serde(other, rename = "unknown")]
        #[cfg_attr(feature = "ts-gen", ts(rename = "unknown"))]
        Unknown,
    }

    /// What a client token allows on a public listener.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum TokenPermission {
        /// Queries, `status` and leases.
        Query,
        /// `read`, `create`, `import` and `close`.
        Write,
        /// `delete` and `import` with overwrite.
        Delete,
    }

    /// Strength of a lease on a graph.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum LeaseMode {
        /// Queries run concurrently with other shared holders; reads queue
        /// on the graph's writer slot.
        Shared,
        /// Everything, including `close` and `delete`; others get `Busy`.
        Exclusive,
    }

    /// When the daemon saves graphs.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum DaemonSave {
        OnRead,
        Interval,
        Manual,
    }

    /// Why a request waits.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum WaitReason {
        /// Behind a running or queued write.
        WriterQueue,
        /// Another tenant holds an exclusive lease.
        ExclusiveLease,
        /// A lease upgrade (or `close`) waits for running shared requests.
        LeaseUpgrade,
        /// The graph is being loaded.
        Loading,
        /// The graph is being closed and saved.
        Closing,
        /// The daemon is starting.
        DaemonStart,
        /// Another process holds the graph's file lock.
        FileLock,
        /// A reason this version does not know (a newer peer).
        #[serde(other)]
        Unknown,
    }

    /// Who a request waits for. Fields are absent when not applicable (a
    /// foreign process has only a `pid`).
    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct WaitHolder {
        /// Name the tenant registered with.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub tenant: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub public_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub kind: Option<TenantKind>,
        /// Id of the holder's running request.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
        pub request: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub pid: Option<u32>,
    }

    /// A control request of the daemon.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(tag = "control", rename_all = "snake_case")]
    #[serde(deny_unknown_fields)]
    pub enum Control {
        /// Register a tenant.
        Hello {
            name: String,
            kind: TenantKind,
            pid: u32,
            protocol: u32,
        },
        /// Take or upgrade a pinned lease; loads the graph.
        Lease {
            graph: String,
            mode: LeaseMode,
            /// Wait up to this long if another tenant holds the graph.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            wait_ms: Option<u64>,
            /// The lease ends after this long (capped without an event
            /// channel).
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            ttl_ms: Option<u64>,
        },
        /// Give up a lease.
        Release { graph: String },
        /// Preload a graph without a lease.
        Load { graph: String },
        /// Save, unload and drop the file lock under an exclusive lease.
        Close {
            graph: String,
            #[serde(default = "default_save")]
            save: bool,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            wait_ms: Option<u64>,
            /// Take over an exclusive lease that is past its idle time.
            #[serde(default)]
            force: bool,
        },
        // Empty struct variant: `deny_unknown_fields` is not enforced on unit
        // variants.
        Status {},
        /// End the caller's own tenant and its leases (a client that exits).
        End {},
        /// Stop the daemon; refused while others hold leases unless `force`.
        Shutdown {
            #[serde(default)]
            force: bool,
        },
        /// Change runtime settings; absent fields stay as they are.
        Configure {
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            graph_idle_ms: Option<u64>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            idle_exit_ms: Option<u64>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(optional))]
            save: Option<DaemonSave>,
            /// Period of `save: interval` (default 30 s, or the running
            /// one).
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            save_interval_ms: Option<u64>,
            /// Live tenants one token may have (at least 1).
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            max_tenants_per_token: Option<u32>,
        },
        /// Open a public listener.
        Listen {
            addr: String,
            /// Allowed CORS origins (default: no CORS).
            #[serde(default)]
            cors: Vec<String>,
        },
        Unlisten { addr: String },
        /// Create a per-client token for public listeners.
        TokenIssue {
            name: String,
            permissions: Vec<TokenPermission>,
            /// The token value to use; absent: the daemon generates one.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(as = "Option<String>", optional))]
            token: Option<Secret>,
        },
        TokenRevoke { name: String },
        TokenList {},
    }

    /// Identity of a running daemon.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct DaemonInfo {
        pub version: String,
        pub protocol: u32,
        pub pid: u32,
        /// Unix milliseconds.
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub started_at: u64,
        /// The daemon's executable was replaced or removed since it started
        /// (checked on every `hello`, `status` and `/v1/health`).
        #[serde(default)]
        pub binary_replaced: bool,
    }

    /// A token as shown by `token list` and `status`: never its value.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct TokenEntry {
        pub name: String,
        pub permissions: Vec<TokenPermission>,
    }

    /// A public listener.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct ListenerInfo {
        pub addr: String,
        #[serde(default)]
        pub cors: Vec<String>,
    }

    /// A registered tenant; never its secret.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct TenantInfo {
        pub public_id: String,
        pub name: String,
        pub kind: TenantKind,
        pub pid: u32,
        /// Whether the tenant's event channel is open.
        pub channel_open: bool,
        /// Time since its last request.
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub idle_ms: u64,
    }

    /// A tenant's lease on a graph.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct LeaseInfo {
        pub public_id: String,
        pub name: String,
        pub mode: LeaseMode,
        /// Taken by `lease` (not implicitly by a request).
        pub pinned: bool,
        /// Time since the holder's last request.
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub idle_ms: u64,
        /// Time until the lease expires; absent for a pinned lease without
        /// `ttl`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
        pub expires_in_ms: Option<u64>,
    }

    /// A request waiting in a graph's queue.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct QueueEntry {
        /// Writers ahead of it.
        pub position: usize,
        pub reason: WaitReason,
        /// The waiting tenant.
        pub waiter: WaitHolder,
        /// Estimated wait in milliseconds; absent when unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
        pub eta_ms: Option<u64>,
        /// Unix milliseconds.
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub since: u64,
    }

    /// One graph as shown by `status`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct GraphStatus {
        pub graph: String,
        pub loaded: bool,
        /// Size of the graph file (a memory estimate with `vertex_count`).
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub file_size: u64,
        /// Absent while the graph is not loaded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub vertex_count: Option<usize>,
        pub leases: Vec<LeaseInfo>,
        /// Time since the graph was last used.
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub idle_ms: u64,
        /// The write or exclusive request running now.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub running: Option<WaitHolder>,
        pub queue: Vec<QueueEntry>,
    }

    /// Runtime settings of the daemon.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct DaemonSettings {
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub graph_idle_ms: u64,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub idle_exit_ms: u64,
        pub save: DaemonSave,
        /// The period of `save: interval`; absent for the other policies.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
        pub save_interval_ms: Option<u64>,
        /// Live tenants one token may have; absent from daemons without a
        /// limit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
        pub max_tenants_per_token: Option<u32>,
    }

    /// Reply of `status`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct DaemonStatus {
        pub daemon: DaemonInfo,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub uptime_ms: u64,
        pub socket: String,
        pub settings: DaemonSettings,
        pub listeners: Vec<ListenerInfo>,
        pub tenants: Vec<TenantInfo>,
        pub tokens: Vec<TokenEntry>,
        pub graphs: Vec<GraphStatus>,
        /// The last exit (idle exit or `shutdown`) failed to save these
        /// graphs; they stay loaded and the daemon retries the exit later.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub exit_error: Option<ErrorResponse>,
    }

    /// Reply to a [`Control`].
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(tag = "reply", rename_all = "snake_case")]
    pub enum ControlReply {
        Hello {
            /// Credential of the tenant: only in `Authorization` headers.
            #[cfg_attr(feature = "ts-gen", ts(type = "string"))]
            tenant_secret: Secret,
            public_id: String,
            daemon: DaemonInfo,
        },
        Lease {
            graph: String,
            mode: LeaseMode,
            /// Granted until `release`, the end of the tenant or `ttl_ms`.
            pinned: bool,
            /// The granted time to live; absent for none.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            ttl_ms: Option<u64>,
            /// `ttl_ms` was shortened because the tenant has no open event
            /// channel.
            #[serde(default)]
            capped: bool,
        },
        Released { graph: String },
        Loaded { graph: String },
        Closed {
            graph: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(optional))]
            saved: Option<SaveReport>,
        },
        Status { status: DaemonStatus },
        /// The caller's tenant ended.
        Ended,
        ShuttingDown,
        Configured { settings: DaemonSettings },
        Listening { addr: String },
        Unlistened { addr: String },
        /// The token value is returned once; only its hash is kept.
        TokenIssued {
            name: String,
            #[cfg_attr(feature = "ts-gen", ts(type = "string"))]
            token: Secret,
        },
        TokenRevoked { name: String },
        Tokens { tokens: Vec<TokenEntry> },
        /// A reply this version does not know (a newer daemon).
        #[serde(other)]
        Unknown,
    }

    /// Success or failure of a control.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum ControlOutcome {
        Ok(ControlReply),
        Error(ErrorResponse),
    }

    /// A control with an optional client-chosen id, echoed in the response.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct ControlRequest {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
        pub id: Option<u64>,
        #[serde(flatten)]
        pub control: Control,
    }

    /// Reply to a [`ControlRequest`].
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct ControlResponse {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
        pub id: Option<u64>,
        #[serde(flatten)]
        pub outcome: ControlOutcome,
    }
}

fn default_save() -> bool {
    true
}

impl ControlRequest {
    pub fn new(control: Control) -> Self {
        Self { id: None, control }
    }
}

impl ControlResponse {
    pub fn into_result(self) -> Result<ControlReply, ErrorResponse> {
        match self.outcome {
            ControlOutcome::Ok(reply) => Ok(reply),
            ControlOutcome::Error(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{
        error::{
            ApiError,
            ErrorKind,
        },
        event::Event,
    };

    fn round_trip<T>(value: T)
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
    {
        let text = serde_json::to_string(&value).unwrap();
        let back: T = serde_json::from_str(&text).unwrap();
        assert_eq!(back, value, "{text}");
    }

    fn holder() -> WaitHolder {
        WaitHolder {
            tenant: Some("chat-2".into()),
            public_id: Some("a1b2".into()),
            kind: Some(TenantKind::McpHttp),
            request: Some(7),
            pid: Some(4711),
        }
    }

    fn daemon() -> DaemonInfo {
        DaemonInfo {
            version: "0.1.0".into(),
            protocol: PROTOCOL_VERSION,
            pid: 99,
            started_at: 1_800_000_000_000,
            binary_replaced: false,
        }
    }

    fn settings() -> DaemonSettings {
        DaemonSettings {
            graph_idle_ms: 600_000,
            idle_exit_ms: 900_000,
            save: DaemonSave::Interval,
            save_interval_ms: Some(30_000),
            max_tenants_per_token: Some(64),
        }
    }

    fn status() -> DaemonStatus {
        DaemonStatus {
            daemon: daemon(),
            uptime_ms: 5,
            socket: "/s/.daemon.sock".into(),
            settings: settings(),
            listeners: vec![ListenerInfo {
                addr: "127.0.0.1:7878".into(),
                cors: vec!["http://localhost:5173".into()],
            }],
            tenants: vec![TenantInfo {
                public_id: "a1b2".into(),
                name: "chat-2".into(),
                kind: TenantKind::Mcp,
                pid: 4711,
                channel_open: true,
                idle_ms: 12,
            }],
            tokens: vec![TokenEntry {
                name: "default".into(),
                permissions: vec![TokenPermission::Query, TokenPermission::Write],
            }],
            graphs: vec![
                GraphStatus {
                    graph: "test".into(),
                    loaded: true,
                    file_size: 19_000_000,
                    vertex_count: Some(1200),
                    leases: vec![LeaseInfo {
                        public_id: "a1b2".into(),
                        name: "chat-2".into(),
                        mode: LeaseMode::Shared,
                        pinned: true,
                        idle_ms: 3,
                        expires_in_ms: None,
                    }],
                    idle_ms: 3,
                    running: Some(holder()),
                    queue: vec![
                        QueueEntry {
                            position: 1,
                            reason: WaitReason::WriterQueue,
                            waiter: holder(),
                            eta_ms: Some(70_000),
                            since: 1,
                        },
                        QueueEntry {
                            position: 2,
                            reason: WaitReason::WriterQueue,
                            waiter: WaitHolder::default(),
                            eta_ms: None,
                            since: 2,
                        },
                    ],
                },
                GraphStatus {
                    graph: "cold".into(),
                    loaded: false,
                    file_size: 10,
                    vertex_count: None,
                    leases: vec![],
                    idle_ms: 0,
                    running: None,
                    queue: vec![],
                },
            ],
            exit_error: None,
        }
    }

    fn controls() -> Vec<Control> {
        vec![
            Control::Hello {
                name: "chat".into(),
                kind: TenantKind::McpHttp,
                pid: 1,
                protocol: PROTOCOL_VERSION,
            },
            Control::Lease {
                graph: "g".into(),
                mode: LeaseMode::Exclusive,
                wait_ms: Some(500),
                ttl_ms: Some(60_000),
            },
            Control::Lease {
                graph: "g".into(),
                mode: LeaseMode::Shared,
                wait_ms: None,
                ttl_ms: None,
            },
            Control::Release { graph: "g".into() },
            Control::Load { graph: "g".into() },
            Control::Close {
                graph: "g".into(),
                save: false,
                wait_ms: Some(1),
                force: true,
            },
            Control::Status {},
            Control::Shutdown { force: true },
            Control::Configure {
                graph_idle_ms: Some(1),
                idle_exit_ms: Some(2),
                save: Some(DaemonSave::Interval),
                save_interval_ms: Some(5_000),
                max_tenants_per_token: Some(8),
            },
            Control::Configure {
                graph_idle_ms: None,
                idle_exit_ms: None,
                save: None,
                save_interval_ms: None,
                max_tenants_per_token: None,
            },
            Control::Listen {
                addr: "127.0.0.1:0".into(),
                cors: vec!["http://localhost".into()],
            },
            Control::Unlisten {
                addr: "127.0.0.1:0".into(),
            },
            Control::TokenIssue {
                name: "viewer".into(),
                permissions: vec![
                    TokenPermission::Query,
                    TokenPermission::Write,
                    TokenPermission::Delete,
                ],
                token: None,
            },
            Control::TokenIssue {
                name: "default".into(),
                permissions: vec![TokenPermission::Query],
                token: Some(Secret::new("t0ken-in")),
            },
            Control::TokenRevoke {
                name: "viewer".into(),
            },
            Control::TokenList {},
        ]
    }

    fn replies() -> Vec<ControlReply> {
        vec![
            ControlReply::Hello {
                tenant_secret: Secret::new("s3cret"),
                public_id: "a1b2".into(),
                daemon: daemon(),
            },
            ControlReply::Lease {
                graph: "g".into(),
                mode: LeaseMode::Shared,
                pinned: true,
                ttl_ms: Some(600_000),
                capped: true,
            },
            ControlReply::Released { graph: "g".into() },
            ControlReply::Loaded { graph: "g".into() },
            ControlReply::Closed {
                graph: "g".into(),
                saved: None,
            },
            ControlReply::Status { status: status() },
            ControlReply::ShuttingDown,
            ControlReply::Configured {
                settings: settings(),
            },
            ControlReply::Listening {
                addr: "127.0.0.1:1".into(),
            },
            ControlReply::Unlistened {
                addr: "127.0.0.1:1".into(),
            },
            ControlReply::TokenIssued {
                name: "viewer".into(),
                token: Secret::new("t0ken"),
            },
            ControlReply::TokenRevoked {
                name: "viewer".into(),
            },
            ControlReply::Tokens {
                tokens: vec![TokenEntry {
                    name: "viewer".into(),
                    permissions: vec![TokenPermission::Delete],
                }],
            },
            ControlReply::Unknown,
        ]
    }

    fn events() -> Vec<Event> {
        vec![
            Event::Wait {
                request_id: Some(3),
                graph: "g".into(),
                reason: WaitReason::LeaseUpgrade,
                holder: Some(holder()),
                position: 2,
                eta_ms: Some(1500),
                since: 9,
            },
            Event::Wait {
                request_id: None,
                graph: "g".into(),
                reason: WaitReason::FileLock,
                holder: None,
                position: 0,
                eta_ms: None,
                since: 9,
            },
            Event::WaitEnd {
                request_id: Some(3),
                graph: "g".into(),
            },
            Event::GraphBusy {
                graph: "g".into(),
                holder: holder(),
                eta_ms: None,
            },
            Event::GraphBusy {
                graph: "g".into(),
                holder: holder(),
                eta_ms: Some(10),
            },
            Event::Unknown,
        ]
    }

    #[test]
    fn controls_round_trip() {
        for control in controls() {
            round_trip(control.clone());
            round_trip(ControlRequest {
                id: Some(1),
                control,
            });
        }
    }

    #[test]
    fn replies_round_trip() {
        for reply in replies() {
            round_trip(reply.clone());
            round_trip(ControlResponse {
                id: Some(1),
                outcome: ControlOutcome::Ok(reply),
            });
        }
        round_trip(ControlResponse {
            id: None,
            outcome: ControlOutcome::Error(ErrorResponse::from(&ApiError::UnknownTenant)),
        });
    }

    #[test]
    fn events_round_trip() {
        for event in events() {
            round_trip(event);
        }
    }

    #[test]
    fn wire_shapes() {
        let request: ControlRequest = serde_json::from_value(json!({
            "id": 1, "control": "lease", "graph": "g", "mode": "exclusive"
        }))
        .unwrap();
        assert_eq!(
            request,
            ControlRequest {
                id: Some(1),
                control: Control::Lease {
                    graph: "g".into(),
                    mode: LeaseMode::Exclusive,
                    wait_ms: None,
                    ttl_ms: None,
                },
            }
        );
        // `save` defaults to true, `force` to false.
        let close: Control =
            serde_json::from_value(json!({"control": "close", "graph": "g"})).unwrap();
        assert_eq!(
            close,
            Control::Close {
                graph: "g".into(),
                save: true,
                wait_ms: None,
                force: false,
            }
        );
        assert_eq!(
            serde_json::to_value(TenantKind::McpHttp).unwrap(),
            json!("mcp-http")
        );
        assert_eq!(
            serde_json::to_value(Event::Wait {
                request_id: None,
                graph: "g".into(),
                reason: WaitReason::WriterQueue,
                holder: None,
                position: 1,
                eta_ms: None,
                since: 5,
            })
            .unwrap(),
            json!({"event": "wait", "graph": "g", "reason": "writer_queue",
                   "position": 1, "since": 5}),
            "an unknown estimate is absent, not null"
        );
    }

    #[test]
    fn control_requests_reject_unknown_fields() {
        for value in [
            json!({"control": "release", "graph": "g", "future": 1}),
            json!({"id": 2, "control": "status", "future": true}),
        ] {
            assert!(serde_json::from_value::<ControlRequest>(value.clone()).is_err(), "{value}");
        }
        assert!(
            serde_json::from_value::<Control>(
                json!({"control": "release", "graph": "g", "future": 1})
            )
            .is_err()
        );
        let ok: ControlRequest =
            serde_json::from_value(json!({"id": 2, "control": "status"})).unwrap();
        assert_eq!(ok.control, Control::Status {});
    }

    #[test]
    fn secrets_are_hidden_from_debug() {
        let hello = ControlReply::Hello {
            tenant_secret: Secret::new("s3cret-value"),
            public_id: "a1b2".into(),
            daemon: daemon(),
        };
        let issued = ControlReply::TokenIssued {
            name: "n".into(),
            token: Secret::new("t0ken-value"),
        };
        let issue = Control::TokenIssue {
            name: "n".into(),
            permissions: vec![],
            token: Some(Secret::new("u5er-value")),
        };
        for text in [
            format!("{hello:?}"),
            format!("{:?}", ControlResponse { id: None, outcome: ControlOutcome::Ok(hello.clone()) }),
            format!("{issued:?}"),
            format!("{:?}", ControlResponse { id: None, outcome: ControlOutcome::Ok(issued) }),
            format!("{issue:?}"),
            format!("{:?}", ControlRequest { id: None, control: issue.clone() }),
        ] {
            assert!(text.contains("***"), "{text}");
            for secret in ["s3cret-value", "t0ken-value", "u5er-value"] {
                assert!(!text.contains(secret), "{text}");
            }
        }
        assert_eq!(
            serde_json::to_value(&hello).unwrap()["tenant_secret"],
            json!("s3cret-value")
        );
    }

    /// A daemon from before the tenant limit sends settings without it.
    #[test]
    fn settings_without_a_tenant_limit_are_read() {
        let mut value = serde_json::to_value(ControlReply::Status { status: status() }).unwrap();
        value["status"]["settings"].as_object_mut().unwrap().remove("max_tenants_per_token");
        let reply: ControlReply = serde_json::from_value(value).unwrap();
        let ControlReply::Status { status } = reply else { panic!("{reply:?}") };
        assert_eq!(status.settings.max_tenants_per_token, None);
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let reply: ControlReply = serde_json::from_value(json!({
            "reply": "released", "graph": "g", "future": 1
        }))
        .unwrap();
        assert_eq!(reply, ControlReply::Released { graph: "g".into() });
        let event: Event = serde_json::from_value(json!({
            "event": "wait_end", "graph": "g", "request_id": 1, "future": []
        }))
        .unwrap();
        assert_eq!(
            event,
            Event::WaitEnd {
                request_id: Some(1),
                graph: "g".into()
            }
        );
        let error: ErrorResponse = serde_json::from_value(json!({
            "kind": "io", "message": "m", "future": 1
        }))
        .unwrap();
        assert_eq!(error.kind, ErrorKind::Io);
        assert!(error.hints.is_empty() && error.eta_ms.is_none());
    }

    #[test]
    fn unknown_variants_become_unknown() {
        let event: Event = serde_json::from_value(json!({
            "event": "from_the_future", "graph": "g", "n": 1
        }))
        .unwrap();
        assert_eq!(event, Event::Unknown);
        let reply: ControlReply = serde_json::from_value(json!({
            "reply": "from_the_future", "n": 1
        }))
        .unwrap();
        assert_eq!(reply, ControlReply::Unknown);
        let error: ErrorResponse = serde_json::from_value(json!({
            "kind": "from_the_future", "message": "m", "hints": ["h"]
        }))
        .unwrap();
        assert_eq!(error.kind, ErrorKind::Unknown);
        assert_eq!(error.hints, ["h"]);
        let wait: Event = serde_json::from_value(json!({
            "event": "wait", "graph": "g", "reason": "from_the_future",
            "position": 0, "since": 1
        }))
        .unwrap();
        assert!(matches!(
            wait,
            Event::Wait {
                reason: WaitReason::Unknown,
                ..
            }
        ));
        let holder: WaitHolder =
            serde_json::from_value(json!({"kind": "from_the_future"})).unwrap();
        assert_eq!(holder.kind, Some(TenantKind::Unknown));
    }

    #[test]
    fn old_error_responses_still_parse() {
        let old = json!({"kind": "locked", "message": "m", "hint": "h"});
        let error: ErrorResponse = serde_json::from_value(old).unwrap();
        assert_eq!(error.kind, ErrorKind::Locked);
        assert_eq!(error.hint.as_deref(), Some("h"));
        assert!(error.hints.is_empty() && error.holder.is_none());
        // Existing errors serialize exactly as before.
        let value = serde_json::to_value(ErrorResponse::from(&ApiError::Busy {
            graph: "g".into(),
            holder: None,
            eta_ms: None,
            reason: None,
        }))
        .unwrap();
        assert_eq!(
            value,
            json!({"kind": "locked",
                   "message": "graph 'g' is in use by another command; retry when it finishes"})
        );
    }

    #[test]
    fn daemon_errors_carry_hints_and_estimates() {
        let unavailable = ErrorResponse::from(&ApiError::DaemonUnavailable {
            store: "/s".into(),
            reason: "connection refused".into(),
            hints: vec!["use --daemon off".into(), "see .daemon.log".into()],
        });
        assert_eq!(unavailable.kind, ErrorKind::DaemonUnavailable);
        assert_eq!(unavailable.hint.as_deref(), Some("use --daemon off"));
        assert_eq!(unavailable.hints.len(), 2);
        assert!(unavailable.to_string().ends_with("hint: see .daemon.log"));
        round_trip(unavailable);

        let incompatible = ErrorResponse::from(&ApiError::DaemonIncompatible {
            daemon: "0.4.0 (protocol 1)".into(),
            client: "0.5.0 (protocol 2)".into(),
            hints: vec!["context-cli daemon stop --force".into()],
        });
        assert_eq!(incompatible.kind, ErrorKind::DaemonIncompatible);
        round_trip(incompatible);

        let tenant = ErrorResponse::from(&ApiError::UnknownTenant);
        assert_eq!(tenant.kind, ErrorKind::UnknownTenant);
        assert_eq!(tenant.hints.len(), 1);
        round_trip(tenant);

        let busy = ErrorResponse::from(&ApiError::Busy {
            graph: "g".into(),
            holder: Some(holder()),
            eta_ms: Some(4000),
            reason: None,
        });
        assert_eq!(busy.kind, ErrorKind::Locked);
        assert_eq!(busy.eta_ms, Some(4000));
        assert_eq!(busy.holder, Some(holder()));
        round_trip(busy);

        let locked = ErrorResponse::from(&ApiError::Locked {
            graph: "g".into(),
            pid: Some(47102),
            eta_ms: None,
        });
        assert_eq!(locked.holder.and_then(|h| h.pid), Some(47102));
        assert_eq!(locked.eta_ms, None);

        let closed = ErrorResponse::from(&ApiError::Closed {
            graph: "g".into(),
            eta_ms: Some(10),
        });
        assert_eq!(closed.kind, ErrorKind::Closed);
        assert_eq!(closed.eta_ms, Some(10));
        round_trip(closed);
    }
}
