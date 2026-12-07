use context_api::{
    Backend,
    Command,
    CommandResult,
    Request,
    client::RemoteBackend,
    plan_read,
    types::{
        ExportFormat,
        Gate,
        Input,
        SavePolicy,
        Split,
    },
};

use super::{
    remote::execute_remote_with,
    *,
};
use crate::progress::ProgressDisplay;

fn text(
    text: &str,
    label: &str,
) -> Input {
    Input::Text {
        text: text.into(),
        label: Some(label.into()),
    }
}

fn read(inputs: Vec<Input>) -> Request {
    Request::with_id(
        7,
        Command::Read {
            graph: "g".into(),
            inputs,
            split: Split::Lines,
            create: true,
            save: SavePolicy::Auto,
            steps: false,
        },
    )
}

fn export(backend: &dyn Backend) -> String {
    let response = backend.execute(Request::new(Command::Export {
        graph: "g".into(),
        format: ExportFormat::InterchangeV3,
        gate: Gate {
            force: true,
            ..Gate::default()
        },
    }));
    match response.into_result().unwrap() {
        CommandResult::Export(export) => export.data,
        other => panic!("{other:?}"),
    }
}

/// Large texts go through the streamed route one by one, small ones
/// together; the merged report equals a local read of all inputs.
#[test]
fn large_inputs_are_streamed_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut config =
        context_http::ServerConfig::new(dir.path().join("remote"));
    config.addr = "127.0.0.1:0".parse().unwrap();
    let server = runtime
        .block_on(context_http::Serving::bind(config))
        .unwrap();
    let remote =
        RemoteBackend::new(server.url(), Some(server.token().into()));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = runtime.spawn(server.run(async {
        let _ = stopped.await;
    }));
    let mut options = ConnectOptions::new(dir.path().join("local"), PROGRAM, TenantKind::Cli);
    options.daemon = context_api::DaemonMode::Off;
    let local = context_api::connect(options).unwrap().backend();

    let inputs = vec![
        text("ab", "a"),
        text("abcabca\nbcab", "big1"),
        text("", "empty"),
        text("cd", "c"),
        text("xyzxyz\nzy", "big2"),
    ];
    let local_report =
        match local.execute(read(inputs.clone())).into_result() {
            Ok(CommandResult::Read(report)) => report,
            other => panic!("{other:?}"),
        };
    let response = execute_remote_with(&remote, read(inputs.clone()), 5, None, &mut Vec::new());
    assert_eq!(response.id, Some(7));
    let remote_report = match response.into_result() {
        Ok(CommandResult::Read(report)) => report,
        other => panic!("{other:?}"),
    };
    assert_eq!(remote_report.inputs, local_report.inputs);
    assert_eq!(remote_report.skipped, local_report.skipped);
    assert_eq!(remote_report.vertex_count_before, 0);
    assert_eq!(
        remote_report.vertex_count_after,
        local_report.vertex_count_after
    );
    assert!(remote_report.saved.is_some());
    assert_eq!(export(&remote), export(&*local));

    // An error stops the sequence and is returned as is.
    let response = execute_remote_with(
        &remote,
        Request::new(Command::Read {
            graph: "missing".into(),
            inputs: vec![text("abcdefgh", "big")],
            split: Split::None,
            create: false,
            save: SavePolicy::Auto,
            steps: false,
        }),
        5,
        None,
        &mut Vec::new(),
    );
    assert!(!response.is_ok());

    // With a display: every group under its own fresh id, mapped onto
    // the whole read; the caller's id stays (also `None`).
    // Texts long enough that each group's start event arrives before
    // its response (events in flight at the response are dropped).
    let long = |seed: u32, len: u32| -> String {
        (0..len).map(|n| char::from(b'a' + ((n * 7 + seed) % 13) as u8)).collect()
    };
    let inputs = vec![
        text(&long(1, 40), "a"),
        text(&format!("{}\n{}", long(2, 300), long(3, 200)), "big1"),
        text("", "empty"),
        text(&long(4, 40), "c"),
        text(&long(5, 300), "big2"),
    ];
    let plan = plan_read(&inputs, Split::Lines).unwrap();
    for caller in [Some(7), None] {
        let display = ProgressDisplay::start(
            Some(plan.clone()),
            Box::new(std::io::sink()),
            80,
        );
        let mut warnings = Vec::new();
        let request = Request {
            id: caller,
            ..read(inputs.clone())
        };
        let response = execute_remote_with(&remote, request, 100, Some(&display), &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(response.id, caller);
        assert!(response.is_ok(), "{response:?}");
        let snapshot = display.snapshot();
        assert_eq!(snapshot.done, plan.total_chars());
        assert_eq!(snapshot.inputs, plan.len());
        let trace = display.trace.lock().unwrap().clone();
        display.finish();
        // groups: [a], [big1], [empty, c], [big2]: one id each
        let mut ids: Vec<u64> = Vec::new();
        for (id, _, _) in &trace {
            let id = id.expect("tagged event");
            if ids.last() != Some(&id) {
                assert!(!ids.contains(&id), "ids are not reused: {trace:?}");
                ids.push(id);
            }
        }
        assert_eq!(ids.len(), 4, "{trace:?}");
        assert!(ids.iter().all(|id| Some(*id) != caller));
        assert!(
            trace.windows(2).all(|pair| pair[0].1 <= pair[1].1 && pair[0].2 <= pair[1].2),
            "{trace:?}"
        );
    }

    stop.send(()).unwrap();
    runtime.block_on(task).unwrap().unwrap();
}

