use std::time::{Duration, Instant};

use context_api::{
    command::Command,
    types::{
        Input,
        SavePolicy,
    },
};

use super::super::{
    Kind,
    Models,
    Phase,
    Work,
    WorkContext,
    WorkTracker,
};
use crate::ops::read::ReadSignal;

fn command(create: bool, inputs: Vec<Input>) -> Command {
    if create {
        Command::Create {
            graph: "g".into(),
            inputs,
            split: Default::default(),
            overwrite: false,
        }
    } else {
        Command::Read {
            graph: "g".into(),
            inputs,
            split: Default::default(),
            create: false,
            save: SavePolicy::Defer,
            steps: false,
        }
    }
}

#[test]
fn resolution_is_byte_sized_and_precedes_actual_create_and_read() {
    for create in [false, true] {
        let inputs = vec![
            Input::Text {
                text: "éé".into(),
                label: None,
            },
            Input::File { path: "f".into() },
        ];
        let work = Work::for_command_with_context(
            &command(create, inputs),
            WorkContext {
                graph_loaded: !create,
                graph_bytes: Some(100),
                file_input_sizes: vec![10],
                ..WorkContext::default()
            },
        );
        assert_eq!(work.phases[0].kind, Kind::Resolve);
        assert_eq!(work.phases[0].sample_size(), 14.0);
        assert_eq!(
            work.phases[1].kind,
            if create { Kind::Create } else { Kind::Read }
        );
        if create {
            assert_eq!(work.phases[2].kind, Kind::Read);
            assert_eq!(work.phases[3].kind, Kind::Save);
        }

        let mut models = Models::default();
        models.observe(Kind::Resolve, 14.0, 14.0);
        models.observe(Kind::Read, 1.0, 1.0);
        let start = Instant::now();
        let mut tracker = WorkTracker::new(work, start, models.clone());
        tracker.signal(&ReadSignal::Resolving, start, &mut models);
        let later = start + Duration::from_secs(30);
        let pending = tracker.remaining(later);
        assert_eq!(tracker.remaining(later + Duration::from_secs(50)), pending);
        assert!(pending >= Duration::from_secs(12));
        tracker.signal(&ReadSignal::Resolved { bytes: 16 }, later, &mut models);
        if create {
            assert_eq!(tracker.current_phase(), Some(Phase::Running));
            tracker.signal(
                &ReadSignal::Created,
                later + Duration::from_secs(3),
                &mut models,
            );
        }
        let read_start = later + Duration::from_secs(3);
        assert_eq!(tracker.current_phase(), Some(Phase::Reading));
        let before_items = tracker.remaining(read_start);
        assert_eq!(
            tracker.remaining(read_start + Duration::from_secs(20)),
            before_items
        );
        tracker.signal(
            &ReadSignal::Items {
                items: vec![("a".into(), 2), ("empty".into(), 0), ("b".into(), 3)],
            },
            read_start,
            &mut models,
        );
        let actual = tracker.remaining(read_start);
        assert_eq!(
            tracker.remaining(read_start + Duration::from_secs(20)),
            actual
        );
        tracker.signal(
            &ReadSignal::Item { index: 0 },
            read_start + Duration::from_secs(20),
            &mut models,
        );
        assert_eq!(
            tracker.remaining(read_start + Duration::from_secs(21)),
            actual - Duration::from_secs(1)
        );
        tracker.signal(
            &ReadSignal::Chars { done: 2 },
            read_start + Duration::from_secs(22),
            &mut models,
        );
        tracker.signal(
            &ReadSignal::Item { index: 2 },
            read_start + Duration::from_secs(22),
            &mut models,
        );
        tracker.signal(
            &ReadSignal::Chars { done: 5 },
            read_start + Duration::from_secs(25),
            &mut models,
        );
        if create {
            tracker.signal(
                &ReadSignal::Saving,
                read_start + Duration::from_secs(25),
                &mut models,
            );
        }
        let mut learned = Models::default();
        tracker.finish(read_start + Duration::from_secs(25), &mut learned, true);
        assert_eq!(learned.sample_count(Kind::Resolve), 1);
        assert_eq!(learned.sample_count(Kind::Create), usize::from(create));
        assert_eq!(learned.sample_count(Kind::Read), 2);
        assert!((learned.curve(Kind::Resolve).predict(16.0) - 30.0).abs() < 1e-8);
    }
}

