//! The client's view of a request's progress.

use std::time::{
    Duration,
    Instant,
};

use crate::event::{
    Amount,
    Blocked,
    Event,
    ItemProgress,
    ProgressPhase,
};

/// The last `progress` event of a request and when it was received. The
/// daemon computes elapsed time, remaining time and amounts; a client only
/// counts the time since the event down and up with its own clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressView {
    pub request_id: Option<u64>,
    pub graph: String,
    pub phase: ProgressPhase,
    pub amount: Option<Amount>,
    pub item: Option<ItemProgress>,
    pub blocked: Option<Blocked>,
    elapsed: Duration,
    remaining: Duration,
    received: Instant,
}

impl ProgressView {
    /// The view of a `progress` event received at `received`; `None` for any
    /// other event.
    pub fn new(
        event: &Event,
        received: Instant,
    ) -> Option<Self> {
        let Event::Progress {
            request_id,
            graph,
            phase,
            elapsed_ms,
            remaining_ms,
            amount,
            item,
            blocked,
        } = event
        else {
            return None;
        };
        Some(Self {
            request_id: *request_id,
            graph: graph.clone(),
            phase: *phase,
            amount: amount.clone(),
            item: item.clone(),
            blocked: blocked.clone(),
            elapsed: Duration::from_millis(*elapsed_ms),
            remaining: Duration::from_millis(*remaining_ms),
            received,
        })
    }

    /// Time since the daemon received the request.
    pub fn elapsed(
        &self,
        now: Instant,
    ) -> Duration {
        self.elapsed + self.since(now)
    }

    /// Time left for the whole request, blocked time included; not below 0.
    pub fn remaining(
        &self,
        now: Instant,
    ) -> Duration {
        self.remaining.saturating_sub(self.since(now))
    }

    /// The view `at` `now`: the same state with the time counted from the
    /// event's receive time.
    pub fn at(
        &self,
        now: Instant,
    ) -> Self {
        Self {
            elapsed: self.elapsed(now),
            remaining: self.remaining(now),
            received: now,
            ..self.clone()
        }
    }

    fn since(
        &self,
        now: Instant,
    ) -> Duration {
        now.saturating_duration_since(self.received)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(
        elapsed_ms: u64,
        remaining_ms: u64,
    ) -> Event {
        Event::Progress {
            request_id: Some(1),
            graph: "g".into(),
            phase: ProgressPhase::Running,
            elapsed_ms,
            remaining_ms,
            amount: None,
            item: None,
            blocked: None,
        }
    }

    #[test]
    fn time_is_counted_from_the_receive_time() {
        let start = Instant::now();
        let view = ProgressView::new(&event(2_000, 10_000), start).unwrap();
        let later = start + Duration::from_secs(3);
        assert_eq!(view.elapsed(later), Duration::from_secs(5));
        assert_eq!(view.remaining(later), Duration::from_secs(7));
        assert_eq!(view.remaining(start + Duration::from_secs(60)), Duration::ZERO);
        assert_eq!(view.at(later).remaining(later), Duration::from_secs(7));
        assert_eq!(view.at(later).remaining(later + Duration::from_secs(1)), Duration::from_secs(6));
    }

    #[test]
    fn only_progress_events_have_a_view() {
        assert!(ProgressView::new(&Event::Lagged { skipped: 1 }, Instant::now()).is_none());
    }
}
