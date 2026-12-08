use super::*;
use crate::display::duration_text;

/// Relative error of an estimate against the actual remaining time.
fn error(
    eta: Eta,
    actual: f64,
) -> f64 {
    let Eta::Remaining(eta) = eta else { return f64::INFINITY };
    (eta.as_secs_f64() - actual).abs() / actual
}

/// A simulated read of `sizes` (chars per item, 0 = skipped) at
/// `cost(item, chars)` seconds per char, with an event every 10 chars,
/// in batch groups starting at the items `groups`. Returns the largest
/// relative ETA error from 20% progress while at least 20 s remain
/// (shorter remaining times make relative errors large).
fn simulate(
    sizes: &[usize],
    cost: impl Fn(usize, usize) -> f64,
    groups: &[usize],
    drop_boundaries: bool,
) -> f64 {
    let plan = ReadPlan {
        inputs: sizes
            .iter()
            .enumerate()
            .map(|(index, &chars)| PlannedInput { label: format!("in{index}"), chars })
            .collect(),
    };
    let total = plan.total_chars();
    let start = Instant::now();
    let mut tracker = ProgressTracker::new(start).with_plan(plan.clone());
    // (time, item, chars within the item) of every event.
    let mut events = Vec::new();
    let mut time = 0.0;
    for (index, &size) in sizes.iter().enumerate() {
        let mut chars = 0;
        while size > 0 && chars <= size {
            if !drop_boundaries || (chars != 0 && chars != size) {
                events.push((time, index, chars));
            }
            for c in chars..(chars + 10).min(size) {
                time += cost(index, c);
            }
            chars += 10;
        }
    }
    let end = time;
    let mut worst: f64 = 0.0;
    let mut next = 0;
    for second in 0..end.ceil() as usize {
        let now = second as f64;
        while let Some(&(time, index, chars)) = events.get(next)
            && time <= now
        {
            let group = groups.iter().rposition(|&g| g <= index).map_or(0, |g| groups[g]);
            let group_end = groups.iter().find(|&&g| g > index).copied().unwrap_or(sizes.len());
            let char_offset = plan.chars_before(group);
            let request_chars = plan.chars_before(index) - char_offset + chars;
            let request_total = plan.chars_before(group_end) - char_offset;
            let event =
                progress(index - group, chars, sizes[index], request_chars, request_total, group_end - group);
            tracker.update_offset(&event, group, char_offset, start + secs(time));
            next += 1;
        }
        let snapshot = tracker.snapshot(start + secs(now));
        let actual = end - now;
        if snapshot.done * 5 >= total && actual >= 20.0 {
            worst = worst.max(error(snapshot.eta, actual));
        }
    }
    worst
}

#[test]
fn linear_cost_of_one_input_is_estimated_within_a_quarter() {
    let worst = simulate(&[100_000], |_, _| 0.01, &[0], false);
    assert!(worst <= 0.25, "{worst}");
}

/// Superlinear costs of one input (`t = c·x²`, `t = c·x³`) by the
/// fitted exponent (E3); a rate alone predicts a third of the remaining
/// time of a quadratic read at 20%.
#[test]
fn superlinear_cost_of_one_input_is_estimated_within_a_quarter() {
    let quadratic = simulate(&[20_000], |_, c| 2e-7 * c as f64, &[0], false);
    assert!(quadratic <= 0.25, "quadratic {quadratic}");
    let cubic = simulate(&[20_000], |_, c| 3e-10 * (c as f64).powi(2), &[0], false);
    assert!(cubic <= 0.25, "cubic {cubic}");
}

#[test]
fn small_inputs_before_a_large_one_are_estimated_within_a_quarter() {
    let mut sizes = vec![1000; 10];
    sizes.push(30_000);
    let worst = simulate(&sizes, |_, _| 0.01, &[0], false);
    assert!(worst <= 0.25, "{worst}");
}

/// Skipped (empty) items, lost first and last events of every item,
/// batch groups: the per-input state follows the item changes.
#[test]
fn skipped_items_lost_boundaries_and_groups_keep_the_estimate() {
    let sizes = [1000, 0, 2000, 0, 1000, 30_000];
    for (groups, drop_boundaries) in
        [(&[0][..], true), (&[0, 3][..], false), (&[0, 2, 5][..], true)]
    {
        let worst = simulate(&sizes, |_, _| 0.01, groups, drop_boundaries);
        assert!(worst <= 0.25, "{groups:?} {drop_boundaries}: {worst}");
    }
}

