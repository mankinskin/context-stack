mod estimate;
mod tracker;

use std::time::{
    Duration,
    Instant,
};

use super::*;
use crate::event::{
    Event,
    ReadPhase,
};

fn progress(
    input: usize,
    chars: usize,
    total: usize,
    request_chars: usize,
    request_total: usize,
    inputs: usize,
) -> Event {
    Event::ReadProgress {
        graph: "g".into(),
        request: None,
        input,
        chars,
        total,
        phase: Some(ReadPhase::Reading),
        label: Some(format!("in{input}")),
        inputs: Some(inputs),
        request_chars: Some(request_chars),
        request_total: Some(request_total),
    }
}

fn old(
    input: usize,
    chars: usize,
    total: usize,
) -> Event {
    Event::ReadProgress {
        graph: "g".into(),
        request: None,
        input,
        chars,
        total,
        phase: None,
        label: None,
        inputs: None,
        request_chars: None,
        request_total: None,
    }
}

fn saving(
    request_total: usize,
    inputs: usize,
) -> Event {
    Event::ReadProgress {
        graph: "g".into(),
        request: None,
        input: inputs - 1,
        chars: 0,
        total: 0,
        phase: Some(ReadPhase::Saving),
        label: None,
        inputs: Some(inputs),
        request_chars: Some(request_total),
        request_total: Some(request_total),
    }
}

fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}

#[test]
fn request_ids_never_repeat() {
    let ids: std::collections::HashSet<_> = (0..1000).map(|_| unique_request_id()).collect();
    assert_eq!(ids.len(), 1000);
    assert!(ids.iter().all(|id| id >> 32 == u64::from(std::process::id())));
}
