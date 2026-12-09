use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;
use crate::{
    host::work_tracker::WorkTracker,
    work::{
        Event,
        Kind,
        Models,
        Sample,
        Work,
        WorkContext,
    },
};
use context_api::command::Command;
use context_api::types::SavePolicy;

#[test]
fn actual_split_progress_refines_tracker_for_mixed_sources() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    let file_text = "z".repeat(150_000);
    fs::write(&path, &file_text).unwrap();
    // The UTF-8 character crosses the first copy-chunk boundary.
    let text = format!("{}é{}", "a".repeat(65_535), "b".repeat(85_000));
    let inputs = vec![
        Input::Text {
            text: text.clone(),
            label: None,
        },
        Input::File {
            path: path.display().to_string(),
        },
        Input::Text {
            text: "tail".into(),
            label: None,
        },
    ];
    let command = Command::Read {
        graph: "g".into(),
        inputs: inputs.clone(),
        split: Split::None,
        create: false,
        save: SavePolicy::Defer,
        steps: false,
    };
    let work = Work::for_command_with_context(
        &command,
        WorkContext {
            graph_loaded: true,
            file_input_sizes: vec![10],
            ..WorkContext::default()
        },
    );
    let mut models = Models::default();
    models.train(Sample::new(Kind::Resolve, 100_000.0, Duration::from_secs(100)));
    let start = Instant::now();
    let mut tracker = WorkTracker::new(work, start, models);
    tracker.update(Event::Read(&ReadSignal::Resolving), start);
    let initial = tracker.remaining(start);
    let signals = Arc::new(Mutex::new(Vec::new()));
    let captured = signals.clone();
    let sink: SignalSink = Arc::new(move |signal| captured.lock().unwrap().push(signal.clone()));
    let (items, bytes) = resolve_inputs_with_interval(
        inputs,
        Split::None,
        Some(dir.path()),
        Some(&sink),
        Duration::ZERO,
    )
    .unwrap();
    assert_eq!(
        items
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        [text.as_str(), file_text.as_str(), "tail"]
    );
    assert_eq!(bytes, (text.len() + file_text.len() + 4) as u64);

    let signals = signals.lock().unwrap();
    let mut previous = [0; 3];
    let mut first_actual_progress = None;
    let mut saw_file_size = false;
    let mut saw_file_read_before_split = false;
    for (n, signal) in signals.iter().enumerate() {
        let ReadSignal::ResolutionProgress {
            input,
            completed,
            size,
            copied,
        } = signal
        else {
            panic!("{signal:?}")
        };
        assert!(*copied <= *size);
        assert!(*copied >= previous[*input]);
        previous[*input] = *copied;
        if *input == 1 {
            assert_eq!(
                (*completed, *size),
                (text.len() as u64, file_text.len() as u64)
            );
            saw_file_size = true;
            saw_file_read_before_split |= *copied == file_text.len() as u64 / 2;
        }
        tracker.update(Event::Read(signal), start + Duration::from_secs(n as u64));
        if *input == 0 && *copied >= 65_535 && first_actual_progress.is_none() {
            first_actual_progress = Some(tracker.remaining(start + Duration::from_secs(n as u64)));
        }
    }
    assert!(saw_file_size);
    assert!(saw_file_read_before_split);
    assert!(first_actual_progress.unwrap() < initial);
    assert_eq!(previous, [text.len() as u64, file_text.len() as u64, 4]);
}

#[test]
fn split_boundaries_and_empty_inputs_only_credit_processed_bytes() {
    for split in [Split::None, Split::Lines, Split::Paragraphs] {
        let inputs = vec![
            Input::Text {
                text: "\r\n \nα\r\nβ\n\nγ\n".into(),
                label: None,
            },
            Input::Text {
                text: "\n \r\n".into(),
                label: None,
            },
            Input::Text {
                text: String::new(),
                label: None,
            },
        ];
        let expected = resolve_inputs(inputs.clone(), split, None).unwrap();
        let signals = Arc::new(Mutex::new(Vec::new()));
        let captured = signals.clone();
        let sink: SignalSink =
            Arc::new(move |signal| captured.lock().unwrap().push(signal.clone()));
        let (actual, total) =
            resolve_inputs_with_interval(inputs.clone(), split, None, Some(&sink), Duration::ZERO)
                .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(
            total,
            inputs
                .iter()
                .map(|input| match input {
                    Input::Text { text, .. } => text.len() as u64,
                    _ => 0,
                })
                .sum::<u64>()
        );
        let signals = signals.lock().unwrap();
        for signal in signals.iter() {
            let ReadSignal::ResolutionProgress {
                input,
                completed,
                size,
                copied,
            } = signal
            else {
                panic!("{signal:?}")
            };
            let Input::Text { text, .. } = &inputs[*input] else {
                unreachable!()
            };
            assert_eq!(*size, text.len() as u64);
            assert!(*copied <= *size);
            assert_eq!(
                *completed,
                inputs[..*input]
                    .iter()
                    .map(|input| match input {
                        Input::Text { text, .. } => text.len() as u64,
                        _ => 0,
                    })
                    .sum::<u64>()
            );
        }
        if !matches!(split, Split::None) {
            let blank: Vec<_> = signals
                .iter()
                .filter(|s| matches!(s, ReadSignal::ResolutionProgress { input: 1, .. }))
                .collect();
            assert!(matches!(
                blank[0],
                ReadSignal::ResolutionProgress { copied: 0, .. }
            ));
            assert!(matches!(
                blank[1],
                ReadSignal::ResolutionProgress { copied: 4, .. }
            ));
        }
    }
}

