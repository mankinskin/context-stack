//! The names of the tenants of MCP sessions.

use std::sync::Arc;

/// The base name of a session's tenant: `mcp-http`, plus `:<token name>`
/// for a session of a token.
pub(super) fn tenant_name(grant: Option<&Arc<crate::tokens::Grant>>) -> String {
    match grant {
        Some(grant) => format!("mcp-http:{}", grant.name),
        None => "mcp-http".to_string(),
    }
}

/// Longest client name in a session's tenant name (characters).
const MAX_CLIENT_NAME: usize = 64;

/// The client's name as printable ASCII of at most [`MAX_CLIENT_NAME`]
/// characters: control and non-ASCII characters are dropped. The token name
/// before it is never cut, so tokens stay distinguishable.
pub(super) fn clean_client_name(name: &str) -> String {
    let printable: String = name.chars().filter(|c| c.is_ascii() && !c.is_ascii_control()).collect();
    printable.trim().chars().take(MAX_CLIENT_NAME).collect::<String>().trim_end().to_string()
}
