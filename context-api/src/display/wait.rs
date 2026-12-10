//! The text of `wait` events, shared by the CLI and the MCP server.

use std::time::Duration;

use crate::{
    control::{
        WaitHolder,
        WaitReason,
    },
    display::{
        holder::holder_text,
        time::duration_text,
    },
    event::Event,
};

/// The wait line of a `wait` event (§5.8 of the daemon plan): `waiting for
/// test: write by mcp:chat-2 (1m 10s left), 1 ahead`; without an estimate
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
        .map(|ms| format!(" ({} left)", duration_text(Duration::from_millis(ms))))
        .unwrap_or_default();
    let what = match reason {
        WaitReason::DaemonStart => return Some(format!("waiting for the daemon to start{eta}")),
        _ => reason_text(*reason, holder.as_ref()),
    };
    let ahead = if *position > 0 {
        format!(", {position} ahead")
    } else {
        String::new()
    };
    Some(format!("waiting for {graph}: {what}{eta}{ahead}"))
}

/// What a request is held up by: `write by mcp:chat-2`, `loading`.
pub(crate) fn reason_text(
    reason: WaitReason,
    holder: Option<&WaitHolder>,
) -> String {
    let by = |prefix: &str| {
        holder
            .map(|holder| format!(" {prefix} {}", holder_text(holder)))
            .unwrap_or_default()
    };
    match reason {
        WaitReason::WriterQueue => format!("write{}", by("by")),
        WaitReason::ExclusiveLease => format!("exclusive lease{}", by("of")),
        WaitReason::LeaseUpgrade => "running requests".into(),
        WaitReason::Loading => "loading".into(),
        WaitReason::Closing => "closing".into(),
        WaitReason::FileLock => format!("file lock{}", by("held by")),
        WaitReason::DaemonStart | WaitReason::Unknown => "busy".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{
        TenantKind,
        WaitHolder,
    };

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
            "waiting for test: write by mcp:chat-2 (1m 10s left), 1 ahead"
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
            "waiting for the daemon to start (9s left)"
        );
        assert_eq!(wait_text(&Event::WaitEnd { request_id: None, graph: "test".into() }), None);
    }
}
