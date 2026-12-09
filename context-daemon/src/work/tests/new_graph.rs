use super::super::{
    Kind,
    Models,
    Work,
    WorkContext,
};
use super::signal;
use crate::host::work_tracker::WorkTracker;
use crate::ops::read::ReadSignal;
use context_api::{
    command::Command,
    types::{
        Input,
        SavePolicy,
    },
};
use std::time::Instant;

fn command(create: bool, inputs: Vec<Input>, save: SavePolicy) -> Command {
    if create {
        Command::Create {
            graph: "g".into(),
            inputs,
            split: Default::default(),
            overwrite: true,
        }
    } else {
        Command::Read {
            graph: "g".into(),
            inputs,
            split: Default::default(),
            create: true,
            save,
            steps: false,
        }
    }
}

fn save_size(work: &Work) -> f64 {
    work.phases
        .iter()
        .find(|phase| phase.kind == Kind::Save)
        .unwrap()
        .sample_size()
}

#[test]
fn new_graph_save_estimate_scales_with_text_and_file_bytes() {
    for create in [true, false] {
        let inputs = vec![
            Input::Text {
                text: "éx".into(),
                label: None,
            },
            Input::File { path: "f".into() },
        ];
        let build = |file_bytes, graph_bytes| {
            Work::for_command_with_context(
                &command(create, inputs.clone(), SavePolicy::Now),
                WorkContext {
                    graph_bytes,
                    file_input_sizes: vec![file_bytes],
                    ..WorkContext::default()
                },
            )
        };
        let small = save_size(&build(97, None));
        let large = save_size(&build(197, None));
        assert!(small.is_finite() && small > 0.0 && small < large);
        assert!((large / small - 2.0).abs() < 1e-10);
        if create {
            assert_eq!(save_size(&build(197, Some(4_321))), large);
            assert_eq!(save_size(&build(197, Some(0))), large);
        } else {
            assert_eq!(save_size(&build(197, Some(4_321))), 4_321.0);
            assert_eq!(save_size(&build(197, Some(0))), 0.0);
        }
        let huge = build(u64::MAX, None);
        assert!(save_size(&huge).is_finite());
        assert!(huge.estimate(&Models::default()).as_secs_f64().is_finite());
        assert_eq!(
            save_size(&build(0, None)),
            save_size(&Work::for_command_with_context(
                &command(create, vec![], SavePolicy::Now),
                WorkContext::default()
            ))
        );
        assert_eq!(
            save_size(&build(0, None)),
            save_size(&Work::for_command_with_context(
                &command(
                    create,
                    vec![Input::Text {
                        text: String::new(),
                        label: None
                    }],
                    SavePolicy::Now
                ),
                WorkContext::default(),
            ))
        );
        assert!(
            !Work::for_command_with_context(
                &command(false, vec![], SavePolicy::Defer),
                WorkContext::default()
            )
            .phases
            .iter()
            .any(|phase| phase.kind == Kind::Save)
        );
    }
}

#[test]
fn resolved_actual_file_bytes_refine_only_new_graph_save_work() {
    for existing in [false, true] {
        let command = command(
            false,
            vec![Input::File { path: "f".into() }],
            SavePolicy::Now,
        );
        let work = Work::for_command_with_context(
            &command,
            WorkContext {
                graph_bytes: existing.then_some(8_000),
                file_input_sizes: vec![100],
                ..WorkContext::default()
            },
        );
        let now = Instant::now();
        let save = work.phases.len() - 1;
        let initial = save_size(&work);
        let mut tracker = WorkTracker::new(work, now, Models::default());
        tracker.load_ready(None, now);
        signal(&mut tracker, &ReadSignal::Resolving, now);
        signal(&mut tracker, &ReadSignal::Resolved { bytes: 200 }, now);
        let resolved = tracker.phase_size(save).unwrap();
        if existing {
            assert_eq!(resolved, initial);
        } else {
            assert!((resolved / initial - 2.0).abs() < 1e-10);
        }
    }
}
