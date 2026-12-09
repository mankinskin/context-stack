use std::time::{Duration, Instant};

use super::super::{
    Kind,
    Models,
    Work,
    WorkContext,
};
use super::{
    signal,
    train,
};
use crate::{
    host::work_tracker::WorkTracker,
    ops::read::ReadSignal,
};
use context_api::{
    command::Command,
    types::{
        Input,
        SavePolicy,
    },
};

#[test]
fn live_estimate_keeps_future_sources_and_corrects_changed_file_sizes() {
    let command = Command::Read {
        graph: "g".into(),
        inputs: vec![
            Input::Text {
                text: "a".repeat(10_000),
                label: None,
            },
            Input::File { path: "f".into() },
            Input::Text {
                text: "b".repeat(10_000),
                label: None,
            },
        ],
        split: Default::default(),
        create: false,
        save: SavePolicy::Defer,
        steps: false,
    };
    let work = Work::for_command_with_context(
        &command,
        WorkContext {
            graph_loaded: true,
            file_input_sizes: vec![10_000],
            ..WorkContext::default()
        },
    );
    let mut models = Models::default();
    train(&mut models, Kind::Resolve, 10_000.0, 10.0);
    train(&mut models, Kind::Resolve, 20_000.0, 20.0);
    let start = Instant::now();
    let mut tracker = WorkTracker::new(work, start, models);
    signal(&mut tracker, &ReadSignal::Resolving, start);
    let initial = tracker.remaining(start);
    assert_eq!(tracker.remaining(start + Duration::from_secs(50)), initial);

    signal(
        &mut tracker,
        &ReadSignal::ResolutionProgress {
            input: 0,
            completed: 0,
            size: 10_000,
            copied: 0,
        },
        start,
    );
    assert_eq!(tracker.remaining(start), initial);
    signal(
        &mut tracker,
        &ReadSignal::ResolutionProgress {
            input: 0,
            completed: 0,
            size: 10_000,
            copied: 6_000,
        },
        start + Duration::from_secs(1),
    );
    let after_partial = tracker.remaining(start + Duration::from_secs(1));
    assert!(after_partial < initial);
    // The file grew after admission; its not-yet-processed bytes and the
    // trailing text remain work rather than being credited as completed.
    signal(
        &mut tracker,
        &ReadSignal::ResolutionProgress {
            input: 1,
            completed: 10_000,
            size: 10_000,
            copied: 0,
        },
        start + Duration::from_secs(2),
    );
    let stale_file = tracker.remaining(start + Duration::from_secs(2));
    signal(
        &mut tracker,
        &ReadSignal::ResolutionProgress {
            input: 1,
            completed: 10_000,
            size: 30_000,
            copied: 0,
        },
        start + Duration::from_secs(2),
    );
    let before_file = tracker.remaining(start + Duration::from_secs(2));
    assert!(before_file > stale_file);
    signal(
        &mut tracker,
        &ReadSignal::ResolutionProgress {
            input: 1,
            completed: 10_000,
            size: 30_000,
            copied: 15_000,
        },
        start + Duration::from_secs(3),
    );
    let during_file = tracker.remaining(start + Duration::from_secs(3));
    assert!(during_file < before_file);
    assert!(during_file > Duration::from_secs(3));
    signal(
        &mut tracker,
        &ReadSignal::ResolutionProgress {
            input: 2,
            completed: 40_000,
            size: 10_000,
            copied: 0,
        },
        start + Duration::from_secs(4),
    );
    let before_tail = tracker.remaining(start + Duration::from_secs(4));
    signal(
        &mut tracker,
        &ReadSignal::ResolutionProgress {
            input: 2,
            completed: 40_000,
            size: 10_000,
            copied: 10_000,
        },
        start + Duration::from_secs(5),
    );
    assert!(tracker.remaining(start + Duration::from_secs(5)) < before_tail);
    // The pending per-item reader work has not started.
    assert!(tracker.remaining(start + Duration::from_secs(5)) > Duration::ZERO);
}
