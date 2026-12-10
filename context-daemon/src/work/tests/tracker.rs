use std::{
    sync::Arc,
    time::{
        Duration,
        Instant,
    },
};

use super::super::{
    Event,
    Fixed,
    Kind,
    Models,
    Phase,
    Sample,
    Work,
    WorkContext,
    WorkTracker,
};
use super::train;
use context_api::{
    command::Command,
    types::{
        Input,
        SavePolicy,
    },
};

pub(super) fn read_work(
    sizes: &[usize],
    save: SavePolicy,
) -> Work {
    Work::for_command_with_context(
        &Command::Read {
            graph: "g".into(),
            inputs: sizes.iter().map(|&size| Input::Text {
                text: "a".repeat(size),
                label: None,
            }).collect(),
            split: Default::default(),
            create: false,
            save,
            steps: false,
        },
        WorkContext::default(),
    )
}

#[test]
fn synthetic_read_trace_remaining_is_finite_and_reaches_zero() {
    let rows = [
        (0.0, 0.0),
        (1.0, 250_000.0),
        (2.0, 600_000.0),
        (3.0, 1_000_000.0),
    ];
    let (actual_total, total_chars) = *rows.last().unwrap();
    let start = Instant::now();
    let work = Work::single(Phase::Reading, Kind::Read, total_chars);
    let mut tracker = WorkTracker::new(work, start, Arc::default());
    tracker.update(Event::ItemStart { index: 0, chars: total_chars as usize }, start);
    for (elapsed, chars) in rows {
        let at = start + Duration::from_secs_f64(elapsed);
        tracker.update(
            Event::Chars {
                index: 0,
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
fn item_boundaries_sample_exact_sizes_and_ignore_empty_items() {
    let now = Instant::now();
    let work = read_work(&[4, 0, 8], SavePolicy::Now);
    let mut models = Models::default();
    let mut tracker = WorkTracker::new(work, now, Arc::default());
    tracker.update(Event::Set { sequences: 3, chars: 12 }, now);
    tracker.update(Event::ItemStart { index: 0, chars: 4 }, now);
    let middle = now + Duration::from_secs(2);
    tracker.update(Event::ItemEnd { index: 0 }, middle);
    tracker.update(Event::ItemStart { index: 1, chars: 0 }, middle);
    tracker.update(Event::ItemEnd { index: 1 }, middle);
    tracker.update(Event::ItemStart { index: 2, chars: 8 }, middle);
    assert_eq!(models.curve(Kind::Read).sample_count(), 0);
    let end = now + Duration::from_secs(6);
    tracker.update(Event::ItemEnd { index: 2 }, end);
    tracker.update(Event::ItemEnd { index: 2 }, end);
    tracker.update(Event::Saving, end + Duration::from_secs(1));
    let samples = tracker.finish(end + Duration::from_secs(1), true);
    assert_eq!(
        samples,
        [
            Sample { kind: Kind::Read, size: 4.0, elapsed: Duration::from_secs(2) },
            Sample { kind: Kind::Read, size: 8.0, elapsed: Duration::from_secs(4) },
        ],
    );
    models.train(samples);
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
        read_work(&[1_000, 2_000], SavePolicy::Defer),
        now,
        models.into(),
    );
    tracker.update(Event::ItemStart { index: 0, chars: 1_000 }, now);
    tracker.update(Event::Chars { index: 0, done: 500 }, now);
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
        models.into(),
    );
    tracker.update(Event::ItemStart { index: 0, chars: 100 }, start);
    let at = start + Duration::from_secs(2);
    tracker.update(Event::Chars { index: 0, done: 20 }, at);
    assert_eq!(tracker.remaining(at), Duration::from_secs(8));
    assert_eq!(tracker.remaining(at + Duration::from_secs(3)), Duration::from_secs(5));
    assert_eq!(tracker.remaining(at + Duration::from_secs(20)), Duration::ZERO);
    let before = tracker.remaining(at + Duration::from_secs(4));
    tracker.update(
        Event::Chars { index: 0, done: 40 },
        at + Duration::from_secs(4),
    );
    assert_eq!(tracker.remaining(at + Duration::from_secs(4)), before);
    assert!(tracker.remaining(at + Duration::from_secs(5)) < before);
}
#[test]
fn read_costs_sum_normalized_inputs_before_reader_signals_arrive() {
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
    assert!((models.predict_phase(&work.phases[0]) - 2.0).abs() < 1e-8);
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
    let mut tracker = WorkTracker::new(work, now, Arc::default());
    assert_eq!(tracker.current_phase(), Some(Phase::Loading));
    tracker.update(Event::LoadReady { measured: None }, now);
    assert_eq!(tracker.current_phase(), Some(Phase::Reading));
    tracker.update(Event::Set { sequences: 0, chars: 0 }, now);
    assert_eq!(tracker.current_phase(), Some(Phase::Reading));
    assert_eq!(tracker.remaining(now), Duration::ZERO);
}
#[test]
fn failed_phase_samples_are_discarded_and_successful_samples_are_kind_specific() {
    let now = Instant::now();
    let work = Work::single(Phase::Running, Kind::Search, 20.0);
    let mut models = Models::default();
    let mut failed = WorkTracker::new(work.clone(), now, Arc::default());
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

    let mut succeeded = WorkTracker::new(work, now, Arc::new(models.clone()));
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

#[test]
fn read_create_plan_can_be_replaced_only_before_progress() {
    let work = Work::for_command_with_context(
        &Command::Read {
            graph: "g".into(),
            inputs: vec![],
            split: Default::default(),
            create: true,
            save: SavePolicy::Defer,
            steps: false,
        },
        WorkContext::default(),
    );
    let now = Instant::now();
    let mut tracker = WorkTracker::new(work, now, Arc::default());
    tracker.reconcile_read_create(false, Some(128));
    assert_eq!(tracker.current_phase(), Some(Phase::Loading));
    tracker.update(Event::LoadReady { measured: None }, now);
    let kinds = |tracker: &WorkTracker| -> Vec<Kind> {
        tracker.work().phases().iter().map(|phase| phase.kind).collect()
    };
    let planned = kinds(&tracker);
    assert_eq!(planned, [Kind::Load, Kind::Read]);

    tracker.reconcile_read_create(false, None);
    assert_eq!(kinds(&tracker), planned);
    assert_eq!(tracker.current_phase(), Some(Phase::Reading));
    tracker.update(Event::Set { sequences: 0, chars: 0 }, now);
    tracker.reconcile_read_create(false, None);
    assert_eq!(kinds(&tracker), planned);
}
