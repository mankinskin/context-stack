//! Coverage of 01 §7/§8 through a `Host`: the span tree of a read, the
//! signals of the algorithm crates and of the host, and the graph events.

use std::{
    collections::HashMap,
    sync::Arc,
    thread,
    time::{
        Duration,
        Instant,
    },
};

use context_api::{
    PROTOCOL_VERSION,
    command::{
        Command,
        Request,
    },
    control::{
        LeaseMode,
        TenantKind,
    },
    types::{
        Input,
        Limits,
        SavePolicy,
        SearchView,
        Split,
    },
};
use context_daemon::{
    Caller,
    ExecOptions,
    GraphsConfig,
    Host,
    HostConfig,
    signals::{
        Admission,
        Decision,
        HostWait,
        HostWaitEnd,
        Lifecycle,
        LeaseChange,
        RequestFinished,
        Session,
        WorkTransition,
    },
};
use context_read::{
    ReadDone,
    ReadSet,
};
use context_search::signals::SearchStart;
use context_telemetry::{
    Field,
    Interest,
    Record,
    RecordKind,
    Recorder,
    attach,
    fields,
    spawn_in,
    test,
};

struct Span {
    name: &'static str,
    parent: Option<u64>,
    fields: context_telemetry::Fields,
}

fn spans(recorder: &Recorder) -> HashMap<u64, Span> {
    recorder
        .records()
        .into_iter()
        .filter(|record| record.kind == RecordKind::SpanNew)
        .map(|record| {
            let span = Span {
                name: record.name,
                parent: record.parent,
                fields: record.fields,
            };
            (record.span.unwrap(), span)
        })
        .collect()
}

/// Names of the spans from the root down to `id`.
fn path(
    spans: &HashMap<u64, Span>,
    mut id: u64,
) -> Vec<&'static str> {
    let mut names = Vec::new();
    loop {
        let span = &spans[&id];
        names.push(span.name);
        match span.parent {
            Some(parent) if spans.contains_key(&parent) => id = parent,
            _ => break,
        }
    }
    names.reverse();
    names
}

/// A string field; `%value` fields arrive as debug text.
fn is(
    field: Option<&Field>,
    want: &str,
) -> bool {
    match field {
        Some(Field::Str(text)) => text == want,
        Some(Field::Debug(text)) => text == &format!("{want:?}") || text == want,
        _ => false,
    }
}

fn execute(
    host: &Host,
    id: u64,
    command: Command,
) {
    let response = host.execute(Caller::Anonymous, Request::with_id(id, command), &ExecOptions::default());
    response.into_result().unwrap_or_else(|error| panic!("request {id} failed: {error:?}"));
}

fn text(text: &str) -> Input {
    Input::Text {
        text: text.into(),
        label: None,
    }
}

fn new_host(dir: &std::path::Path) -> Host {
    Host::new(GraphsConfig::new(dir), HostConfig::this_process())
}

fn host_recorder(host: &Host) -> Arc<Recorder> {
    let recorder = Arc::new(Recorder::default());
    attach(host.span(), Interest::all(), recorder.clone()).unwrap();
    recorder
}

fn events<'a>(
    records: &'a [Record],
    message: &str,
) -> Vec<&'a Record> {
    records
        .iter()
        .filter(|record| record.kind == RecordKind::Event)
        .filter(|record| record.fields.get("message").is_some_and(|field| *field == Field::Debug(message.into())))
        .collect()
}