#[test]
fn many_items_and_sources_do_not_bypass_the_time_throttle() {
    let signals = Arc::new(Mutex::new(Vec::new()));
    let captured = signals.clone();
    let sink: SignalSink = Arc::new(move |signal| captured.lock().unwrap().push(signal.clone()));
    let inputs = vec![
        Input::Text {
            text: "a\n".repeat(100_000),
            label: None,
        },
        Input::Text {
            text: String::new(),
            label: None,
        },
    ];
    let (items, _) = resolve_inputs_with_interval(
        inputs,
        Split::Lines,
        None,
        Some(&sink),
        Duration::from_secs(3600),
    )
    .unwrap();
    assert_eq!(items.len(), 100_000);
    assert!(signals.lock().unwrap().is_empty());
}

#[test]
fn empty_files_and_text_do_not_create_resolution_work() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty");
    fs::write(&path, []).unwrap();
    let inputs = vec![
        Input::File {
            path: path.display().to_string(),
        },
        Input::Text {
            text: String::new(),
            label: None,
        },
    ];
    for (split, count) in [(Split::None, 2), (Split::Lines, 0)] {
        let signals = Arc::new(Mutex::new(Vec::new()));
        let captured = signals.clone();
        let sink: SignalSink =
            Arc::new(move |signal| captured.lock().unwrap().push(signal.clone()));
        let (items, bytes) = resolve_inputs_with_interval(
            inputs.clone(),
            split,
            Some(dir.path()),
            Some(&sink),
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!((items.len(), bytes), (count, 0));
        assert!(signals.lock().unwrap().iter().all(|signal| matches!(
            signal,
            ReadSignal::ResolutionProgress {
                completed: 0,
                size: 0,
                copied: 0,
                ..
            }
        )));
    }
}

fn mixed_inputs(dir: &Path) -> Vec<Input> {
    let path = dir.join("file");
    fs::write(&path, "alpha\nβ\n\n  \ngamma\ndelta\r\n\r\nz").unwrap();
    vec![
        Input::Text {
            text: "one\n\n two\nthree\n\n\nfour é".into(),
            label: Some("t".into()),
        },
        Input::File {
            path: path.display().to_string(),
        },
        Input::Text {
            text: "\n \n".into(),
            label: None,
        },
    ]
}

fn collect_signals(sink_signals: &Arc<Mutex<Vec<ReadSignal>>>) -> SignalSink {
    let captured = sink_signals.clone();
    Arc::new(move |signal| captured.lock().unwrap().push(signal.clone()))
}

#[test]
fn items_are_identical_with_and_without_a_signal_sink() {
    let dir = tempfile::tempdir().unwrap();
    for split in [Split::None, Split::Lines, Split::Paragraphs] {
        let inputs = mixed_inputs(dir.path());
        let (plain, plain_bytes) =
            resolve_inputs_counted(inputs.clone(), split, Some(dir.path()), None).unwrap();
        let signals = Arc::new(Mutex::new(Vec::new()));
        let sink = collect_signals(&signals);
        let (observed, observed_bytes) = resolve_inputs_with_interval(
            inputs,
            split,
            Some(dir.path()),
            Some(&sink),
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(plain, observed);
        assert_eq!(plain_bytes, observed_bytes);
        assert!(!signals.lock().unwrap().is_empty());
    }
}

#[test]
fn progress_is_monotone_per_input_and_ends_at_its_size() {
    let dir = tempfile::tempdir().unwrap();
    for split in [Split::None, Split::Lines, Split::Paragraphs] {
        let signals = Arc::new(Mutex::new(Vec::new()));
        let sink = collect_signals(&signals);
        resolve_inputs_with_interval(
            mixed_inputs(dir.path()),
            split,
            Some(dir.path()),
            Some(&sink),
            Duration::ZERO,
        )
        .unwrap();
        let mut last = [None; 3];
        for signal in signals.lock().unwrap().iter() {
            let ReadSignal::ResolutionProgress {
                input,
                size,
                copied,
                ..
            } = *signal
            else {
                panic!("{signal:?}")
            };
            assert!(copied <= size);
            assert!(last[input].is_none_or(|(_, previous)| copied >= previous));
            last[input] = Some((size, copied));
        }
        for (size, copied) in last.map(Option::unwrap) {
            assert_eq!(copied, size);
        }
    }
}