/// Later items are estimated by the cost at the start of inputs, not by
/// the rate deep into a long input whose cost grows with its length.
#[test]
fn later_items_use_the_cost_at_the_start_of_an_input() {
    let start = Instant::now();
    let plan = ReadPlan {
        inputs: vec![
            PlannedInput { label: "a".into(), chars: 3000 },
            PlannedInput { label: "b".into(), chars: 10_000 },
            PlannedInput { label: "c".into(), chars: 3000 },
        ],
    };
    let mut tracker = ProgressTracker::new(start).with_plan(plan);
    // Item a at 100 chars/s, item b at 100 chars/s for its first 3000
    // chars, then at 10 chars/s.
    let mut time = 0.0;
    for chars in (0..=3000).step_by(100) {
        tracker.update(&progress(0, chars, 3000, chars, 16_000, 3), start + secs(time));
        time += 1.0;
    }
    time -= 1.0;
    for chars in (0..=5000).step_by(10) {
        tracker.update(&progress(1, chars, 10_000, 3000 + chars, 16_000, 3), start + secs(time));
        time += if chars < 3000 { 0.1 } else { 1.0 };
    }
    let now = start + secs(time);
    // Item c: 3000 chars at 100/s, after the rest of item b (by its
    // fitted exponent, E3).
    let Eta::Remaining(estimate) = tracker.estimate(now, now - start, 16_000) else {
        panic!("no estimate");
    };
    let current = tracker.power_remaining(13_000, now).expect("item b is half read");
    assert!((estimate.as_secs_f64() - current - 30.0).abs() < 1e-6, "{estimate:?} {current}");
}

/// A reconcile after lost events starts the next item's state; a final
/// one finishes the read.
#[test]
fn reconcile_starts_the_next_item() {
    let start = Instant::now();
    let plan = ReadPlan {
        inputs: vec![
            PlannedInput { label: "a".into(), chars: 1000 },
            PlannedInput { label: "b".into(), chars: 1000 },
            PlannedInput { label: "c".into(), chars: 5000 },
        ],
    };
    let mut tracker = ProgressTracker::new(start).with_plan(plan);
    for second in 0..=5 {
        let chars = second * 100;
        tracker.update(&progress(0, chars, 1000, chars, 7000, 3), start + secs(second as f64));
    }
    // The events of the rest of a and of b are lost.
    tracker.reconcile(2, 2000, start + secs(20.0));
    assert_eq!(tracker.input, Some(1));
    assert_eq!(tracker.input_start, Some((start + secs(5.0), 1000)));
    for second in 21..=30 {
        let chars = (second - 20) * 100;
        tracker.update(&progress(2, chars, 5000, 2000 + chars, 7000, 3), start + secs(second as f64));
    }
    // c: 4000 chars left at 100 chars/s (since its start at 20 s).
    assert_eq!(tracker.snapshot(start + secs(30.0)).eta, Eta::Remaining(secs(40.0)));
    tracker.reconcile(3, 7000, start + secs(31.0));
    let snapshot = tracker.snapshot(start + secs(31.0));
    assert_eq!((snapshot.phase, snapshot.eta), (ProgressPhase::Finishing, Eta::Remaining(Duration::ZERO)));
}

/// The shown estimate is the estimate itself: none of the former rounding
/// steps (5 s, 15 s, 1 min, 5 min) is applied.
#[test]
fn shown_estimates_are_exact() {
    let start = Instant::now();
    for seconds in [1.0, 7.4, 7.6, 59.0, 67.0, 68.0, 599.0, 629.0, 631.0, 3599.0, 3749.0, 3751.0] {
        let mut tracker = ProgressTracker::new(start);
        assert_eq!(tracker.display(Eta::Remaining(secs(seconds)), start), Eta::Remaining(secs(seconds)), "{seconds}");
    }
}

/// A 47 s estimate shows `47s` (rounded to 5 s steps it was `45s`).
#[test]
fn a_47_s_estimate_shows_47s() {
    let start = Instant::now();
    let mut tracker = ProgressTracker::new(start);
    let Eta::Remaining(shown) = tracker.display(Eta::Remaining(secs(47.0)), start) else {
        panic!("no estimate shown")
    };
    assert_eq!(duration_text(shown), "47s");
}