#[test]
fn a_read_and_a_search_leave_the_spans_and_signals_of_the_plan() {
    test::init();
    let dir = tempfile::tempdir().unwrap();
    // Built before the test span: requests still run under the caller's span.
    let host = new_host(dir.path());
    let host_signals = host_recorder(&host);
    let guard = test::span("daemon_coverage");
    execute(
        &host,
        1,
        Command::Read {
            graph: "g".into(),
            inputs: vec![text("abcab"), text("bcabc")],
            split: Split::None,
            create: true,
            save: SavePolicy::Now,
            steps: false,
        },
    );
    execute(
        &host,
        2,
        Command::Search {
            graph: "g".into(),
            query: "bca".into(),
            view: SearchView::default(),
            limits: Limits::default(),
        },
    );
    let recorder = guard.recorder();
    let spans = spans(recorder);

    let sequences: Vec<_> = spans.iter().filter(|(_, span)| span.name == "sequence").collect();
    assert_eq!(sequences.len(), 2);
    for (id, _) in sequences {
        let path = path(&spans, *id);
        assert_eq!(path, ["request", "read_set", "sequence"]);
    }
    let hosts: Vec<_> = spans.values().filter(|span| span.name == "request").map(|span| span.fields.get(fields::HOST)).collect();
    assert!(matches!(hosts[0], Some(Field::U64(_))) && hosts.iter().all(|host| *host == hosts[0]), "{hosts:?}");
    let read = spans.values().find(|span| span.name == "request" && is(span.fields.get(fields::COMMAND), "read"));
    assert!(read.is_some(), "no request{{command=\"read\"}}");
    assert!(is(read.unwrap().fields.get(fields::GRAPH), "g"));

    assert_eq!(recorder.signals::<ReadSet>().len(), 1);
    assert_eq!(recorder.signals::<ReadDone>().len(), 2, "the caller's span sees the request's signals");
    assert!(!recorder.signals::<SearchStart>().is_empty(), "no search signal");
    let admissions = host_signals.signals::<Admission>();
    assert!(
        admissions.iter().any(|a| a.request == Some(1) && a.graph == "g" && a.decision == Decision::Granted),
        "{admissions:?}"
    );
    assert!(admissions.iter().any(|a| a.request == Some(2) && a.decision == Decision::Granted));
    assert!(!recorder.signals::<WorkTransition>().is_empty(), "no work transition");
    let finished = recorder.signals::<RequestFinished>();
    assert_eq!(finished.len(), 2);
    assert!(finished.iter().all(|finished| finished.ok));

    let records = recorder.records();
    let saved = events(&records, "graph saved");
    assert!(!saved.is_empty(), "no save");
    assert!(is(saved[0].fields.get(fields::GRAPH), "g"));
    assert!(matches!(saved[0].fields.get(fields::BYTES), Some(Field::U64(bytes)) if *bytes > 0));
    assert!(spans.values().any(|span| span.name == "save"));

    let second = new_host(dir.path());
    drop(host);
    execute(
        &second,
        3,
        Command::Search {
            graph: "g".into(),
            query: "ca".into(),
            view: SearchView::default(),
            limits: Limits::default(),
        },
    );
    let records = recorder.records();
    let loaded = events(&records, "graph loaded");
    assert_eq!(loaded.len(), 1, "one load, by the second host");
    assert!(matches!(loaded[0].fields.get(fields::BYTES), Some(Field::U64(bytes)) if *bytes > 0));
    let spans = self::spans(recorder);
    let load = spans.values().find(|span| span.name == "load");
    assert!(load.is_some_and(|load| is(load.fields.get(fields::GRAPH), "g")), "no load span");
}

