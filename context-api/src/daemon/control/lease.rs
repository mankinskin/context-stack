//! Leases on graphs and the waits behind them.

use serde::{
    Deserialize,
    Serialize,
};

use super::TenantKind;
use crate::ts_export;

ts_export! {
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
}
