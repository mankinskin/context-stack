use super::*;
use context_telemetry::Signal;
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};

#[test]
fn queries_during_a_read_see_a_valid_graph() {
    let f = fixture();
    f.run(
        Caller::Anonymous,
        Command::New {
            graph: "g".into(),
            overwrite: false,
        },
    )
    .unwrap();
    let (a, _) = f.tenant("a");
    let (b, _) = f.tenant("b");
    let corpus = context_trace::positioned::fixtures::fixture_graphs()
        .into_iter()
        .find(|fixture| fixture.name == "linear_multiple")
        .unwrap()
        .corpus;
    // Atom-sized lines keep every partial commit retention-valid.
    let atoms: Vec<String> = corpus
        .iter()
        .flat_map(|line| line.chars().map(|atom| atom.to_string()))
        .collect();
    let first_line = atoms[0].clone();
    let text = (0..300)
        .map(|index| atoms[index % atoms.len()].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let stepper = stepper();
    let done = Arc::new(AtomicBool::new(false));

    thread::scope(|scope| {
        let _release = stepper.release_on_drop();
        let reader_done = done.clone();
        let host = &f.host;
        let options = stepper.opts();
        let reading = scope.spawn(move || {
            let started = Instant::now();
            let result = host.execute(
                Caller::Tenant(a),
                Request::with_id(
                    1,
                    Command::Read {
                        graph: "g".into(),
                        inputs: vec![Input::Text { text, label: None }],
                        split: Split::Lines,
                        create: false,
                        save: SavePolicy::Defer,
                        steps: false,
                    },
                ),
                &options,
            );
            let elapsed = started.elapsed();
            reader_done.store(true, Ordering::Release);
            (result.into_result(), elapsed)
        });

        assert!(matches!(
            stepper.next(),
            Event::ReadProgress {
                input: 0,
                chars: 0,
                ..
            }
        ));

        let (queries_tx, queries_rx) = mpsc::channel();
        let query_done = done.clone();
        let fixture = &f;
        let querying = scope.spawn(move || {
            let mut found = false;
            let mut count = 0;
            while !query_done.load(Ordering::Acquire) {
                let CommandResult::Validation(report) = fixture
                    .run(Caller::Tenant(b), Command::Validate { graph: "g".into() })
                    .unwrap()
                else {
                    panic!("validate returned the wrong result");
                };
                assert!(report.valid, "{report:?}");
                assert!(report.errors.is_empty(), "{report:?}");
                assert!(report.retention_violations.is_empty(), "{report:?}");

                let CommandResult::Search(result) = fixture
                    .run(
                        Caller::Tenant(b),
                        Command::Search {
                            graph: "g".into(),
                            query: first_line.clone(),
                            view: Default::default(),
                            limits: Default::default(),
                        },
                    )
                    .unwrap()
                else {
                    panic!("search returned the wrong result");
                };
                if matches!(result.outcome, context_api::types::SearchOutcome::Vertex { .. }) {
                    found = true;
                } else {
                    assert!(!found, "line 1 disappeared: {result:?}");
                }
                count += 1;
                let _ = queries_tx.send((count, found));
            }
            assert!(found, "line 1 was never found as a vertex");
            count
        });

        let (mut count, found) = queries_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("queries should run before the first line is read");
        assert!(!found, "line 1 should not exist before A reads it");
        stepper.step_to_input(1);
        let mut found_at = None;
        while found_at.is_none_or(|first| count < first + 2) {
            let (next_count, found) = queries_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("queries should run while the read is paused");
            count = next_count;
            if found {
                found_at.get_or_insert(count);
            }
        }
        stepper.finish();

        let (result, elapsed) = reading.join().unwrap();
        result.unwrap();
        assert!(elapsed < Duration::from_secs(1), "read took {elapsed:?}");
        assert!(querying.join().unwrap() >= 3);
    });
}

#[test]
#[ignore = "Multi-character roots are not published to GraphMeta until the full read_set returns; Validate reports retention violations."]
fn concurrent_real_fixture_lines_expose_unpublished_inputs() {
    let f = fixture();
    f.run(
        Caller::Anonymous,
        Command::New {
            graph: "g".into(),
            overwrite: false,
        },
    )
    .unwrap();
    let (a, _) = f.tenant("a");
    let (b, _) = f.tenant("b");
    let corpus = context_trace::positioned::fixtures::fixture_graphs()
        .into_iter()
        .find(|fixture| fixture.name == "linear_multiple")
        .unwrap()
        .corpus;
    let lines: Vec<String> = (0..300)
        .map(|index| corpus[index % corpus.len()].clone())
        .collect();
    let first_line = lines[0].clone();
    let text = lines.join("\n");
    let stepper = stepper();
    let done = Arc::new(AtomicBool::new(false));

    thread::scope(|scope| {
        let _release = stepper.release_on_drop();
        let reader_done = done.clone();
        let host = &f.host;
        let options = stepper.opts();
        let reading = scope.spawn(move || {
            let started = Instant::now();
            let result = host.execute(
                Caller::Tenant(a),
                Request::with_id(
                    1,
                    Command::Read {
                        graph: "g".into(),
                        inputs: vec![Input::Text {
                            text,
                            label: None,
                        }],
                        split: Split::Lines,
                        create: false,
                        save: SavePolicy::Defer,
                        steps: false,
                    },
                ),
                &options,
            );
            let elapsed = started.elapsed();
            reader_done.store(true, Ordering::Release);
            (result.into_result(), elapsed)
        });

        assert!(matches!(
            stepper.next(),
            Event::ReadProgress {
                input: 0,
                chars: 0,
                ..
            }
        ));
        stepper.step_to_input(1);

        let mut first_report = None;
        let mut found = false;
        let mut inspect = || {
            let (report, outcome) = validate_and_search(&f, b, &first_line);
            if first_report.is_none()
                && (!report.errors.is_empty() || !report.retention_violations.is_empty())
            {
                first_report = Some(report.clone());
            }
            assert!(report.errors.is_empty(), "{report:?}");
            if matches!(outcome, context_api::types::SearchOutcome::Vertex { .. }) {
                found = true;
            } else {
                assert!(!found, "line 1 disappeared: {outcome:?}");
            }
        };

        for _ in 0..3 {
            inspect();
        }
        stepper.finish();
        while !done.load(Ordering::Acquire) {
            inspect();
        }
        drop(inspect);
        assert!(found, "line 1 should be found after its read.done");

        let (result, elapsed) = reading.join().unwrap();
        result.unwrap();
        assert!(elapsed < Duration::from_secs(1), "read took {elapsed:?}");

        f.run(
            Caller::Anonymous,
            Command::New {
                graph: "serial_batch".into(),
                overwrite: false,
            },
        )
        .unwrap();
        let done_reports = Arc::new(Mutex::new(Vec::new()));
        // Validate synchronously on each done signal, without another thread.
        let span = context_telemetry::test::span("validate_at_read_done");
        let sink = context_telemetry::from_fn({
            let host = f.host.clone();
            let reports = done_reports.clone();
            move |record| {
                let Some(done) = context_read::ReadDone::decode(record) else {
                    return;
                };
                let CommandResult::Validation(report) = host
                    .execute(
                        Caller::Tenant(b),
                        Request::new(Command::Validate {
                            graph: "serial_batch".into(),
                        }),
                        &ExecOptions::default(),
                    )
                    .into_result()
                    .unwrap()
                else {
                    panic!("validate returned the wrong result");
                };
                reports.lock().unwrap().push((done.sequence, report));
            }
        });
        context_telemetry::attach(
            span.span(),
            context_telemetry::Interest::signal::<context_read::ReadDone>(),
            Arc::new(sink),
        )
        .unwrap();
        f.run(
            Caller::Anonymous,
            Command::Read {
                graph: "serial_batch".into(),
                inputs: vec![Input::Text {
                    text: lines.join("\n"),
                    label: None,
                }],
                split: Split::Lines,
                create: false,
                save: SavePolicy::Defer,
                steps: false,
            },
        )
        .unwrap();
        drop(span);
        let done_reports = done_reports.lock().unwrap();
        assert_eq!(done_reports.len(), lines.len());
        assert!(done_reports.iter().all(|(_, report)| report.errors.is_empty()));
        let first_done = &done_reports[0].1;
        assert_eq!(first_done.retention_violations.len(), 1, "{first_done:?}");
        let first_violation = &first_done.retention_violations[0];
        assert_eq!(
            (first_violation.index, first_violation.width, first_violation.label.as_str()),
            (3, 3, "abc")
        );
        drop(done_reports);

        f.run(
            Caller::Anonymous,
            Command::New {
                graph: "serial".into(),
                overwrite: false,
            },
        )
        .unwrap();
        // One sequence per request lets Validate run immediately after read.done.
        for line in &lines {
            f.run(
                Caller::Anonymous,
                Command::Read {
                    graph: "serial".into(),
                    inputs: vec![Input::Text {
                        text: line.clone(),
                        label: None,
                    }],
                    split: Split::Lines,
                    create: false,
                    save: SavePolicy::Defer,
                    steps: false,
                },
            )
            .unwrap();
            let CommandResult::Validation(report) = f
                .run(Caller::Anonymous, Command::Validate { graph: "serial".into() })
                .unwrap()
            else {
                panic!("validate returned the wrong result");
            };
            assert!(report.valid, "{report:?}");
            assert!(report.errors.is_empty(), "{report:?}");
            assert!(report.retention_violations.is_empty(), "{report:?}");
        }

        let first_report = first_report.expect("an in-flight report should be recorded");
        assert!(
            first_report.retention_violations.is_empty(),
            "first in-flight report after a completed sequence: {first_report:?}"
        );
    });
}

fn validate_and_search(
    fixture: &Fixture,
    tenant: TenantId,
    query: &str,
) -> (
    context_api::types::ValidationReport,
    context_api::types::SearchOutcome,
) {
    let CommandResult::Validation(report) = fixture
        .run(Caller::Tenant(tenant), Command::Validate { graph: "g".into() })
        .unwrap()
    else {
        panic!("validate returned the wrong result");
    };
    let CommandResult::Search(result) = fixture
        .run(
            Caller::Tenant(tenant),
            Command::Search {
                graph: "g".into(),
                query: query.into(),
                view: Default::default(),
                limits: Default::default(),
            },
        )
        .unwrap()
    else {
        panic!("search returned the wrong result");
    };
    (report, result.outcome)
}
