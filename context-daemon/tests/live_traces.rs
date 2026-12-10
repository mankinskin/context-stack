//! The live trace topic: `Event::Trace` carries the lines of the request
//! trace file, and a slow consumer never holds up a request.

use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        Mutex,
        mpsc,
    },
    thread,
    time::Duration,
};

use context_api::{
    command::{
        Command,
        Request,
    },
    event::Event,
    types::{
        Input,
        SavePolicy,
        Split,
        logs::TraceRecord,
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
use serde_json::Value;
use tracing::Level;

fn host(
    dir: &Path,
    trace_events: context_api::EventSink,
    trace_queue: usize,
) -> Host {
    let mut config = HostConfig::this_process();
    config.capture = Some(CaptureConfig::On { level: Level::TRACE, retention: 10 });
    config.events = Some(Arc::new(|_: &Event| {}));
    config.trace_events = Some(trace_events);
    config.trace_queue = trace_queue;
    Host::new(GraphsConfig::new(dir), config)
}

fn read(
    host: &Host,
    graph: &str,
    id: u64,
    text: &str,
) {
    let command = Command::Read {
        graph: graph.into(),
        inputs: vec![Input::Text { text: text.into(), label: None }],
        split: Split::None,
        create: true,
        save: SavePolicy::Now,
        steps: false,
    };
    host.execute(Caller::Anonymous, Request::with_id(id, command), &ExecOptions::default())
        .into_result()
        .unwrap();
}

fn collector() -> (context_api::EventSink, Arc<Mutex<Vec<Event>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    (Arc::new(move |event: &Event| sink.lock().unwrap().push(event.clone())), events)
}

fn closed_streams(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, Event::Trace { record: TraceRecord::SpanClose { span: 1, .. }, .. }))
        .count()
}

fn wait_for_streams(
    events: &Mutex<Vec<Event>>,
    count: usize,
) {
    for _ in 0..500 {
        if closed_streams(&events.lock().unwrap()) >= count {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("the streams did not end");
}

/// The records of stream `trace`, as the parsed text of their lines.
fn live(
    events: &Mutex<Vec<Event>>,
    trace: u64,
) -> Vec<Value> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Event::Trace { trace: found, record, .. } if *found == trace => Some(record),
            _ => None,
        })
        .map(|record| serde_json::from_str(&serde_json::to_string(record).unwrap()).unwrap())
        .collect()
}

/// The lines of the trace file in `graph` whose header has `trace`.
fn file(
    dir: &Path,
    graph: &str,
    trace: u64,
) -> Option<Vec<Value>> {
    let logs = dir.join(format!("{graph}.ctx.logs"));
    for entry in fs::read_dir(logs).unwrap() {
        let text = fs::read_to_string(entry.unwrap().path()).unwrap();
        let lines: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        if lines[0]["trace"] == trace {
            return Some(lines);
        }
    }
    None
}

fn streams(events: &Mutex<Vec<Event>>) -> Vec<u64> {
    let mut ids: Vec<u64> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Event::Trace { trace, .. } => Some(*trace),
            _ => None,
        })
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

fn assert_equal_to_file(
    events: &Mutex<Vec<Event>>,
    dir: &Path,
    graphs: &[&str],
    trace: u64,
) {
    let live = live(events, trace);
    let file = graphs
        .iter()
        .find_map(|graph| file(dir, graph, trace))
        .unwrap_or_else(|| panic!("no trace file with trace {trace}"));
    assert_eq!(file[0]["rec"], "header");
    assert_eq!(file.last().unwrap()["rec"], "footer");
    assert!(live.len() > 10);
    assert_eq!(live.len(), file.len() - 2);
    for (index, (live, file)) in live.iter().zip(&file[1..]).enumerate() {
        assert_eq!(live, file, "record {index} of stream {trace}");
    }
}

#[test]
fn live_records_equal_the_request_trace_file() {
    context_telemetry::test::init();
    let dir = tempfile::tempdir().unwrap();
    let (sink, events) = collector();
    let host = host(dir.path(), sink, 8192);
    read(&host, "g", 1, "abcab");
    thread::sleep(Duration::from_millis(100));
    assert!(events.lock().unwrap().is_empty(), "nobody watches: nothing is sent");

    let _watch = host.watch_traces();
    read(&host, "g", 2, "abcabcab");
    wait_for_streams(&events, 1);
    let streams = streams(&events);
    assert_eq!(streams.len(), 1);
    assert_equal_to_file(&events, dir.path(), &["g"], streams[0]);
}

#[test]
fn concurrent_requests_make_distinguishable_streams_each_equal_to_its_file() {
    context_telemetry::test::init();
    let dir = tempfile::tempdir().unwrap();
    let (sink, events) = collector();
    let host = host(dir.path(), sink, 8192);
    let _watch = host.watch_traces();
    thread::scope(|scope| {
        for graph in ["g", "h"] {
            let host = host.clone();
            // The same request id on both: only the stream tells them apart.
            scope.spawn(move || read(&host, graph, 7, "abcabcabcabcab"));
        }
    });
    wait_for_streams(&events, 2);
    let streams = streams(&events);
    assert_eq!(streams.len(), 2, "one stream per request");
    for trace in streams {
        assert_equal_to_file(&events, dir.path(), &["g", "h"], trace);
    }
}

#[test]
fn a_slow_subscriber_does_not_block_the_request_and_sees_the_lag() {
    context_telemetry::test::init();
    let dir = tempfile::tempdir().unwrap();
    let (blocked, gate) = mpsc::channel::<()>();
    let (seen, lagged) = mpsc::channel::<u64>();
    let gate = Mutex::new(gate);
    let sink: context_api::EventSink = Arc::new(move |event: &Event| match event {
        Event::Trace { .. } => {
            let _ = gate.lock().unwrap().recv();
        },
        Event::Lagged { skipped } => {
            let _ = seen.send(*skipped);
        },
        _ => {},
    });
    let host = host(dir.path(), sink, 4);
    let _watch = host.watch_traces();
    let (done, finished) = mpsc::channel();
    let reader = host.clone();
    let text = "abcabcabcab";
    thread::spawn(move || {
        read(&reader, "g", 1, text);
        let _ = done.send(());
    });
    finished.recv_timeout(Duration::from_secs(15)).expect("the read finishes while the subscriber is blocked");
    drop(blocked);
    let skipped = lagged.recv_timeout(Duration::from_secs(10)).expect("the subscriber is told it lagged");
    assert!(skipped > 0);
}