#[test]
fn empty_and_failed_resolutions_never_train() {
    for create in [false, true] {
        for inputs in [
            vec![],
            vec![Input::Text {
                text: String::new(),
                label: None,
            }],
            vec![Input::File {
                path: "empty".into(),
            }],
        ] {
            let file_input_sizes = if matches!(inputs.first(), Some(Input::File { .. })) {
                vec![0]
            } else {
                vec![]
            };
            let work = Work::for_command_with_context(
                &command(create, inputs),
                WorkContext {
                    graph_loaded: true,
                    file_input_sizes,
                    ..WorkContext::default()
                },
            );
            let start = Instant::now();
            let mut models = Models::default();
            let mut tracker = WorkTracker::new(work.clone(), start, models.clone());
            tracker.signal(&ReadSignal::Resolving, start, &mut models);
            tracker.signal(
                &ReadSignal::Resolved { bytes: 0 },
                start + Duration::from_secs(1),
                &mut models,
            );
            if create {
                tracker.signal(
                    &ReadSignal::Created,
                    start + Duration::from_secs(2),
                    &mut models,
                );
            }
            tracker.signal(
                &ReadSignal::Items { items: vec![] },
                start + Duration::from_secs(2),
                &mut models,
            );
            assert!(
                tracker
                    .remaining(start + Duration::from_secs(20))
                    .as_secs_f64()
                    .is_finite()
            );
            tracker.finish(start + Duration::from_secs(3), &mut models, true);
            assert_eq!(models.sample_count(Kind::Resolve), 0);
            assert_eq!(models.sample_count(Kind::Read), 0);

            let mut failed = WorkTracker::new(work, start, models.clone());
            failed.signal(&ReadSignal::Resolving, start, &mut models);
            failed.signal(
                &ReadSignal::ResolutionProgress { input: 0, completed: 0, size: 10, copied: 5 },
                start + Duration::from_millis(500),
                &mut models,
            );
            failed.signal(
                &ReadSignal::Resolved { bytes: 10 },
                start + Duration::from_secs(1),
                &mut models,
            );
            failed.finish(start + Duration::from_secs(2), &mut models, false);
            assert_eq!(models.sample_count(Kind::Resolve), 0);
        }
    }
}

#[test]
fn read_create_reconciliation_handles_cold_warm_and_missing_graphs() {
    let read = Command::Read {
        graph: "g".into(),
        inputs: vec![],
        split: Default::default(),
        create: true,
        save: SavePolicy::Now,
        steps: false,
    };
    let mut work = Work::for_command_with_context(&read, WorkContext::default());
    let kinds = |work: &Work| work.phases.iter().map(|phase| phase.kind).collect::<Vec<_>>();
    work.reconcile_read_create(false, Some(1_234));
    assert_eq!(kinds(&work), [Kind::Load, Kind::Resolve, Kind::Read, Kind::Save]);
    assert_eq!(work.phases[0].sample_size(), 1_234.0);
    assert_eq!(work.phases[3].sample_size(), 1_234.0);
    work.reconcile_read_create(true, Some(1_234));
    assert_eq!(kinds(&work), [Kind::Resolve, Kind::Read, Kind::Save]);
    work.reconcile_read_create(true, None);
    assert_eq!(kinds(&work), [Kind::Resolve, Kind::Read, Kind::Save]);
    work.reconcile_read_create(false, None);
    assert_eq!(kinds(&work), [Kind::Resolve, Kind::ReadCreate, Kind::Read, Kind::Save]);
    work.reconcile_read_create(false, None);
    assert_eq!(kinds(&work), [Kind::Resolve, Kind::ReadCreate, Kind::Read, Kind::Save]);
}
