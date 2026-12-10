//! The text of `progress` events, shared by the CLI and the MCP server.

use std::time::{
    Duration,
    Instant,
};

use crate::{
    control::{
        WaitHolder,
        WaitReason,
    },
    display::{
        amount::amount_text,
        holder::holder_text,
        time::duration_text,
    },
    event::ProgressPhase,
    progress::ProgressView,
};

/// The line of a request's progress at `now`, with the times counted down
/// from the event's receive time:
///
/// - `loading graph test · 24.0 MB · 1s left`
/// - `reading 2/5 chapter-02.txt · 3.1M of 12.0M chars · 1m 04s left`
/// - `blocked on test: write by mcp-http:laptop · 1 ahead · 41s left`
///
/// The time left is omitted below a tenth of a second.
pub fn progress_text(
    view: &ProgressView,
    now: Instant,
) -> String {
    let mut parts = vec![head(view)];
    if let Some(blocked) = &view.blocked
        && blocked.position > 0
    {
        parts.push(format!("{} ahead", blocked.position));
    }
    if let Some(amount) = &view.amount {
        parts.push(amount_text(amount));
    }
    let remaining = view.remaining(now);
    if remaining >= Duration::from_millis(100) {
        parts.push(format!("{} left", duration_text(remaining)));
    }
    parts.join(" · ")
}

fn reason_text(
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
        WaitReason::Unknown => "busy".into(),
    }
}

fn head(view: &ProgressView) -> String {
    let graph = &view.graph;
    match view.phase {
        ProgressPhase::Starting => "starting the daemon".into(),
        ProgressPhase::Blocked => {
            let what = view
                .blocked
                .as_ref()
                .map(|blocked| reason_text(blocked.reason, blocked.holder.as_ref()))
                .unwrap_or_else(|| "busy".into());
            format!("blocked on {graph}: {what}")
        },
        ProgressPhase::Loading => format!("loading graph {graph}"),
        ProgressPhase::Reading => match &view.item {
            Some(item) if item.count > 1 => format!("reading {}/{} {}", item.index + 1, item.count, item.label),
            Some(item) => format!("reading {}", item.label),
            None => format!("reading {graph}"),
        },
        ProgressPhase::Running => format!("running on {graph}"),
        ProgressPhase::Saving => format!("saving graph {graph}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        control::{
            TenantKind,
            WaitHolder,
            WaitReason,
        },
        event::{
            Amount,
            Blocked,
            Event,
            ItemProgress,
            ProgressUnit,
        },
    };

    fn view(
        phase: ProgressPhase,
        remaining_ms: u64,
        amount: Option<Amount>,
        item: Option<ItemProgress>,
        blocked: Option<Blocked>,
    ) -> (ProgressView, Instant) {
        let now = Instant::now();
        let event = Event::Progress {
            request_id: None,
            graph: "test".into(),
            phase,
            elapsed_ms: 0,
            remaining_ms,
            amount,
            item,
            blocked,
        };
        (ProgressView::new(&event, now).unwrap(), now)
    }

    #[test]
    fn lines_of_every_phase_count_down() {
        let (loading, now) = view(
            ProgressPhase::Loading,
            1_000,
            Some(Amount { done: 18_200_000, total: 24_000_000, unit: ProgressUnit::Bytes }),
            None,
            None,
        );
        assert_eq!(progress_text(&loading, now), "loading graph test · 18.2 of 24.0 MB · 1s left");
        assert_eq!(progress_text(&loading, now + Duration::from_secs(1)), "loading graph test · 18.2 of 24.0 MB");

        let item = ItemProgress { index: 1, count: 5, label: "chapter-02.txt".into() };
        let (reading, now) = view(
            ProgressPhase::Reading,
            64_000,
            Some(Amount { done: 3_100_000, total: 12_000_000, unit: ProgressUnit::Chars }),
            Some(item),
            None,
        );
        assert_eq!(
            progress_text(&reading, now + Duration::from_secs(4)),
            "reading 2/5 chapter-02.txt · 3.1M of 12.0M chars · 1m 00s left"
        );

        let holder = WaitHolder {
            tenant: Some("laptop".into()),
            kind: Some(TenantKind::McpHttp),
            ..WaitHolder::default()
        };
        let blocked = Blocked { reason: WaitReason::WriterQueue, holder: Some(holder), position: 1 };
        let (blocked, now) = view(ProgressPhase::Blocked, 41_000, None, None, Some(blocked));
        assert_eq!(
            progress_text(&blocked, now),
            "blocked on test: write by mcp-http:laptop · 1 ahead · 41s left"
        );
        let (starting, now) = view(ProgressPhase::Starting, 9_000, None, None, None);
        assert_eq!(progress_text(&starting, now), "starting the daemon · 9s left");
    }
}
