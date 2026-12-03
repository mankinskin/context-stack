//! How commands reach their graphs: the [`ConnectOptions`] of the CLI for
//! [`context_api::connect`] (in process, the store daemon or a server, plan
//! `20261201_PLAN_CONTEXT_DAEMON.md` §5.9), and the execution of reads on a
//! remote backend (streamed large texts, progress and wait events).

use context_api::{
    Backend,
    Command,
    CommandResult,
    ConnectOptions,
    Lifetime,
    Outcome,
    Request,
    Response,
    TenantKind,
    client::{
        EventWatcher,
        RemoteBackend,
    },
    plan_read,
    types::{
        Input,
        ReadReport,
        Split,
    },
    unique_request_id,
};

use crate::{
    args::Cli,
    progress::ProgressDisplay,
};

/// Texts above this size are sent through the streamed read route.
pub const STREAM_THRESHOLD: usize = 1 << 20;

/// The command name in hints.
pub const PROGRAM: &str = "context-cli";

/// Test hooks of debug builds (environment variables).
#[cfg(debug_assertions)]
fn hook(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// The connection options of the CLI: `--daemon`, `--server` (unless
/// `--daemon` is on the command line), `--wait`, `--daemon-timeout`. Files
/// are read by the CLI and sent as text; graph paths are allowed anywhere.
pub fn connect_options(
    cli: &Cli,
    lifetime: Lifetime,
    kind: TenantKind,
) -> ConnectOptions {
    let mut options = ConnectOptions::new(&cli.store, PROGRAM, kind);
    options.daemon = cli.daemon;
    options.server = cli
        .server
        .clone()
        .filter(|url| !url.is_empty() && !cli.daemon_explicit);
    options.token = cli.token.clone().filter(|token| !token.is_empty());
    options.lifetime = lifetime;
    options.local.allow_fs = None;
    options.local.allow_graph_paths = true;
    options.wait = cli.wait;
    options.start_timeout = cli.daemon_timeout;
    options.self_hosts = cfg!(feature = "server");
    #[cfg(debug_assertions)]
    {
        // The binary does not count as a daemon host (tests of the host
        // lookup), the load-time hint threshold, and the expected socket
        // owner.
        if hook("CONTEXT_TEST_NOT_A_DAEMON_HOST").is_some() {
            options.self_hosts = false;
        }
        if let Some(ms) = hook("CONTEXT_TEST_LOAD_HINT_MS").and_then(|ms| ms.parse().ok()) {
            options.load_hint_after = std::time::Duration::from_millis(ms);
        }
        options.expect_uid = hook("CONTEXT_TEST_SOCKET_UID").and_then(|uid| uid.parse().ok());
    }
    options
}

/// Run a command on a remote backend. A `read` with texts larger than
/// [`STREAM_THRESHOLD`] sends each of them through the streamed read
/// route (consecutive small inputs together through `/v1/execute`), in
/// order, and merges the reports into one.
///
/// With a `display`, every group runs under its own fresh request id
/// whose progress events are mapped onto the whole read; a failed event
/// subscription is reported in `warnings` (the command still runs). The
/// response carries the caller's id.
pub fn execute_remote(
    remote: &RemoteBackend,
    request: Request,
    display: Option<&ProgressDisplay>,
    warnings: &mut Vec<String>,
) -> Response {
    execute_remote_with(remote, request, STREAM_THRESHOLD, display, warnings)
}

/// The text inputs and split of a reading command.
pub(crate) fn read_inputs(command: &Command) -> Option<(&[Input], Split)> {
    match command {
        Command::Read { inputs, split, .. } | Command::Create { inputs, split, .. } =>
            Some((inputs, *split)),
        _ => None,
    }
}

/// Watch the progress of request `wire` on `graph` as a group starting
/// at item `items` and char `chars` of the read.
fn watch_group(
    remote: &RemoteBackend,
    graph: &str,
    wire: u64,
    display: &ProgressDisplay,
    (items, chars): (usize, usize),
    warnings: &mut Vec<String>,
) -> Option<EventWatcher> {
    let sink = display.offset_sink(items, chars);
    remote
        .watch_request(graph, wire, move |event| sink(&event))
        .map_err(|err| {
            if !warnings.contains(&err.message) {
                warnings.push(err.message);
            }
        })
        .ok()
}

fn execute_remote_with(
    remote: &RemoteBackend,
    request: Request,
    threshold: usize,
    display: Option<&ProgressDisplay>,
    warnings: &mut Vec<String>,
) -> Response {
    let id = request.id;
    let large = |input: &Input| matches!(input, Input::Text { text, .. } if text.len() > threshold);
    let Command::Read {
        graph,
        inputs,
        split,
        create,
        save,
        steps: false,
    } = &request.command
    else {
        return execute_single(remote, request, display, warnings);
    };
    if !inputs.iter().any(large) {
        return execute_single(remote, request, display, warnings);
    }
    let mut merged: Option<ReadReport> = None;
    let mut batch: Vec<Input> = Vec::new();
    let mut groups: Vec<Vec<Input>> = Vec::new();
    for input in inputs {
        if large(input) {
            if !batch.is_empty() {
                groups.push(std::mem::take(&mut batch));
            }
            groups.push(vec![input.clone()]);
        } else {
            batch.push(input.clone());
        }
    }
    if !batch.is_empty() {
        groups.push(batch);
    }
    // Items and chars of the groups before the current one.
    let mut offset = (0, 0);
    for group in groups {
        let wire = display.map(|_| unique_request_id());
        let watcher = display.zip(wire).and_then(|(display, wire)| {
            watch_group(remote, graph, wire, display, offset, warnings)
        });
        let group_plan = plan_read(&group, *split).unwrap_or_default();
        let response = match group.as_slice() {
            [Input::Text { text, label }] if text.len() > threshold =>
                remote.read_text(graph, label.as_deref(), text, *split, *create, wire),
            _ => remote.execute(Request {
                id: wire.or(id),
                command: Command::Read {
                    graph: graph.clone(),
                    inputs: group,
                    split: *split,
                    create: *create,
                    save: *save,
                    steps: false,
                },
            }),
        };
        // Late events of a finished group are never mapped onto the next.
        drop(watcher);
        let report = match response.outcome {
            Outcome::Ok(CommandResult::Read(report)) => report,
            outcome => return Response { id, outcome },
        };
        offset = (offset.0 + group_plan.len(), offset.1 + group_plan.total_chars());
        if let Some(display) = display {
            display.reconcile(offset.0, offset.1);
        }
        merged = Some(match merged {
            None => report,
            Some(mut merged) => {
                merged.inputs.extend(report.inputs);
                merged.skipped.extend(report.skipped);
                merged.vertex_count_after = report.vertex_count_after;
                merged.saved = report.saved;
                merged
            },
        });
    }
    Response {
        id,
        outcome: Outcome::Ok(CommandResult::Read(
            merged.expect("at least one large input"),
        )),
    }
}

/// One request through `/v1/execute`; with a `display` and a mutating
/// command under a fresh id whose progress and waits are shown.
fn execute_single(
    remote: &RemoteBackend,
    request: Request,
    display: Option<&ProgressDisplay>,
    warnings: &mut Vec<String>,
) -> Response {
    let (Some(display), Some(graph), true) = (
        display,
        request.command.graph(),
        request.command.is_mutation(),
    ) else {
        return remote.execute(request);
    };
    let plan = read_inputs(&request.command)
        .and_then(|(inputs, split)| plan_read(inputs, split))
        .unwrap_or_default();
    let graph = graph.to_string();
    let Request { id, command } = request;
    let wire = unique_request_id();
    let watcher = watch_group(remote, &graph, wire, display, (0, 0), warnings);
    let mut response = remote.execute(Request {
        id: Some(wire),
        command,
    });
    drop(watcher);
    if response.is_ok() {
        display.reconcile(plan.len(), plan.total_chars());
    }
    response.id = id;
    response
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use context_api::types::{
        ExportFormat,
        Gate,
        SavePolicy,
        Split,
    };

    use super::*;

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
}
