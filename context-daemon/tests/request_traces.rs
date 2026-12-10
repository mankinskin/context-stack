//! Request traces through a `Host`: one trace/v1 file per request in
//! `<graph>.ctx.logs/`, retention, and the log commands over them.

use std::{
    fs,
    path::Path,
};

use context_api::{
    command::{
        Command,
        CommandResult,
        Request,
    },
    types::{
        Input,
        Limits,
        SavePolicy,
        SearchView,
        Split,
        logs::{
            LogFileInfo,
            TraceRecord,
        },
    },
};
use context_daemon::{
    Caller,
    ExecOptions,
    GraphsConfig,
    Host,
    HostConfig,
};
use context_telemetry::CaptureConfig;
use tracing::Level;

fn host(
    dir: &Path,
    capture: CaptureConfig,
) -> Host {
    let mut config = HostConfig::this_process();
    config.capture = Some(capture);
    Host::new(GraphsConfig::new(dir), config)
}

fn run(
    host: &Host,
    id: u64,
    command: Command,
) -> CommandResult {
    host.execute(Caller::Anonymous, Request::with_id(id, command), &ExecOptions::default())
        .into_result()
        .unwrap_or_else(|error| panic!("request {id} failed: {error:?}"))
}

fn read(graph: &str) -> Command {
    Command::Read {
        graph: graph.into(),
        inputs: vec![Input::Text { text: "abcab".into(), label: None }],
        split: Split::None,
        create: true,
        save: SavePolicy::Now,
        steps: false,
    }
}

fn search(graph: &str) -> Command {
    Command::Search {
        graph: graph.into(),
        query: "bca".into(),
        view: SearchView::default(),
        limits: Limits::default(),
    }
}

fn list(
    host: &Host,
    graph: &str,
) -> Vec<LogFileInfo> {
    let command = Command::ListLogs { graph: graph.into(), pattern: None, limit: 100 };
    match run(host, 99, command) {
        CommandResult::LogList { logs } => logs,
        other => panic!("{other:?}"),
    }
}

fn page(
    host: &Host,
    graph: &str,
    filename: &str,
    limit: usize,
    offset: usize,
) -> Vec<TraceRecord> {
    let command = Command::GetLog {
        graph: graph.into(),
        filename: filename.into(),
        filter: None,
        limit,
        offset,
    };
    match run(host, 98, command) {
        CommandResult::LogEntries { entries, .. } => entries,
        other => panic!("{other:?}"),
    }
}

fn on(retention: usize) -> CaptureConfig {
    CaptureConfig::On { level: Level::TRACE, retention }
}

#[test]
fn a_read_leaves_a_request_trace_that_the_log_commands_serve() {
    context_telemetry::test::init();
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path(), on(10));
    run(&host, 1, read("g"));
    run(&host, 2, search("g"));

    let logs = list(&host, "g");
    assert_eq!(logs.len(), 2, "log commands are not traced: {logs:?}");
    let read = logs.iter().find(|log| log.command == "read").unwrap();
    assert_eq!((read.outcome.as_deref(), read.groups.contains(&"read".to_string())), (Some("ok"), true));

    let file = dir.path().join("g.ctx.logs").join(&read.filename);
    let text = fs::read_to_string(&file).unwrap();
    assert_eq!(read.records as usize, text.lines().count());
    let records: Vec<TraceRecord> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert!(matches!(&records[0], TraceRecord::Header { graph, request: Some(1), graph_generation_before: None, .. } if graph == "g"));
    assert!(matches!(records.last(), Some(TraceRecord::Footer { outcome, graph_generation_after: Some(_), .. }) if outcome == "ok"));
    let names: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            TraceRecord::SpanNew { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(names[0], "request");
    assert!(names.contains(&"read_set") && names.contains(&"sequence"), "{names:?}");

    let mut paged = Vec::new();
    for offset in (0..records.len()).step_by(5) {
        paged.extend(page(&host, "g", &read.filename, 5, offset));
    }
    assert_eq!(paged, records);
}

#[test]
fn request_traces_are_capped_per_graph_and_off_means_no_files() {
    context_telemetry::test::init();
    let dir = tempfile::tempdir().unwrap();
    let capped = host(dir.path(), on(2));
    run(&capped, 1, read("g"));
    for id in 2..6 {
        run(&capped, id, search("g"));
    }
    let logs = list(&capped, "g");
    assert_eq!(logs.len(), 2);
    assert!(logs.iter().all(|log| log.command == "search"));

    let other = tempfile::tempdir().unwrap();
    let off = host(other.path(), CaptureConfig::Off);
    run(&off, 1, read("g"));
    assert!(!other.path().join("g.ctx.logs").exists());
}