/// Concurrent observed requests with the same caller id each see only
/// their own progress (fresh wire ids); the caller's id is restored.
#[test]
fn observed_remote_requests_get_fresh_ids() {
    use std::sync::{
        Arc,
        Mutex,
    };

    use context_api::Event;

    let dir = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut config =
        context_http::ServerConfig::new(dir.path().join("store"));
    config.addr = "127.0.0.1:0".parse().unwrap();
    let server = runtime
        .block_on(context_http::Serving::bind(config))
        .unwrap();
    let remote =
        RemoteBackend::new(server.url(), Some(server.token().into()));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = runtime.spawn(server.run(async {
        let _ = stopped.await;
    }));

    let observe = |id: Option<u64>, graph: &str, label: &str, create: bool| {
        let events = Arc::new(Mutex::new(Vec::<Event>::new()));
        let sink = events.clone();
        let text: String = (0..2500u32)
            .map(|n| char::from(b'a' + (n * 7 % 13) as u8))
            .collect();
        let response = remote.execute_observed(
            Request {
                id,
                command: Command::Read {
                    graph: graph.into(),
                    inputs: vec![Input::Text {
                        text,
                        label: Some(label.into()),
                    }],
                    split: Split::None,
                    create,
                    save: SavePolicy::Auto,
                    steps: false,
                },
            },
            Arc::new(move |event: &Event| {
                sink.lock().unwrap().push(event.clone())
            }),
        );
        let events = events.lock().unwrap().clone();
        (response, events)
    };

    let request_of = |event: &Event| match event {
        Event::ReadProgress { request, label, .. } =>
            (request.unwrap(), label.clone().unwrap()),
        other => panic!("{other:?}"),
    };
    let ((first, first_events), (second, second_events)) =
        std::thread::scope(|scope| {
            let a = scope.spawn(|| observe(Some(7), "g", "first", true));
            let b = scope.spawn(|| observe(Some(7), "h", "second", true));
            (a.join().unwrap(), b.join().unwrap())
        });
    assert!(first.is_ok() && second.is_ok());
    assert_eq!((first.id, second.id), (Some(7), Some(7)));
    assert!(!first_events.is_empty() && !second_events.is_empty());
    let first_ids: Vec<_> = first_events.iter().map(request_of).collect();
    let second_ids: Vec<_> = second_events.iter().map(request_of).collect();
    assert!(first_ids.iter().all(|(id, label)| *id == first_ids[0].0 && label == "first"));
    assert!(second_ids.iter().all(|(id, label)| *id == second_ids[0].0 && label == "second"));
    assert!(first_ids[0].0 != 7 && first_ids[0].0 != second_ids[0].0);

    let (response, _) = observe(None, "g", "third", false);
    assert!(response.is_ok());
    assert_eq!(response.id, None);
    for id in [None, Some(9)] {
        let (response, events) = observe(id, "missing", "x", false);
        assert!(!response.is_ok());
        assert_eq!(response.id, id);
        assert!(events.is_empty());
    }

    stop.send(()).unwrap();
    runtime.block_on(task).unwrap().unwrap();
}
