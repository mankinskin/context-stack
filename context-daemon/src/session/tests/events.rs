use super::*;

type Recorded = Arc<StdMutex<Vec<Event>>>;

pub(super) fn recorder() -> (Recorded, EventSink) {
    let events: Recorded = Arc::default();
    let sink = events.clone();
    (events, Arc::new(move |event: &Event| sink.lock().unwrap().push(event.clone())))
}

fn is_saving(event: &Event) -> bool {
    matches!(event, Event::ReadProgress { phase: Some(context_api::event::ReadPhase::Saving), .. })
}

#[test]
fn observed_sinks_see_only_their_request() {
    let (_dir, mut session) = session(true);
    let (global, sink) = recorder();
    session.set_event_sink(sink);
    let (observed, sink) = recorder();
    let long = "abcdefghij".repeat(200);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut command = read("b", vec![text(&long)]);
            if let Command::Read { create, .. } = &mut command {
                *create = true;
            }
            session.execute(Request::with_id(2, command)).into_result().unwrap();
        });
        let mut command = read("a", vec![text(&long), text("xyz")]);
        if let Command::Read { create, .. } = &mut command {
            *create = true;
        }
        session.execute_observed(Request::with_id(1, command), sink).into_result().unwrap();
    });
    let observed = observed.lock().unwrap();
    assert!(observed.len() >= 4, "{observed:?}");
    for event in observed.iter() {
        assert!(
            matches!(event, Event::ReadProgress { graph, request: Some(1), .. } if graph == "a"),
            "{event:?}"
        );
    }
    let global = global.lock().unwrap();
    assert!(global.iter().any(|e| matches!(e, Event::ReadProgress { request: Some(2), .. })));
    assert!(observed.iter().all(|e| global.contains(e)));
}

#[test]
fn saving_is_announced_before_saved() {
    for (mode, saves) in [(SaveMode::OnWrite, true), (SaveMode::Manual, false)] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = SessionConfig::new(dir.path());
        config.keep_open = true;
        config.save = mode;
        let mut session = Session::new(config);
        let (global, sink) = recorder();
        session.set_event_sink(sink);
        run(&session, Command::New { graph: "g".into(), overwrite: false }).unwrap();
        let (observed, sink) = recorder();
        session.execute_observed(Request::with_id(5, read("g", vec![text("abcab"), text("cd")])), sink).into_result().unwrap();
        let observed = observed.lock().unwrap();
        let global = global.lock().unwrap();
        let saving = global.iter().position(is_saving);
        let saved = global.iter().position(|e| matches!(e, Event::Saved { .. }));
        if saves {
            assert!(saving.unwrap() < saved.unwrap(), "{global:?}");
            assert_eq!(
                observed.last(),
                Some(&Event::ReadProgress {
                    graph: "g".into(),
                    request: Some(5),
                    input: 1,
                    chars: 2,
                    total: 2,
                    phase: Some(context_api::event::ReadPhase::Saving),
                    label: Some("<text>".into()),
                    inputs: Some(2),
                    request_chars: Some(7),
                    request_total: Some(7),
                })
            );
        } else {
            assert_eq!((saving, saved), (None, None), "{global:?}");
            assert!(!observed.iter().any(is_saving));
        }

    }
}

#[test]
fn signals_report_saving_only_when_saving() {
    use crate::ops::read::ReadSignal;

    let (_dir, session) = session(true);
    run(&session, Command::New { graph: "g".into(), overwrite: false }).unwrap();
    for (save, expected) in [(SavePolicy::Defer, false), (SavePolicy::Now, true)] {
        let signals = Arc::new(StdMutex::new(Vec::new()));
        let captured = signals.clone();
        let mut command = read("g", vec![text("x"), text("")]);
        if let Command::Read { save: policy, .. } = &mut command {
            *policy = save;
        }

        session.execute_signals(
            Request::new(command),
            Arc::new(move |signal| captured.lock().unwrap().push(signal.clone())),
        ).into_result().unwrap();
        let signals: Vec<_> = signals
            .lock()
            .unwrap()
            .iter()
            .filter(|s| !matches!(s, ReadSignal::ResolutionProgress { .. }))
            .cloned()
            .collect();
        assert_eq!(signals[0], ReadSignal::Resolving);
        assert_eq!(signals[1], ReadSignal::Resolved { bytes: 1 });
        assert_eq!(signals[2], ReadSignal::Items { items: vec![("<text>".into(), 1), ("<text>".into(), 0)] });
        assert_eq!(signals.last() == Some(&ReadSignal::Saving), expected);
    }
}
