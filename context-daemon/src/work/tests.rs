use std::time::{Duration, Instant};

use context_api::{
    command::Command,
    types::{ImportData, Input, Limits},
};

use super::model::{ReadInputSize, WorkSize};
use super::{CostCurve, Kind, Models, Phase, Work, WorkContext, WorkTracker};
use crate::ops::read::ReadSignal;

#[test]
fn all_commands_have_finite_work() {
    let input = vec![Input::Text {
        text: "hello".into(),
        label: None,
    }];
    let commands = vec![
        Command::List,
        Command::New {
            graph: "g".into(),
            overwrite: false,
        },
        Command::Info { graph: "g".into() },
        Command::Delete { graph: "g".into() },
        Command::Save { graph: "g".into() },
        Command::Close {
            graph: "g".into(),
            save: true,
        },
        Command::Read {
            graph: "g".into(),
            inputs: input.clone(),
            split: Default::default(),
            create: false,
            save: Default::default(),
            steps: false,
        },
        Command::Create {
            graph: "g".into(),
            inputs: input,
            split: Default::default(),
            overwrite: false,
        },
        Command::Search {
            graph: "g".into(),
            query: "q".into(),
            view: Default::default(),
            limits: Limits::default(),
        },
        Command::Vertex {
            graph: "g".into(),
            vertex: context_api::types::VertexRef::Text("v".into()),
            limits: Limits::default(),
        },
        Command::Inputs {
            graph: "g".into(),
            limits: Limits::default(),
        },
        Command::Validate { graph: "g".into() },
        Command::Render {
            graph: "g".into(),
            format: Default::default(),
            root: None,
            depth: None,
            gate: Default::default(),
            limits: Limits::default(),
        },
        Command::Export {
            graph: "g".into(),
            format: Default::default(),
            gate: Default::default(),
        },
        Command::Import {
            graph: "g".into(),
            data: ImportData::Native {
                base64: "AA==".into(),
            },
            overwrite: false,
        },
        #[cfg(feature = "logs")]
        Command::ListLogs {
            graph: "g".into(),
            pattern: None,
            limit: 1,
        },
        #[cfg(feature = "logs")]
        Command::GetLog {
            graph: "g".into(),
            filename: "f".into(),
            filter: None,
            limit: 1,
            offset: 0,
        },
        #[cfg(feature = "logs")]
        Command::QueryLog {
            graph: "g".into(),
            filename: "f".into(),
            query: "q".into(),
            limit: 1,
        },
        #[cfg(feature = "logs")]
        Command::AnalyzeLog {
            graph: "g".into(),
            filename: "f".into(),
        },
        #[cfg(feature = "logs")]
        Command::SearchLogs {
            graph: "g".into(),
            query: "q".into(),
            limit_per_file: 1,
        },
        #[cfg(feature = "logs")]
        Command::DeleteLog {
            graph: "g".into(),
            filename: "f".into(),
        },
        #[cfg(feature = "logs")]
        Command::DeleteLogs {
            graph: "g".into(),
            older_than_days: None,
        },
    ];
    let models = Models::default();
    assert_eq!(
        commands.len(),
        15 + if cfg!(feature = "logs") { 7 } else { 0 }
    );
    for command in commands {
        let work = Work::for_command(&command, 1024);
        assert!(!work.phases.is_empty(), "{} has no work", command.name());
        assert!(work.estimate(&models).as_secs_f64().is_finite());
        assert!(work.estimate(&models) > Duration::ZERO);
    }
}

#[test]
fn power_fit_recovers_synthetic_curve() {
    let mut curve = CostCurve::new(1.0, 1.0, (1.0, 3.5));
    for size in [10.0, 20.0, 40.0, 80.0, 160.0] {
        curve.observe(size, 0.003 * size.powf(1.7));
    }
    assert!((curve.c.ln() - 0.003_f64.ln()).abs() < 1e-10);
    assert!((curve.p - 1.7).abs() < 1e-10);
    assert!((curve.predict(100.0) / (0.003 * 100.0_f64.powf(1.7)) - 1.0).abs() < 1e-10);
}

#[test]
fn provisional_byte_models_avoid_orders_of_magnitude_error_on_fixture_holdout() {
    // Phase medians for the independently held-out deep_chains x8 graph.
    // These are a bounded regression, not a general ETA accuracy guarantee.
    let models = Models::default();
    for (kind, size, observed) in [
        (Kind::Validate, 12_273.0, 0.000806),
        (Kind::Export, 12_273.0, 0.001230),
        (Kind::Import, 6_588.0, 0.012662),
    ] {
        let estimate = models.curve(kind).predict(size);
        assert!(
            (observed / 3.0..=observed * 3.0).contains(&estimate),
            "{kind:?}: {estimate}s for observed {observed}s"
        );
    }
}

