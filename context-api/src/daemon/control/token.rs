//! Client tokens and public listeners.

use serde::{
    Deserialize,
    Serialize,
};

use crate::ts_export;

ts_export! {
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
}
