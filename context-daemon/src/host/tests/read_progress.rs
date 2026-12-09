use super::*;

#[test]
fn resolution_progress_is_never_a_legacy_event() {
    let mut adapter = crate::host::read_progress::ReadProgress::new("g".into(), Some(7));
    assert!(adapter.update(&crate::ops::read::ReadSignal::ResolutionProgress {
        input: 1, completed: 10, size: 20, copied: 5,
    }).is_none());
}

fn input(label: &str, text: &str) -> Input {
    Input::Text {
        label: Some(label.into()),
        text: text.into(),
    }
}

fn read(inputs: Vec<Input>, save: SavePolicy) -> Command {
    Command::Read {
        graph: "g".into(),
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
    let host = Host::new(SessionConfig::new(dir.path()), config);
    let observed = Arc::new(Mutex::new(Vec::new()));
    let captured = observed.clone();
    let opts = ExecOptions {
        on_event: Some(Arc::new(move |event| {
            captured.lock().unwrap().push(event.clone())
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
                captured.lock().unwrap().push(event.clone())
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
