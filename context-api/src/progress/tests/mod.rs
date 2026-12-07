mod estimate;
mod tracker;

use std::{
    sync::{
        Arc,
        Mutex,
    },
    time::{
        Duration,
        Instant,
    },
};

use super::*;
use crate::{
    Command,
    Request,
    Session,
    SessionConfig,
    event::{
        Event,
        ReadPhase,
    },
    types::SavePolicy,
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

fn progress(
    input: usize,
    chars: usize,
    total: usize,
    request_chars: usize,
    request_total: usize,
    inputs: usize,
) -> Event {
    Event::ReadProgress {
        graph: "g".into(),
        request: None,
        input,
        chars,
        total,
        phase: Some(ReadPhase::Reading),
        label: Some(format!("in{input}")),
        inputs: Some(inputs),
        request_chars: Some(request_chars),
        request_total: Some(request_total),
    }
}

fn old(
    input: usize,
    chars: usize,
    total: usize,
) -> Event {
    Event::ReadProgress {
        graph: "g".into(),
        request: None,
        input,
        chars,
        total,
        phase: None,
        label: None,
        inputs: None,
        request_chars: None,
        request_total: None,
    }
}

fn saving(
    request_total: usize,
    inputs: usize,
) -> Event {
    Event::ReadProgress {
        graph: "g".into(),
        request: None,
        input: inputs - 1,
        chars: 0,
        total: 0,
        phase: Some(ReadPhase::Saving),
        label: None,
        inputs: Some(inputs),
        request_chars: Some(request_total),
        request_total: Some(request_total),
    }
}

fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}

#[test]
fn request_ids_never_repeat() {
    let ids: std::collections::HashSet<_> = (0..1000).map(|_| unique_request_id()).collect();
    assert_eq!(ids.len(), 1000);
    assert!(ids.iter().all(|id| id >> 32 == u64::from(std::process::id())));
}

/// `plan_read` matches the events of a session read by index: labels and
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
        let session = Session::new(SessionConfig::new(dir.path()));
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let response = session.execute_observed(
            Request::new(Command::Read {
                graph: "g".into(),
                inputs: inputs.clone(),
                split,
                create: true,
                save: SavePolicy::Auto,
                steps: false,
            }),
            Arc::new(move |event: &Event| sink.lock().unwrap().push(event.clone())),
        );
        let report = match response.into_result().unwrap() {
            crate::CommandResult::Read(report) => report,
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
