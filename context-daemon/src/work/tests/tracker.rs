use std::time::{
    Duration,
    Instant,
};

use super::super::{
    Event,
    Fixed,
    Kind,
    Models,
    Phase,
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
    types::Input,
};

#[test]
fn read_trace_remaining_is_finite_and_reaches_zero() {
    let rows: Vec<(f64, f64)> = include_str!("../../../../context-api/tests/data/read_trace_1m.csv")
        .lines()
        .skip(1)
        .map(|line| {
            let mut fields = line.split(',');
            (
                fields.next().unwrap().parse::<f64>().unwrap() / 1000.0,
                fields.next().unwrap().parse::<f64>().unwrap(),
            )
        })
        .collect();
    let (actual_total, total_chars) = *rows.last().unwrap();
    let start = Instant::now();
    let work = Work::single(Phase::Reading, Kind::Read, total_chars);
    let mut tracker = WorkTracker::new(work, start, Models::default());
    signal(
        &mut tracker,
        &ReadSignal::Items {
            items: vec![("trace".into(), total_chars as usize)],
        },
        start,
    );
    signal(&mut tracker, &ReadSignal::Item { index: 0 }, start);
    for (elapsed, chars) in rows {
        let at = start + Duration::from_secs_f64(elapsed);
        signal(
            &mut tracker,
            &ReadSignal::Chars {
                done: chars as usize,
            },
            at,
        );
        let predicted = tracker.remaining(at).as_secs_f64();
        assert!(predicted.is_finite() && predicted >= 0.0);
    }
    assert_eq!(
        tracker.remaining(start + Duration::from_secs_f64(actual_total)),
        Duration::ZERO,
    );
}
#[test]
fn actual_split_signals_refine_item_estimates_and_ignore_empty_samples() {
    let now = Instant::now();
    let work = Work::for_command(
        &Command::Read {
            graph: "g".into(),
            inputs: vec![Input::Text {
                text: "ab".into(),
                label: None,
            }],
            split: Default::default(),
            create: false,
            save: Default::default(),
            steps: false,
        },
        1_000,
    );
    let mut models = Models::default();
    let mut tracker = WorkTracker::new(work, now, models.clone());
    tracker.load_ready(None, now);
    signal(&mut tracker, &ReadSignal::Resolving, now);
    signal(&mut tracker, &ReadSignal::Resolved { bytes: 2 }, now);
    signal(
        &mut tracker,
        &ReadSignal::Items {
            items: vec![("a".into(), 4), ("empty".into(), 0), ("b".into(), 8)],
        },
        now,
    );
    signal(&mut tracker, &ReadSignal::Item { index: 0 }, now);
    signal(
        &mut tracker,
        &ReadSignal::Chars { done: 4 },
        now + Duration::from_secs(2),
    );
    signal(
        &mut tracker,
        &ReadSignal::Item { index: 2 },
        now + Duration::from_secs(2),
    );
    assert_eq!(models.curve(Kind::Read).sample_count(), 0);
    signal(
        &mut tracker,
        &ReadSignal::Chars { done: 12 },
        now + Duration::from_secs(6),
    );
    signal(
        &mut tracker,
        &ReadSignal::Saving,
        now + Duration::from_secs(6),
    );
    models.train(tracker.finish(now + Duration::from_secs(6), true));
    assert_eq!(models.curve(Kind::Read).sample_count(), 2);
    assert!(
        tracker
            .remaining(now + Duration::from_secs(6))
            .as_secs_f64()
            .is_finite()
    );
}
#[test]
fn read_partial_remaining_uses_nonlinear_difference_and_queued_items() {
    let mut models = Models::default();
    train(&mut models, Kind::Read, 100.0, 1.0);
    train(&mut models, Kind::Read, 400.0, 16.0);
    let now = Instant::now();
    let mut tracker = WorkTracker::new(
        Work::single(Phase::Reading, Kind::Read, 1_000.0),
        now,
        models.clone(),
    );
    signal(
        &mut tracker,
        &ReadSignal::Items {
            items: vec![("one".into(), 1_000), ("two".into(), 2_000)],
        },
        now,
    );
    signal(&mut tracker, &ReadSignal::Item { index: 0 }, now);
    signal(&mut tracker, &ReadSignal::Chars { done: 500 }, now);
    // c=.0001,p=2: t(1000)-t(500) + t(2000) = 75 + 400 seconds.
    assert!((tracker.remaining(now).as_secs_f64() - 475.0).abs() < 1e-8);
}
#[test]
fn read_remaining_counts_down_between_character_signals() {
    let mut models = Models::default();
    train(&mut models, Kind::Read, 100.0, 10.0);
    let start = Instant::now();
    let mut tracker = WorkTracker::new(
        Work::single(Phase::Reading, Kind::Read, 100.0),
        start,
        models.clone(),
    );
    signal(
        &mut tracker,
        &ReadSignal::Items { items: vec![("input".into(), 100)] },
        start,
    );
    signal(&mut tracker, &ReadSignal::Item { index: 0 }, start);
    let at = start + Duration::from_secs(2);
    signal(&mut tracker, &ReadSignal::Chars { done: 20 }, at);
    assert_eq!(tracker.remaining(at), Duration::from_secs(8));
    assert_eq!(tracker.remaining(at + Duration::from_secs(3)), Duration::from_secs(5));
    assert_eq!(tracker.remaining(at + Duration::from_secs(20)), Duration::ZERO);
    let before = tracker.remaining(at + Duration::from_secs(4));
    signal(
        &mut tracker,
        &ReadSignal::Chars { done: 40 },
        at + Duration::from_secs(4),
    );
    assert_eq!(tracker.remaining(at + Duration::from_secs(4)), before);
    assert!(tracker.remaining(at + Duration::from_secs(5)) < before);
}
#[test]
fn read_costs_sum_unsplit_inputs_before_reader_split_signals_arrive() {
    let mut models = Models::default();
    train(&mut models, Kind::Read, 100.0, 1.0);
    train(&mut models, Kind::Read, 400.0, 16.0);
    let command = Command::Read {
        graph: "g".into(),
        inputs: vec![
            Input::Text { text: "a".repeat(100), label: None },
            Input::Text { text: "b".repeat(100), label: None },
        ],
        split: Default::default(),
        create: false,
        save: context_api::types::SavePolicy::Defer,
        steps: false,
    };
    let work = Work::for_command_with_context(
        &command,
        WorkContext {
            graph_loaded: true,
            ..WorkContext::default()
        },
    );
    // The fitted curve is .0001*x^2: two 100-char inputs cost 2 seconds,
    // rather than the 4 seconds predicted for one aggregated 200-char item.
    assert!((models.predict_phase(&work.phases[1]) - 2.0).abs() < 1e-8);
}
#[test]
fn read_phases_resolve_after_load_and_empty_reads_finish_cleanly() {
    let command = Command::Read {
        graph: "g".into(),
        inputs: Vec::new(),
        split: Default::default(),
        create: false,
        save: context_api::types::SavePolicy::Defer,
        steps: false,
    };
    let work = Work::for_command_with_context(
        &command,
        WorkContext {
            graph_loaded: false,
            graph_bytes: Some(64),
            ..WorkContext::default()
        },
    );
    let now = Instant::now();
    let models = Models::default();
    let mut tracker = WorkTracker::new(work, now, models);
    assert_eq!(tracker.current_phase(), Some(Phase::Loading));
    tracker.load_ready(None, now);
    signal(&mut tracker, &ReadSignal::Resolving, now);
    assert_eq!(tracker.current_phase(), Some(Phase::Resolving));
    signal(&mut tracker, &ReadSignal::Resolved { bytes: 0 }, now);
    assert_eq!(tracker.current_phase(), Some(Phase::Reading));
    signal(&mut tracker, &ReadSignal::Items { items: Vec::new() }, now);
    assert_eq!(tracker.current_phase(), Some(Phase::Reading));
    assert_eq!(tracker.remaining(now), Duration::ZERO);
}
#[test]
fn failed_phase_samples_are_discarded_and_successful_samples_are_kind_specific() {
    let now = Instant::now();
    let work = Work::single(Phase::Running, Kind::Search, 20.0);
    let mut models = Models::default();
    let mut failed = WorkTracker::new(work.clone(), now, models.clone());
    failed.update(Event::LoadReady { measured: Some((10_000, Duration::from_secs(3))) }, now);
    failed.update(Event::BeginFixed(Fixed::Operation), now);
    failed.update(Event::CompleteFixed {
        phase: Fixed::Operation,
        size: None,
        elapsed: Duration::from_secs(2),
    }, now);
    models.train(failed.finish(now + Duration::from_secs(5), false));
    assert_eq!(models.curve(Kind::Load).sample_count(), 0);
    assert_eq!(models.curve(Kind::Search).sample_count(), 0);

    let mut succeeded = WorkTracker::new(work, now, models.clone());
    succeeded.update(Event::BeginFixed(Fixed::Operation), now);
    succeeded.update(Event::CompleteFixed {
        phase: Fixed::Operation,
        size: None,
        elapsed: Duration::from_secs(2),
    }, now + Duration::from_secs(2));
    models.train(succeeded.finish(now + Duration::from_secs(2), true));
    assert_eq!(models.curve(Kind::Search).sample_count(), 1);
    assert_eq!(models.curve(Kind::Load).sample_count(), 0);
}
