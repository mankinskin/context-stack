//! The progress plan of a read against the events of a session read.

use std::sync::{
    Arc,
    Mutex,
};

use context_api::{
    Command,
    Request,
    event::{
        Event,
        ReadPhase,
    },
    progress::plan_read,
    types::{
        Input,
        SavePolicy,
        Split,
    },
};

use crate::{
    Caller,
    ExecOptions,
    GraphsConfig,
    Host,
    HostConfig,
};

fn text(
    text: &str,
    label: &str,
) -> Input {
    Input::Text {
        text: text.into(),
        label: Some(label.into()),
    }
}

/// `plan_read` matches the events of a host read by index: labels and
/// totals of read items, labels of skipped (empty) ones.
#[test]
fn plan_equals_session_items() {
    let cases: Vec<(Vec<Input>, Split)> = vec![
        (vec![text("abcab", "a"), text("", "empty"), text("xyx", "b")], Split::None),
        (vec![text("ab\n\n  \ncd\nef\n", "f"), text("gh", "g")], Split::Lines),
        (vec![text("ab\ncd\n\n\nef\n\ngh", "p")], Split::Paragraphs),
        (vec![text("äöü€ä\nöx", "u"), Input::Text { text: "ğğa".into(), label: None }], Split::Lines),
    ];
    for (inputs, split) in cases {
        let plan = plan_read(&inputs, split).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let host = Host::new(GraphsConfig::new(dir.path()), HostConfig::this_process());
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let opts = ExecOptions {
            on_event: Some(Arc::new(move |event: &Event| sink.lock().unwrap().push(event.clone()))),
            ..Default::default()
        };
        let response = host.execute(
            Caller::Anonymous,
            Request::new(Command::Read {
                graph: "g".into(),
                inputs: inputs.clone(),
                split,
                create: true,
                save: SavePolicy::Auto,
                steps: false,
            }),
            &opts,
        );
        let report = match response.into_result().unwrap() {
            context_api::CommandResult::Read(report) => report,
            other => panic!("{other:?}"),
        };
        let mut seen = vec![None; plan.len()];
        for event in events.lock().unwrap().iter() {
            let Event::ReadProgress { input, total, label, inputs, request_total, phase, .. } = event else {
                continue;
            };
            assert_eq!(*inputs, Some(plan.len()));
            assert_eq!(*request_total, Some(plan.total_chars()));
            if *phase == Some(ReadPhase::Reading) {
                seen[*input] = Some((label.clone().unwrap(), *total));
            }
        }
        for (index, planned) in plan.inputs.iter().enumerate() {
            match &seen[index] {
                Some(seen) => assert_eq!(seen, &(planned.label.clone(), planned.chars)),
                None => {
                    assert_eq!(planned.chars, 0);
                    assert!(report.skipped.contains(&planned.label));
                },
            }
        }
        let read: Vec<_> = plan.inputs.iter().filter(|input| input.chars > 0).collect();
        assert_eq!(read.len(), report.inputs.len());
        for (planned, reported) in read.iter().zip(&report.inputs) {
            assert_eq!((&planned.label, planned.chars), (&reported.label, reported.chars));
        }
    }
    assert_eq!(plan_read(&[Input::File { path: "x".into() }], Split::None), None);
}
