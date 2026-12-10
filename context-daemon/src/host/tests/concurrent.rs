use super::*;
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

        // The read is held after the first line: its root is committed but
        // not recorded, and the host reports it as pending.
        let mut found = false;
        let mut pending = Vec::new();
        for _ in 0..3 {
            let (report, outcome) = validate_and_search(&f, b, &first_line);
            assert!(report.valid, "{report:?}");
            assert_eq!(report.pending_inputs.len(), 1, "{report:?}");
            pending = report.pending_inputs;
            found |= matches!(outcome, context_api::types::SearchOutcome::Vertex { .. });
        }
        assert!(found, "line 1 should be found after its read.done");
        stepper.finish();
        while !done.load(Ordering::Acquire) {
            let (report, _) = validate_and_search(&f, b, &first_line);
            assert!(report.valid, "{report:?}");
        }

        let (result, elapsed) = reading.join().unwrap();
        result.unwrap();
        assert!(elapsed < Duration::from_secs(1), "read took {elapsed:?}");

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

        let (report, _) = validate_and_search(&f, b, &first_line);
        assert!(report.valid && report.pending_inputs.is_empty(), "{report:?}");
        let recorded = input_tokens(&f, b);
        assert!(recorded.contains(&pending[0]), "{pending:?} not in {recorded:?}");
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

fn input_tokens(
    fixture: &Fixture,
    tenant: TenantId,
) -> Vec<usize> {
    let CommandResult::Inputs(list) = fixture
        .run(
            Caller::Tenant(tenant),
            Command::Inputs {
                graph: "g".into(),
                limits: Default::default(),
            },
        )
        .unwrap()
    else {
        panic!("inputs returned the wrong result");
    };
    assert!(list.pending.is_empty(), "{list:?}");
    list.items.iter().map(|input| input.token).collect()
}

#[test]
fn validate_after_a_read_sees_the_pending_inputs_as_recorded() {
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
    let stepper = stepper();
    thread::scope(|scope| {
        let _release = stepper.release_on_drop();
        let host = &f.host;
        let options = stepper.opts();
        let reading = scope.spawn(move || {
            host.execute(
                Caller::Tenant(a),
                Request::with_id(
                    1,
                    Command::Read {
                        graph: "g".into(),
                        inputs: vec![Input::Text {
                            text: "ab\ncd\nef".into(),
                            label: None,
                        }],
                        split: Split::Lines,
                        create: false,
                        save: SavePolicy::Defer,
                        steps: false,
                    },
                ),
                &options,
            )
            .into_result()
        });
        stepper.next();
        stepper.step_to_input(2);
        let (report, _) = validate_and_search(&f, b, "ab");
        assert!(report.valid, "{report:?}");
        let mut pending = report.pending_inputs;
        assert_eq!(pending.len(), 2, "{pending:?}");
        let CommandResult::Graph(info) = f
            .run(Caller::Tenant(b), Command::Info { graph: "g".into() })
            .unwrap()
        else {
            panic!("info returned the wrong result");
        };
        assert_eq!((info.input_count, info.pending_inputs), (0, 2));

        stepper.finish();
        reading.join().unwrap().unwrap();
        let (report, _) = validate_and_search(&f, b, "ab");
        assert!(report.valid && report.pending_inputs.is_empty(), "{report:?}");
        let mut recorded = input_tokens(&f, b);
        recorded.truncate(2);
        recorded.sort();
        pending.sort();
        assert_eq!(recorded, pending);
    });
}
