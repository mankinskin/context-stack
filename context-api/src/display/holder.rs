//! Who a request waits for.

use crate::control::{
    TenantKind,
    WaitHolder,
};

/// Who a request waits for: `mcp:chat-2`, `pid 4711`, or `an anonymous
/// client`.
pub fn holder_text(holder: &WaitHolder) -> String {
    let kind = |kind: Option<TenantKind>| match kind {
        Some(TenantKind::Mcp) => "mcp",
        Some(TenantKind::McpHttp) => "mcp-http",
        Some(TenantKind::Cli) => "cli",
        Some(TenantKind::Shell) => "shell",
        Some(TenantKind::Viewer) => "viewer",
        Some(TenantKind::Unknown) | None => "client",
    };
    match (&holder.tenant, holder.pid) {
        (Some(name), _) => format!("{}:{name}", kind(holder.kind)),
        (None, Some(pid)) => format!("pid {pid}"),
        (None, None) => "an anonymous client".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holders_without_a_name() {
        assert_eq!(holder_text(&WaitHolder::default()), "an anonymous client");
    }
}
