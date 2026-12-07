use super::*;

#[test]
fn eta_is_estimated_only_after_two_seconds() {
    let start = Instant::now();
    let mut tracker = ProgressTracker::new(start);
    tracker.update(&progress(0, 0, 1000, 0, 1000, 1), start);
    tracker.update(&progress(0, 500, 1000, 500, 1000, 1), start + secs(1.0));
    let snapshot = tracker.snapshot(start + secs(1.9));
    assert_eq!(snapshot.eta, Eta::Estimating);
    assert_eq!((snapshot.done, snapshot.total, snapshot.percent()), (500, 1000, 50));
}

#[test]
fn constant_rate_gives_the_exact_remaining_time() {
    let start = Instant::now();
    let mut tracker = ProgressTracker::new(start);
    for second in 0..=5 {
        let done = second * 100;
        tracker.update(&progress(0, done, 1000, done, 1000, 1), start + secs(second as f64));
    }
    assert_eq!(tracker.snapshot(start + secs(5.0)).eta, Eta::Remaining(secs(5.0)));
}

#[test]
fn a_slowdown_raises_the_eta() {
    let start = Instant::now();
    let mut tracker = ProgressTracker::new(start);
    let mut done = 0;
    for second in 0..=10 {
        tracker.update(&progress(0, done, 10_000, done, 10_000, 1), start + secs(second as f64));
        done += 100;
    }
    let Eta::Remaining(fast) = tracker.snapshot(start + secs(10.0)).eta else { panic!() };
    for second in 11..=15 {
        done += 10;
        tracker.update(&progress(0, done, 10_000, done, 10_000, 1), start + secs(second as f64));
    }
    let Eta::Remaining(slow) = tracker.snapshot(start + secs(15.0)).eta else { panic!() };
    assert!(slow > fast, "{slow:?} <= {fast:?}");
}

#[test]
fn no_progress_for_ten_seconds_is_stalled() {
    let start = Instant::now();
    let mut tracker = ProgressTracker::new(start);
    tracker.update(&progress(0, 0, 1000, 0, 1000, 1), start);
    // No progress yet (segmentation): still estimating.
    assert_eq!(tracker.snapshot(start + secs(12.0)).eta, Eta::Estimating);
    tracker.update(&progress(0, 100, 1000, 100, 1000, 1), start + secs(13.0));
    tracker.update(&progress(0, 200, 1000, 200, 1000, 1), start + secs(14.0));
    assert!(matches!(tracker.snapshot(start + secs(23.9)).eta, Eta::Remaining(_)));
    assert_eq!(tracker.snapshot(start + secs(24.0)).eta, Eta::Stalled);
}

#[test]
fn totals_come_from_events_without_a_plan() {
    let start = Instant::now();
    let mut tracker = ProgressTracker::new(start);
    assert_eq!(tracker.snapshot(start).percent(), 0);
    tracker.update(&progress(1, 3, 10, 13, 30, 3), start);
    let snapshot = tracker.snapshot(start);
    assert_eq!(
        (snapshot.input, snapshot.inputs, snapshot.label.as_deref(), snapshot.done, snapshot.total),
        (Some(1), 3, Some("in1"), 13, 30)
    );
    assert_eq!(snapshot.phase, ProgressPhase::Reading);
}

#[test]
fn old_events_use_the_counts_of_their_input() {
    let start = Instant::now();
    let mut tracker = ProgressTracker::new(start);
    tracker.update(&old(0, 4, 10), start);
    let snapshot = tracker.snapshot(start);
    assert_eq!((snapshot.done, snapshot.total, snapshot.inputs, snapshot.label), (4, 10, 1, None));

    let plan = ReadPlan {
        inputs: vec![
            PlannedInput { label: "a".into(), chars: 10 },
            PlannedInput { label: "b".into(), chars: 20 },
        ],
    };
    let mut tracker = ProgressTracker::new(start).with_plan(plan);
    tracker.update(&old(1, 5, 20), start);
    let snapshot = tracker.snapshot(start);
    assert_eq!(
        (snapshot.done, snapshot.total, snapshot.inputs, snapshot.label.as_deref()),
        (15, 30, 2, Some("b"))
    );
}

