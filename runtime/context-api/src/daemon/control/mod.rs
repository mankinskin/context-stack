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

mod lease;
mod status;
mod tenant;
mod token;
#[cfg(test)]
mod tests;

pub use self::{
    lease::{
        LeaseInfo,
        LeaseMode,
        QueueEntry,
        WaitHolder,
        WaitReason,
    },
    status::{
        DaemonInfo,
        DaemonSave,
        DaemonSettings,
        DaemonStatus,
        GraphStatus,
    },
    tenant::{
        TenantInfo,
        TenantKind,
    },
    token::{
        ListenerInfo,
        TokenEntry,
        TokenPermission,
    },
};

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
