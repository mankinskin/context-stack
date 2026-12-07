//! Identity, settings and status of a daemon.

use serde::{
    Deserialize,
    Serialize,
};

use super::{
    LeaseInfo,
    ListenerInfo,
    QueueEntry,
    TenantInfo,
    TokenEntry,
    WaitHolder,
};
use crate::{
    error::ErrorResponse,
    ts_export,
};

ts_export! {
    /// When the daemon saves graphs.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum DaemonSave {
        OnRead,
        Interval,
        Manual,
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
}
