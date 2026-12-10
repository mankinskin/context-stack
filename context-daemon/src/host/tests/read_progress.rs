use super::*;
use crate::graphs::SaveMode;

fn input(label: &str, text: &str) -> Input {
    Input::Text {
        label: Some(label.into()),
        text: text.into(),
    }
}

fn read(inputs: Vec<Input>, save: SavePolicy) -> Command {
    read_in("g", inputs, save)
}

fn read_in(graph: &str, inputs: Vec<Input>, save: SavePolicy) -> Command {
    Command::Read {
        graph: graph.into(),
        inputs,
        split: Split::None,
        create: true,
        save,
        steps: false,
    }
}

fn event(
    input: usize,
    chars: usize,
    total: usize,
    label: Option<&str>,
    inputs: usize,
    done: usize,
    all: usize,
    phase: ReadPhase,
) -> Event {
    Event::ReadProgress {
        graph: "g".into(),
        request: Some(7),
        input,
        chars,
        total,
        phase: Some(phase),
        label: label.map(str::to_string),
        inputs: Some(inputs),
        request_chars: Some(done),
        request_total: Some(all),
    }
}

#[test]
fn legacy_event_sequence_and_global_order() {
    let dir = tempfile::tempdir().unwrap();
    let global = Arc::new(Mutex::new(Vec::new()));
    let captured = global.clone();
    let mut config = HostConfig::this_process();
    config.events = Some(Arc::new(move |event| {
        captured.lock().unwrap().push(event.clone())
    }));
    let host = Host::new(GraphsConfig::new(dir.path()), config);
    let observed = Arc::new(Mutex::new(Vec::new()));
    let captured = observed.clone();
    let opts = ExecOptions {
        on_event: Some(Arc::new(move |event| {
            if matches!(event, Event::ReadProgress { .. }) {
                captured.lock().unwrap().push(event.clone());
            }
        })),
        ..Default::default()
    };
    host.execute(
        Caller::Anonymous,
        Request::with_id(
            7,
            read(
                vec![
                    input("a", "ä"),
                    input("empty", ""),
                    input("b", "x"),
                    input("tail", ""),
                ],
                SavePolicy::Now,
            ),
        ),
        &opts,
    )
    .into_result()
    .unwrap();
    let expected = vec![
        event(0, 0, 1, Some("a"), 4, 0, 2, ReadPhase::Reading),
        event(0, 1, 1, Some("a"), 4, 1, 2, ReadPhase::Reading),
        event(2, 0, 1, Some("b"), 4, 1, 2, ReadPhase::Reading),
        event(2, 1, 1, Some("b"), 4, 2, 2, ReadPhase::Reading),
        event(3, 0, 0, Some("tail"), 4, 2, 2, ReadPhase::Saving),
    ];
    assert_eq!(*observed.lock().unwrap(), expected);
    wait_for(&global, |events| events.iter().any(|event| matches!(event, Event::Saved { .. })));
    let global = global.lock().unwrap();
    let sequence: Vec<_> = global
        .iter()
        .filter_map(|event| match event {
            Event::ReadProgress {
                phase: Some(ReadPhase::Reading),
                ..
            } => Some("reading"),
            Event::GraphChanged { .. } => Some("changed"),
            Event::ReadProgress {
                phase: Some(ReadPhase::Saving),
                ..
            } => Some("saving"),
            Event::Saved { .. } => Some("saved"),
            _ => None,
        })
        .collect();
    assert_eq!(
        sequence,
        [
            "reading", "reading", "reading", "reading", "changed", "saving", "saved"
        ]
    );
    assert_eq!(
        global
            .iter()
            .filter(|e| matches!(e, Event::ReadProgress { .. }))
            .cloned()
            .collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn empty_items_save_preexisting_dirty_graph() {
    let f = fixture();
    f.host
        .execute(
            Caller::Anonymous,
            Request::new(read(vec![input("first", "x")], SavePolicy::Defer)),
            &ExecOptions::default(),
        )
        .into_result()
        .unwrap();
    for (items, label, count) in [
        (vec![input("empty", "")], Some("empty"), 1),
        (vec![], None, 0),
    ] {
        // Make the graph dirty before each empty read.
        f.host
            .execute(
                Caller::Anonymous,
                Request::new(read(vec![input("first", "x")], SavePolicy::Defer)),
                &ExecOptions::default(),
            )
            .into_result()
            .unwrap();
        let observed = Arc::new(Mutex::new(Vec::new()));
        let captured = observed.clone();
        let opts = ExecOptions {
            on_event: Some(Arc::new(move |event| {
                if matches!(event, Event::ReadProgress { .. }) {
                    captured.lock().unwrap().push(event.clone());
                }
            })),
            ..Default::default()
        };
        f.host
            .execute(
                Caller::Anonymous,
                Request::with_id(7, read(items, SavePolicy::Now)),
                &opts,
            )
            .into_result()
            .unwrap();
        assert_eq!(
            *observed.lock().unwrap(),
            [event(0, 0, 0, label, count, 0, 0, ReadPhase::Saving)]
        );
    }
}

fn recorder() -> (Arc<Mutex<Vec<Event>>>, EventSink) {
    let events: Arc<Mutex<Vec<Event>>> = Arc::default();
    let captured = events.clone();
    (events, Arc::new(move |event: &Event| captured.lock().unwrap().push(event.clone())))
}

fn wait_for(
    events: &Mutex<Vec<Event>>,
    predicate: impl Fn(&[Event]) -> bool,
) {
    let start = Instant::now();
    while !predicate(&events.lock().unwrap()) {
        assert!(start.elapsed() < TIMEOUT, "subscriber did not catch up");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn observed_events_belong_to_their_request() {
    let dir = tempfile::tempdir().unwrap();
    let (global, sink) = recorder();
    let mut config = HostConfig::this_process();
    config.events = Some(sink);
    let host = Host::new(GraphsConfig::new(dir.path()), config);
    let (observed, sink) = recorder();
    let opts = ExecOptions { on_event: Some(sink), ..Default::default() };
    let long = "abcdefghij".repeat(200);
    thread::scope(|scope| {
        scope.spawn(|| {
            let command = read_in("b", vec![input("b", &long)], SavePolicy::Auto);
            host.execute(Caller::Anonymous, Request::with_id(2, command), &ExecOptions::default())
                .into_result()
                .unwrap();
        });
        let command = read_in("a", vec![input("a", &long), input("z", "xyz")], SavePolicy::Auto);
        host.execute(Caller::Anonymous, Request::with_id(1, command), &opts)
            .into_result()
            .unwrap();
    });
    let seen: Vec<_> = observed.lock().unwrap().iter()
        .filter(|event| matches!(event, Event::ReadProgress { .. }))
        .cloned()
        .collect();
    assert!(seen.len() >= 4, "{seen:?}");
    for event in seen.iter() {
        assert!(
            matches!(event, Event::ReadProgress { graph, request: Some(1), .. } if graph == "a"),
            "{event:?}"
        );
    }
    wait_for(&global, |events| {
        ["a", "b"].iter().all(|name| events.iter().any(|event| {
            matches!(event, Event::Saved { graph, .. } if graph == name)
        }))
    });
    let global = global.lock().unwrap();
    assert!(global.iter().any(|e| matches!(e, Event::ReadProgress { request: Some(2), .. })));
    assert!(seen.iter().all(|e| global.contains(e)));
}

#[test]
fn saving_is_announced_before_saved() {
    for (mode, saves) in [(SaveMode::OnWrite, true), (SaveMode::Manual, false)] {
        let dir = tempfile::tempdir().unwrap();
        let (global, sink) = recorder();
        let mut config = HostConfig::this_process();
        config.events = Some(sink);
        let mut graphs = GraphsConfig::new(dir.path());
        graphs.save = mode;
        let host = Host::new(graphs, config);
        let (observed, sink) = recorder();
        let opts = ExecOptions { on_event: Some(sink), ..Default::default() };
        host.execute(
            Caller::Anonymous,
            Request::new(Command::New { graph: "g".into(), overwrite: false }),
            &opts,
        )
        .into_result()
        .unwrap();
        let command = read(vec![input("a", "abcab"), input("b", "cd")], SavePolicy::Auto);
        host.execute(Caller::Anonymous, Request::with_id(7, command), &opts)
            .into_result()
            .unwrap();
        wait_for(&global, |events| events.iter().any(|event| {
            if saves {
                matches!(event, Event::Saved { .. })
            } else {
                matches!(event, Event::GraphChanged { .. })
            }
        }));
        let (observed, global) = (observed.lock().unwrap(), global.lock().unwrap());
        let is_saving = |event: &Event| {
            matches!(event, Event::ReadProgress { phase: Some(ReadPhase::Saving), .. })
        };
        let saving = global.iter().position(is_saving);
        let saved = global.iter().position(|e| matches!(e, Event::Saved { .. }));
        if saves {
            assert!(saving.unwrap() < saved.unwrap(), "{global:?}");
            let last = event(1, 2, 2, Some("b"), 2, 7, 7, ReadPhase::Saving);
            assert_eq!(observed.iter().rfind(|event| matches!(event, Event::ReadProgress { .. })), Some(&last));
        } else {
            assert_eq!((saving, saved), (None, None), "{global:?}");
            assert!(!observed.iter().any(is_saving));
        }
    }
}
