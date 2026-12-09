use super::super::{
    Kind,
    Models,
    Work,
    WorkContext,
};
use context_api::{
    command::Command,
    types::{
        Input,
        SavePolicy,
    },
};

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
fn new_graph_save_estimate_scales_with_input_chars() {
    for create in [true, false] {
        let build = |chars: usize, graph_bytes| {
            let inputs = vec![Input::Text {
                text: "é".repeat(chars),
                label: None,
            }];
            Work::for_command_with_context(
                &command(create, inputs, SavePolicy::Now),
                WorkContext {
                    graph_bytes,
                    ..WorkContext::default()
                },
            )
        };
        let small = save_size(&build(100, None));
        let large = save_size(&build(200, None));
        assert!(small.is_finite() && small > 0.0 && small < large);
        assert!((large / small - 2.0).abs() < 1e-10);
        if create {
            assert_eq!(save_size(&build(200, Some(4_321))), large);
            assert_eq!(save_size(&build(200, Some(0))), large);
        } else {
            assert_eq!(save_size(&build(200, Some(4_321))), 4_321.0);
            assert_eq!(save_size(&build(200, Some(0))), 0.0);
        }
        let huge = build(1 << 20, None);
        assert!(save_size(&huge).is_finite());
        assert!(huge.estimate(&Models::default()).as_secs_f64().is_finite());
        assert_eq!(
            save_size(&build(0, None)),
            save_size(&Work::for_command_with_context(
                &command(create, vec![], SavePolicy::Now),
                WorkContext::default()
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