#[test]
fn tenants_leases_and_the_shutdown_are_signals_of_the_host() {
    test::init();
    let dir = tempfile::tempdir().unwrap();
    let host = new_host(dir.path());
    let recorder = host_recorder(&host);
    execute(
        &host,
        1,
        Command::Create {
            graph: "g".into(),
            inputs: vec![text("abab")],
            split: Split::None,
            overwrite: false,
        },
    );
    let tenant = host.hello("test", TenantKind::Mcp, 1, PROTOCOL_VERSION).unwrap();
    host.lease(tenant.tenant, "g", LeaseMode::Shared, None, &ExecOptions::default()).unwrap();
    host.release(tenant.tenant, "g").unwrap();
    host.end_tenant(tenant.tenant);
    assert!(host.begin_shutdown(Caller::Anonymous, false).unwrap());
    assert!(host.unload_all().is_empty());
    host.end_shutdown();

    let id = tenant.public_id;
    let sessions: Vec<_> = recorder.signals::<Session>().into_iter().map(|s| (s.tenant, s.event)).collect();
    assert_eq!(sessions, [(id.clone(), "hello".into()), (id.clone(), "ended".into())]);
    let leases: Vec<_> = recorder.signals::<LeaseChange>().into_iter().map(|l| (l.action, l.mode)).collect();
    assert_eq!(leases, [("granted".into(), "Shared".into()), ("released".into(), "Shared".into())]);
    let phases: Vec<_> = recorder.signals::<Lifecycle>().into_iter().map(|l| l.phase).collect();
    assert_eq!(phases, ["draining", "unloaded", "resumed"]);
}

#[test]
fn a_queued_request_reports_its_wait_in_the_host_span() {
    test::init();
    let dir = tempfile::tempdir().unwrap();
    let host = new_host(dir.path());
    let recorder = host_recorder(&host);
    execute(
        &host,
        1,
        Command::Create {
            graph: "g".into(),
            inputs: vec![text("abab")],
            split: Split::None,
            overwrite: false,
        },
    );
    let owner = host.hello("owner", TenantKind::Mcp, 1, PROTOCOL_VERSION).unwrap().tenant;
    host.lease(owner, "g", LeaseMode::Exclusive, None, &ExecOptions::default()).unwrap();
    let waiter = {
        let host = host.clone();
        let other = host.hello("other", TenantKind::Mcp, 2, PROTOCOL_VERSION).unwrap().tenant;
        spawn_in(host.span().clone(), "waiter", 1 << 20, move || {
            let opts = ExecOptions {
                wait_ms: Some(10_000),
                ..Default::default()
            };
            let request = Request::with_id(5, Command::Delete { graph: "g".into() });
            host.execute(Caller::Tenant(other), request, &opts)
        })
        .unwrap()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while recorder.signals::<HostWait>().is_empty() {
        assert!(Instant::now() < deadline, "the request never reported a wait");
        thread::sleep(Duration::from_millis(5));
    }
    host.release(owner, "g").unwrap();
    waiter.join().unwrap().into_result().unwrap();

    let waits = recorder.signals::<HostWait>();
    assert!(waits.iter().all(|wait| wait.request == Some(5) && wait.graph == "g"), "{waits:?}");
    assert_eq!(recorder.signals::<HostWaitEnd>().len(), 1);
    let decisions: Vec<_> = recorder
        .signals::<Admission>()
        .into_iter()
        .filter(|admission| admission.request == Some(5))
        .map(|admission| admission.decision)
        .collect();
    assert_eq!(decisions, [Decision::Queued, Decision::Granted]);
}

#[test]
fn work_transitions_carry_the_id_of_their_request() {
    test::init();
    let dir = tempfile::tempdir().unwrap();
    let host = new_host(dir.path());
    let guard = test::span("transitions");
    let threads: Vec<_> = [11u64, 12]
        .into_iter()
        .map(|id| {
            let host = host.clone();
            spawn_in(guard.span().clone(), "reader", 1 << 24, move || {
                let command = Command::Read {
                    graph: format!("g{id}"),
                    inputs: vec![text("abcab"), text("bcabc")],
                    split: Split::None,
                    create: true,
                    save: SavePolicy::Now,
                    steps: false,
                };
                execute(&host, id, command);
            })
            .unwrap()
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let transitions = guard.recorder().signals::<WorkTransition>();
    for id in [11, 12] {
        let phases: Vec<_> = transitions.iter().filter(|t| t.request == Some(id)).map(|t| t.phase.as_str()).collect();
        assert!(phases.contains(&"Reading") && phases.contains(&"Saving"), "{id}: {phases:?}");
    }
    assert!(transitions.iter().all(|t| matches!(t.request, Some(11 | 12))), "{transitions:?}");
}