#[test]
fn read_trace_has_bounded_online_remaining_error() {
    let rows: Vec<(f64, f64)> = include_str!("../../../context-api/tests/data/read_trace_1m.csv")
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
    let mut models = Models::default();
    let mut tracker = WorkTracker::new(work, start, models.clone());
    tracker.signal(
        &ReadSignal::Items {
            items: vec![("trace".into(), total_chars as usize)],
        },
        start,
        &mut models,
    );
    tracker.signal(&ReadSignal::Item { index: 0 }, start, &mut models);
    let mut max_relative = 0.0_f64;
    for &(elapsed, chars) in rows
        .iter()
        .filter(|(elapsed, chars)| *chars > 0.0 && *elapsed < actual_total)
    {
        let at = start + Duration::from_secs_f64(elapsed);
        tracker.signal(
            &ReadSignal::Chars {
                done: chars as usize,
            },
            at,
            &mut models,
        );
        let predicted = tracker.remaining(at).as_secs_f64();
        let actual = actual_total - elapsed;
        if actual >= 1.0 {
            max_relative = max_relative.max((predicted - actual).abs() / actual);
            assert!(
                max_relative <= 0.82,
                "trace relative error {max_relative:.3} at t={elapsed} x={chars} (estimate {predicted}, actual {actual})"
            );
        } else {
            assert!(
                (predicted - actual).abs() <= 1.0,
                "near-complete absolute error exceeds 1 s"
            );
        }
    }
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
    tracker.signal(
        &ReadSignal::Items {
            items: vec![("a".into(), 4), ("empty".into(), 0), ("b".into(), 8)],
        },
        now,
        &mut models,
    );
    tracker.signal(&ReadSignal::Item { index: 0 }, now, &mut models);
    tracker.signal(
        &ReadSignal::Chars { done: 4 },
        now + Duration::from_secs(2),
        &mut models,
    );
    tracker.signal(
        &ReadSignal::Item { index: 2 },
        now + Duration::from_secs(2),
        &mut models,
    );
    assert_eq!(models.curve(Kind::Read).sample_count(), 0);
    tracker.signal(
        &ReadSignal::Chars { done: 12 },
        now + Duration::from_secs(6),
        &mut models,
    );
    tracker.signal(
        &ReadSignal::Saving,
        now + Duration::from_secs(6),
        &mut models,
    );
    tracker.finish(now + Duration::from_secs(6), &mut models, true);
    assert_eq!(models.curve(Kind::Read).sample_count(), 2);
    assert!(
        tracker
            .remaining(now + Duration::from_secs(6))
            .as_secs_f64()
            .is_finite()
    );
}

#[test]
fn bad_samples_and_zero_sizes_remain_finite() {
    let mut curve = CostCurve::new(1.0, 1.0, (1.0, 3.5));
    curve.observe(0.0, f64::NAN);
    curve.observe(10.0, -1.0);
    assert!(curve.predict(0.0).is_finite());
    assert!(curve.predict(1.0e20) > 86_400.0);
    assert!(curve.predict(f64::INFINITY).is_infinite());
}

#[test]
fn read_partial_remaining_uses_nonlinear_difference_and_queued_items() {
    let mut models = Models::default();
    models.observe(Kind::Read, 100.0, 1.0);
    models.observe(Kind::Read, 400.0, 16.0);
    let now = Instant::now();
    let mut tracker = WorkTracker::new(
        Work::single(Phase::Reading, Kind::Read, 1_000.0),
        now,
        models.clone(),
    );
    tracker.signal(
        &ReadSignal::Items {
            items: vec![("one".into(), 1_000), ("two".into(), 2_000)],
        },
        now,
        &mut models,
    );
    tracker.signal(&ReadSignal::Item { index: 0 }, now, &mut models);
    tracker.signal(&ReadSignal::Chars { done: 500 }, now, &mut models);
    // c=.0001,p=2: t(1000)-t(500) + t(2000) = 75 + 400 seconds.
    assert!((tracker.remaining(now).as_secs_f64() - 475.0).abs() < 1e-8);
}

#[test]
fn read_remaining_counts_down_between_character_signals() {
    let mut models = Models::default();
    models.observe(Kind::Read, 100.0, 10.0);
    let start = Instant::now();
    let mut tracker = WorkTracker::new(
        Work::single(Phase::Reading, Kind::Read, 100.0),
        start,
        models.clone(),
    );
    tracker.signal(
        &ReadSignal::Items { items: vec![("input".into(), 100)] },
        start,
        &mut models,
    );
    tracker.signal(&ReadSignal::Item { index: 0 }, start, &mut models);
    let at = start + Duration::from_secs(2);
    tracker.signal(&ReadSignal::Chars { done: 20 }, at, &mut models);
    assert_eq!(tracker.remaining(at), Duration::from_secs(8));
    assert_eq!(tracker.remaining(at + Duration::from_secs(3)), Duration::from_secs(5));
    assert_eq!(tracker.remaining(at + Duration::from_secs(20)), Duration::ZERO);
    tracker.signal(
        &ReadSignal::Chars { done: 40 },
        at + Duration::from_secs(4),
        &mut models,
    );
    assert_eq!(tracker.remaining(at + Duration::from_secs(4)), Duration::from_secs(6));
    assert_eq!(tracker.remaining(at + Duration::from_secs(5)), Duration::from_secs(5));
}

