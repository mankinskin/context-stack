//! The names of the tenants of MCP sessions.

use std::sync::Arc;

/// Name of a session without a token whose client has no name yet.
const UNNAMED: &str = "unnamed";

/// The name of a session's tenant: `<token name>:<client>`, `<client>`
/// without a token, and before (or without) a client name the token's name
/// or [`UNNAMED`]. The kind is not part of the name: holder texts and
/// `daemon status` prefix it (`mcp-http:laptop:Visual Studio Code`).
pub(super) fn tenant_name(
    grant: Option<&Arc<crate::tokens::Grant>>,
    client: Option<&str>,
) -> String {
    match (grant, client) {
        (Some(grant), Some(client)) => format!("{}:{client}", grant.name),
        (Some(grant), None) => grant.name.clone(),
        (None, Some(client)) => client.to_string(),
        (None, None) => UNNAMED.to_string(),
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
