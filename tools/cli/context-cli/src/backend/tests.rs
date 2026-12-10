use std::time::Duration;

use context_api::{
    Backend,
    Command,
    CommandResult,
    ErrorKind,
    Event,
    Request,
    Response,
    TenantKind,
    Topic,
    client::RemoteBackend,
    testing::{
        HttpServer,
        built_host,
        private_tempdir,
    },
    types::{
        ExportFormat,
        Gate,
        Input,
        ReadReport,
        SavePolicy,
        Split,
    },
};

use super::{
    remote::execute_remote_with,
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

/// `context-http serve` on `store` and its client.
fn serve(store: &std::path::Path) -> (HttpServer, RemoteBackend) {
    let server = HttpServer::start(&built_host(), store, &[]);
    let remote = RemoteBackend::new(server.url.clone(), Some(server.token().into()));
    (server, remote)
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

/// Text of `len` chars in lines of 60 (`seed` varies the letters).
fn long(
    seed: u32,
    len: u32,
) -> String {
    (0..len)
        .map(|n| match n % 61 {
            60 => '\n',
            _ => char::from(b'a' + ((n * 7 + seed) % 13) as u8),
        })
        .collect()
}

fn text_len(input: &Input) -> usize {
    match input {
        Input::Text { text, .. } => text.len(),
        Input::File { .. } => 0,
    }
}

fn local_backend(store: std::path::PathBuf) -> impl Backend {
    context_telemetry::test::init();
    context_daemon::Host::new(
        context_daemon::GraphsConfig::new(store),
        context_daemon::HostConfig::this_process(),
    )
    .backend(context_daemon::Caller::Anonymous)
}

fn report(response: Response) -> ReadReport {
    match response.into_result() {
        Ok(CommandResult::Read(report)) => report,
        other => panic!("{other:?}"),
    }
}

/// A read of two large texts and three small ones is ONE request: the
/// daemon commits it once (one `graph_changed`), and the report equals a
/// local read of all inputs.
#[test]
fn a_large_read_is_one_request() {
    let dir = private_tempdir();
    let server = HttpServer::start(
        &built_host(),
        &dir.path().join("remote"),
        &["--max-body", "16384"],
    );
    let remote = RemoteBackend::new(server.url.clone(), Some(server.token().into()));
    let local = local_backend(dir.path().join("local"));
    // The request is framed above 4 KiB; the server's 16 KiB body limit
    // rejects the larger JSON envelope if framing is disabled.
    let big = |first: &str, last: &str| {
        let blank = "\u{3000}\n";
        let fill = (8 << 10) - first.len() - last.len();
        format!("{first}\n{}{last}", blank.repeat(fill / blank.len()))
    };
    let inputs = vec![
        text("ab", "a"),
        text(&big("the quick brown fox", "äöü fox dog"), "big1"),
        text("", "empty"),
        text("cd", "c"),
        text(&big("the lazy dog", "brown dog ß"), "big2"),
    ];
    let threshold = 4 << 10;
    assert!(text_len(&inputs[1]) > threshold && text_len(&inputs[4]) > threshold);
    let local_report = report(local.execute(read(inputs.clone())));

    let mut events = remote.subscribe("g", &[Topic::GraphChanged]).unwrap();
    let response = execute_remote_with(&remote, read(inputs), threshold, None, &mut Vec::new());
    assert_eq!(response.id, Some(7));
    let remote_report = report(response);
    assert_eq!(remote_report.inputs, local_report.inputs);
    assert_eq!(remote_report.skipped, local_report.skipped);
    assert_eq!(remote_report.vertex_count_before, 0);
    assert_eq!(remote_report.vertex_count_after, local_report.vertex_count_after);
    assert!(remote_report.saved.is_some());
    assert_eq!(export(&remote), export(&local));

    let mut commits = Vec::new();
    loop {
        match events.recv_timeout(Some(Duration::from_secs(30))) {
            Ok(Some(Event::GraphChanged { vertex_count, new_inputs, .. })) => {
                commits.push(new_inputs.len());
                if vertex_count == remote_report.vertex_count_after {
                    break;
                }
            },
            other => panic!("{other:?} after {commits:?}"),
        }
    }
    assert_eq!(commits.len(), 1, "one request, one commit: {commits:?}");
    events.close();
    server.stop();
}

/// A framed read with a display: one request id, one progress stream
/// covering all inputs; errors are returned as they are.
#[test]
fn a_framed_read_shows_one_progress_stream() {
    let dir = private_tempdir();
    let (server, remote) = serve(&dir.path().join("remote"));
    remote.register_lazily("test", TenantKind::Cli);
    // Texts long enough that the start event arrives before the response
    // (events in flight at the response are dropped).
    let inputs = vec![
        text(&long(1, 40), "a"),
        text(&long(2, 500), "big1"),
        text("", "empty"),
        text(&long(4, 40), "c"),
        text(&long(5, 300), "big2"),
    ];
    for caller in [Some(7), None] {
        let display = ProgressDisplay::start(Box::new(std::io::sink()), 80);
        let mut warnings = Vec::new();
        let request = Request {
            id: caller,
            ..read(inputs.clone())
        };
        let response = execute_remote_with(&remote, request, 100, Some(&display), &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(response.id, caller);
        assert!(response.is_ok(), "{response:?}");
        let view = display.view().expect("a progress event of the request");
        assert_eq!(view.graph, "g");
        assert_ne!(view.request_id, caller);
        display.finish();
    }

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
    assert_eq!(response.into_result().unwrap_err().kind, ErrorKind::NotFound);
    server.stop();
}

/// Concurrent observed requests with the same caller id each see only
/// their own progress (fresh wire ids); the caller's id is restored.
#[test]
fn observed_remote_requests_get_fresh_ids() {
    use std::sync::{
        Arc,
        Mutex,
    };

    let dir = private_tempdir();
    let (server, remote) = serve(&dir.path().join("store"));
    remote.register_lazily("test", TenantKind::Cli);

    let observe = |id: Option<u64>, graph: &str, label: &str, create: bool| {
        let events = Arc::new(Mutex::new(Vec::<Event>::new()));
        let sink = events.clone();
        const INPUT_CHARS: u32 = 16;
        let text: String = (0..INPUT_CHARS)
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
        Event::Progress { request_id, graph, .. } => (request_id.unwrap(), graph.clone()),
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
    assert!(first_ids.iter().all(|(id, graph)| *id == first_ids[0].0 && graph == "g"));
    assert!(second_ids.iter().all(|(id, graph)| *id == second_ids[0].0 && graph == "h"));
    assert!(first_ids[0].0 != 7 && first_ids[0].0 != second_ids[0].0);

    let (response, _) = observe(None, "g", "third", false);
    assert!(response.is_ok());
    assert_eq!(response.id, None);
    for id in [None, Some(9)] {
        let (response, events) = observe(id, "missing", "x", false);
        assert!(!response.is_ok());
        assert_eq!(response.id, id);
        assert!(events.iter().all(|event| event.graph() == Some("missing")));
    }

    server.stop();
}
