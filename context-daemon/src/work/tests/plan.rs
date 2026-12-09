use std::time::Duration;

use super::super::model::{
    ReadInputSize,
    WorkSize,
};
use super::super::{
    Models,
    Phase,
    Work,
    WorkContext,
};
use context_api::{
    command::Command,
    types::{
        ImportData,
        Input,
        Limits,
    },
};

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