/// 1k-char windows alternating between 0.1 s and 0.9 s: the shown
/// estimate is re-anchored at most once per 5 s and counts down between
/// (checked while 20 s remain: 15% of the last seconds is a fraction of
/// a second).
#[test]
fn content_spikes_do_not_move_the_anchor() {
    let start = Instant::now();
    let total = 200_000;
    let plan = ReadPlan { inputs: vec![PlannedInput { label: "a".into(), chars: total }] };
    let mut tracker = ProgressTracker::new(start).with_plan(plan);
    let (mut time, mut chars) = (0.0, 0);
    let mut anchors = Vec::new();
    let mut next_tick = 0.0;
    while chars < total {
        let window = if chars / 1000 % 2 == 0 { 0.1 } else { 0.9 };
        tracker.update(&progress(0, chars, total, chars, total, 1), start + secs(time));
        chars += 100;
        time += window / 10.0;
        while next_tick <= time {
            tracker.snapshot(start + secs(next_tick));
            if let Some((anchor, _)) = tracker.shown
                && anchors.last() != Some(&anchor)
                && anchor < start + secs(80.0)
            {
                anchors.push(anchor);
            }
            next_tick += 0.1;
        }
    }
    assert!(anchors.len() > 10);
    for pair in anchors.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(gap >= ETA_ANCHOR_AGE - secs(0.01), "re-anchored after {gap:?} at {:?}", pair[1] - start);
    }
}

#[test]
fn a_large_change_re_anchors() {
    let start = Instant::now();
    let mut tracker = ProgressTracker::new(start);
    assert_eq!(tracker.display(Eta::Remaining(secs(100.0)), start), Eta::Remaining(secs(100.0)));
    // Counted down to 99 s; 90 s is within 15%: the anchor stays.
    assert_eq!(tracker.display(Eta::Remaining(secs(90.0)), start + secs(1.0)), Eta::Remaining(secs(99.0)));
    assert_eq!(tracker.shown, Some((start, secs(100.0))));
    // Counted down to 98 s; 80 s is not.
    assert_eq!(tracker.display(Eta::Remaining(secs(80.0)), start + secs(2.0)), Eta::Remaining(secs(80.0)));
    assert_eq!(tracker.shown, Some((start + secs(2.0), secs(80.0))));
    // Small changes are taken once the anchor is 5 s old.
    tracker.display(Eta::Remaining(secs(76.0)), start + secs(6.9));
    assert_eq!(tracker.shown, Some((start + secs(2.0), secs(80.0))));
    tracker.display(Eta::Remaining(secs(76.0)), start + secs(7.0));
    assert_eq!(tracker.shown, Some((start + secs(7.0), secs(76.0))));
    // No estimate drops the anchor.
    assert_eq!(tracker.display(Eta::Stalled, start + secs(8.0)), Eta::Stalled);
    assert_eq!(tracker.shown, None);
}

/// Replays a recorded 1M-char read (reader scaling plan S4, after S1–S5:
/// 208 s, cost exponent ≈ 1.9; 203 of its steps) and checks the median
/// relative error of the shown ETA after 20% progress; also reports the
/// window-rate estimator from before the plan.
#[test]
fn replay_the_recorded_1m_read() {
    let rows: Vec<(f64, usize)> = include_str!("../../../tests/data/read_trace_1m.csv")
        .lines()
        .skip(1)
        .map(|line| {
            let (ms, chars) = line.split_once(',').unwrap();
            (ms.parse::<f64>().unwrap() / 1000.0, chars.parse().unwrap())
        })
        .collect();
    let &(end, total) = rows.last().unwrap();
    let start = Instant::now();
    let plan = ReadPlan { inputs: vec![PlannedInput { label: "a".into(), chars: total }] };
    let mut old = ProgressTracker::new(start);
    let mut new = ProgressTracker::new(start).with_plan(plan);
    let (mut old_errors, mut new_errors) = (Vec::new(), Vec::new());
    for &(time, chars) in &rows {
        let now = start + secs(time);
        let event = progress(0, chars, total, chars, total, 1);
        old.update(&event, now);
        new.update(&event, now);
        let actual = end - time;
        if chars * 5 >= total && actual > 0.0 {
            old_errors.push(error(old.estimate(now, now - start, total), actual));
            new_errors.push(error(new.snapshot(now).eta, actual));
        }
    }
    let median = |errors: &mut Vec<f64>| {
        errors.sort_by(f64::total_cmp);
        errors[errors.len() / 2]
    };
    assert!(!old_errors.is_empty());
    println!(
        "1M replay, median relative ETA error after 20%: old {:.3}, new {:.3} ({} points)",
        median(&mut old_errors),
        median(&mut new_errors),
        new_errors.len(),
    );
    // Without the fitted exponent (E3) the estimate is 0.37 off.
    assert!(median(&mut new_errors) <= 0.25);
}
