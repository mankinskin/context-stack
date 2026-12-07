//! Tenants: the registered clients of a daemon.

use serde::{
    Deserialize,
    Serialize,
};

use crate::ts_export;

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
}
