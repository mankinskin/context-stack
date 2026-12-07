//! The text of `wait` events, shared by the CLI and the MCP server.

use std::time::Duration;

use crate::{
    control::{
        TenantKind,
        WaitHolder,
        WaitReason,
    },
    event::Event,
    util::time::approx,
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

/// The wait line of a `wait` event (§5.8 of the daemon plan): `waiting for
/// test: write by mcp:chat-2 (~1m 10s left), 1 ahead`; without an estimate
/// the time is omitted (`waiting for test: write by mcp:chat-2, 1 ahead`).
pub fn wait_text(event: &Event) -> Option<String> {
    let Event::Wait {
        graph,
        reason,
        holder,
        position,
        eta_ms,
        ..
    } = event
    else {
        return None;
    };
    let eta = eta_ms
        .map(|ms| format!(" ({} left)", approx(Duration::from_millis(ms))))
        .unwrap_or_default();
    let by = |prefix: &str| {
        holder
            .as_ref()
            .map(|holder| format!(" {prefix} {}", holder_text(holder)))
            .unwrap_or_default()
    };
    let what = match reason {
        WaitReason::DaemonStart => return Some(format!("waiting for the daemon to start{eta}")),
        WaitReason::WriterQueue => format!("write{}", by("by")),
        WaitReason::ExclusiveLease => format!("exclusive lease{}", by("of")),
        WaitReason::LeaseUpgrade => "running requests".into(),
        WaitReason::Loading => "loading".into(),
        WaitReason::Closing => "closing".into(),
        WaitReason::FileLock => format!("file lock{}", by("held by")),
        WaitReason::Unknown => "busy".into(),
    };
    let ahead = if *position > 0 {
        format!(", {position} ahead")
    } else {
        String::new()
    };
    Some(format!("waiting for {graph}: {what}{eta}{ahead}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(
        reason: WaitReason,
        holder: Option<WaitHolder>,
        position: usize,
        eta_ms: Option<u64>,
    ) -> Event {
        Event::Wait {
            request_id: Some(1),
            graph: "test".into(),
            reason,
            holder,
            position,
            eta_ms,
            since: 0,
        }
    }

    #[test]
    fn wait_lines_with_and_without_estimates() {
        let chat = WaitHolder {
            tenant: Some("chat-2".into()),
            kind: Some(TenantKind::Mcp),
            ..WaitHolder::default()
        };
        let text = |event: Event| wait_text(&event).unwrap();
        assert_eq!(
            text(wait(WaitReason::WriterQueue, Some(chat.clone()), 1, Some(70_000))),
            "waiting for test: write by mcp:chat-2 (~1m 10s left), 1 ahead"
        );
        assert_eq!(
            text(wait(WaitReason::WriterQueue, Some(chat), 1, None)),
            "waiting for test: write by mcp:chat-2, 1 ahead"
        );
        let pid = WaitHolder {
            pid: Some(4711),
            ..WaitHolder::default()
        };
        assert_eq!(
            text(wait(WaitReason::FileLock, Some(pid), 0, None)),
            "waiting for test: file lock held by pid 4711"
        );
        assert_eq!(
            text(wait(WaitReason::DaemonStart, None, 0, Some(9_000))),
            "waiting for the daemon to start (~9s left)"
        );
        assert_eq!(wait_text(&Event::WaitEnd { request_id: None, graph: "test".into() }), None);
    }

    #[test]
    fn holders_without_a_name() {
        assert_eq!(holder_text(&WaitHolder::default()), "an anonymous client");
    }
}