#[test]
fn plan_totals_are_never_shrunk_by_events() {
    let start = Instant::now();
    let plan = ReadPlan {
        inputs: vec![
            PlannedInput { label: "a".into(), chars: 10 },
            PlannedInput { label: "b".into(), chars: 20 },
        ],
    };
    let mut tracker = ProgressTracker::new(start).with_plan(plan);
    assert_eq!(tracker.snapshot(start).total, 30);
    tracker.update(&progress(0, 5, 10, 5, 10, 1), start);
    let snapshot = tracker.snapshot(start);
    assert_eq!((snapshot.done, snapshot.total, snapshot.inputs), (5, 30, 2));
}

#[test]
fn offsets_map_batch_groups() {
    let start = Instant::now();
    let plan = ReadPlan {
        inputs: vec![
            PlannedInput { label: "a".into(), chars: 10 },
            PlannedInput { label: "b".into(), chars: 20 },
            PlannedInput { label: "c".into(), chars: 30 },
        ],
    };
    let mut tracker = ProgressTracker::new(start).with_plan(plan);
    tracker.update_offset(&progress(0, 10, 10, 10, 10, 1), 0, 0, start);
    // Second group: items 1 and 2, starting at char 10.
    let mut event = progress(1, 6, 30, 26, 50, 2);
    if let Event::ReadProgress { label, .. } = &mut event {
        *label = None;
    }
    tracker.update_offset(&event, 1, 10, start);
    let snapshot = tracker.snapshot(start);
    assert_eq!(
        (snapshot.input, snapshot.label.as_deref(), snapshot.done, snapshot.total),
        (Some(2), Some("c"), 36, 60)
    );
}

#[test]
fn reconcile_covers_a_lost_final_event() {
    let start = Instant::now();
    let mut tracker = ProgressTracker::new(start);
    tracker.update(&progress(1, 3, 10, 13, 20, 2), start);
    tracker.reconcile(2, 20, start + secs(1.0));
    let snapshot = tracker.snapshot(start + secs(1.0));
    assert_eq!((snapshot.done, snapshot.total, snapshot.percent()), (20, 20, 100));
    assert_eq!(snapshot.phase, ProgressPhase::Finishing);
}

#[test]
fn done_never_decreases() {
    let start = Instant::now();
    let mut tracker = ProgressTracker::new(start);
    tracker.update(&progress(0, 8, 10, 8, 10, 1), start);
    tracker.update(&progress(0, 5, 10, 5, 10, 1), start);
    tracker.reconcile(0, 2, start);
    assert_eq!(tracker.snapshot(start).done, 8);
    assert_eq!(tracker.snapshot(start).percent(), 80);
}

#[test]
fn phases() {
    let start = Instant::now();
    let mut tracker = ProgressTracker::new(start);
    tracker.update(&progress(0, 10, 10, 10, 10, 1), start);
    let snapshot = tracker.snapshot(start);
    assert_eq!(snapshot.phase, ProgressPhase::Finishing);
    assert_eq!(snapshot.eta, Eta::Remaining(Duration::ZERO));
    tracker.update(&saving(10, 1), start);
    assert_eq!(tracker.snapshot(start).phase, ProgressPhase::Saving);
    // A late reading event of the same group does not end saving.
    tracker.update(&progress(0, 10, 10, 10, 10, 1), start);
    assert_eq!(tracker.snapshot(start).phase, ProgressPhase::Saving);
    // The next group reads on.
    tracker.update_offset(&progress(0, 0, 5, 0, 5, 1), 1, 10, start);
    let snapshot = tracker.snapshot(start);
    assert_eq!((snapshot.phase, snapshot.done, snapshot.total), (ProgressPhase::Reading, 10, 15));
}

#[test]
fn percent_of_empty_reads() {
    let snapshot = |phase| ProgressSnapshot {
        phase,
        input: None,
        inputs: 0,
        label: None,
        done: 0,
        total: 0,
        elapsed: Duration::ZERO,
        eta: Eta::Estimating,
    };
    assert_eq!(snapshot(ProgressPhase::Reading).percent(), 0);
    assert_eq!(snapshot(ProgressPhase::Finishing).percent(), 100);
    let mut almost = snapshot(ProgressPhase::Reading);
    (almost.done, almost.total) = (999, 1000);
    assert_eq!(almost.percent(), 99);
}