#[test]
fn read_costs_sum_unsplit_inputs_before_reader_split_signals_arrive() {
    let mut models = Models::default();
    models.observe(Kind::Read, 100.0, 1.0);
    models.observe(Kind::Read, 400.0, 16.0);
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
fn work_context_omits_warm_load_and_deferred_save_and_uses_file_bytes() {
    let command = Command::Read {
        graph: "g".into(),
        inputs: vec![Input::File { path: "f".into() }],
        split: Default::default(),
        create: false,
        save: context_api::types::SavePolicy::Defer,
        steps: false,
    };
    let warm = Work::for_command_with_context(
        &command,
        WorkContext {
            graph_loaded: true,
            graph_bytes: Some(12_000),
            file_input_sizes: vec![4_096],
            save_on_write: true,
        },
    );
    assert_eq!(warm.phases.len(), 2);
    assert!(matches!(
        &warm.phases[1].size,
        WorkSize::ReadInputs(sizes)
            if matches!(sizes.as_slice(), [ReadInputSize::FileByteUpperBound(4_096)])
    ));
    let cold = Work::for_command_with_context(
        &command,
        WorkContext {
            graph_loaded: false,
            graph_bytes: Some(12_000),
            file_input_sizes: vec![4_096],
            save_on_write: true,
        },
    );
    assert_eq!(
        cold.phases
            .iter()
            .filter(|phase| phase.phase == Phase::Loading)
            .count(),
        1
    );
    assert!(!cold.phases.iter().any(|phase| phase.phase == Phase::Saving));
    let mut now_command = command.clone();
    if let Command::Read { save, .. } = &mut now_command {
        *save = context_api::types::SavePolicy::Now;
    }
    let now = Work::for_command_with_context(
        &now_command,
        WorkContext {
            graph_loaded: true,
            graph_bytes: Some(12_000),
            file_input_sizes: vec![4_096],
            save_on_write: false,
        },
    );
    assert!(now.phases.iter().any(|phase| phase.phase == Phase::Saving));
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
    tracker.signal(&ReadSignal::Resolving, now, &mut Models::default());
    assert_eq!(tracker.current_phase(), Some(Phase::Resolving));
    tracker.signal(&ReadSignal::Resolved { bytes: 0 }, now, &mut Models::default());
    assert_eq!(tracker.current_phase(), Some(Phase::Reading));
    tracker.signal(&ReadSignal::Items { items: Vec::new() }, now, &mut Models::default());
    assert_eq!(tracker.current_phase(), Some(Phase::Reading));
    assert_eq!(tracker.remaining(now), Duration::ZERO);
}

#[test]
fn failed_phase_samples_are_discarded_and_successful_samples_are_kind_specific() {
    let now = Instant::now();
    let work = Work::single(Phase::Running, Kind::Search, 20.0);
    let mut models = Models::default();
    let mut failed = WorkTracker::new(work.clone(), now, models.clone());
    failed.record_phase(Kind::Load, 10_000.0, Duration::from_secs(3));
    failed.record_phase(Kind::Search, 20.0, Duration::from_secs(2));
    failed.finish(now + Duration::from_secs(5), &mut models, false);
    assert_eq!(models.curve(Kind::Load).sample_count(), 0);
    assert_eq!(models.curve(Kind::Search).sample_count(), 0);

    let mut succeeded = WorkTracker::new(work, now, models.clone());
    succeeded.record_phase(Kind::Search, 20.0, Duration::from_secs(2));
    succeeded.finish(now + Duration::from_secs(2), &mut models, true);
    assert_eq!(models.curve(Kind::Search).sample_count(), 1);
    assert_eq!(models.curve(Kind::Load).sample_count(), 0);
}

#[test]
fn a_single_read_sample_respects_read_exponent_bounds() {
    let mut curve = CostCurve::new(0.2, 1.0, (1.0, 3.5));
    curve.observe(100.0, 4.0);
    assert!((1.0..=3.5).contains(&curve.p));
    assert_eq!(curve.p, 1.0);
}

#[test]
fn constant_size_fit_is_a_bounded_moving_average() {
    let mut curve = CostCurve::new(1.0, 3.5, (0.0, 3.5));
    for seconds in [1.0, 3.0, 5.0] {
        curve.observe(7.0, seconds);
    }
    assert_eq!(curve.p, 0.0);
    assert!((curve.predict(7.0) - 3.0).abs() < 1e-12);
    for _ in 0..300 {
        curve.observe(7.0, 2.0);
    }
    assert!(curve.sample_count() <= 256);
}
