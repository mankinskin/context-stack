mod events;
mod leases;
mod locks;
mod pending;
mod plan;

use std::{
    sync::{
        Arc,
        Mutex as StdMutex,
    },
    thread,
    time::Duration,
};

use super::*;
use context_api::{
    command::{
        Command,
        CommandResult,
        Request,
        Response,
    },
    error::ErrorKind,
    types::{
        GraphSummary,
        Input,
        SavePolicy,
        Split,
    },
};

use crate::store::OpenMode;
fn session(keep_open: bool) -> (tempfile::TempDir, Graphs) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = GraphsConfig::new(dir.path());
    config.keep_open = keep_open;
    (dir, Graphs::new(config))
}

fn run(
    session: &Graphs,
    command: Command,
) -> Result<CommandResult, context_api::ErrorResponse> {
    session.execute(Request::new(command)).into_result()
}

fn text(t: &str) -> Input {
    Input::Text {
        text: t.into(),
        label: None,
    }
}

fn read(
    graph: &str,
    inputs: Vec<Input>,
) -> Command {
    Command::Read {
        graph: graph.into(),
        inputs,
        split: Split::None,
        create: false,
        save: SavePolicy::Auto,
        steps: false,
    }
}

fn info(
    session: &Graphs,
    graph: &str,
) -> GraphSummary {
    match run(session, Command::Info { graph: graph.into() }).unwrap() {
        CommandResult::Graph(summary) => summary,
        other => panic!("{other:?}"),
    }
}

#[test]
fn one_shot_create_read_info() {
    let (_dir, session) = session(false);
    run(&session, Command::New { graph: "g".into(), overwrite: false }).unwrap();
    let report = match run(&session, read("g", vec![text("abcabca"), text("")])).unwrap() {
        CommandResult::Read(report) => report,
        other => panic!("{other:?}"),
    };
    assert_eq!(report.inputs.len(), 1);
    assert_eq!(report.inputs[0].token.label, "abcabca");
    assert_eq!(report.skipped, ["<text>"]);
    assert!(report.saved.is_some());
    let summary = info(&session, "g");
    assert_eq!((summary.input_count, summary.total_input_chars), (1, 7));
    assert_eq!(summary.vertex_count, report.vertex_count_after);
    assert!(!summary.open);
}

/// Responses decode from their JSON (clients of a server).
#[test]
fn responses_round_trip_through_json() {
    let (_dir, session) = session(false);
    run(&session, Command::Create { graph: "g".into(), inputs: vec![text("abcabca")], split: Split::None, overwrite: false }).unwrap();
    let response = session.execute(Request::new(Command::Info { graph: "g".into() }));
    assert!(response.is_ok());
    let json = serde_json::to_string(&response).unwrap();
    assert_eq!(serde_json::from_str::<Response>(&json).unwrap(), response);
}

#[test]
fn errors_map_to_kinds() {
    let (_dir, session) = session(false);
    assert_eq!(run(&session, read("missing", vec![text("a")])).unwrap_err().kind, ErrorKind::NotFound);
    let mut create = read("missing", vec![text("ab")]);
    if let Command::Read { create, .. } = &mut create {
        *create = true;
    }
    run(&session, create).unwrap();
    let err = run(&session, Command::New { graph: "missing".into(), overwrite: false }).unwrap_err();
    assert_eq!(err.kind, ErrorKind::AlreadyExists);
    let err = run(&session, read("missing", vec![Input::File { path: "/etc/hostname".into() }])).unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidInput);
}

#[test]
fn kept_open_graphs_lock_other_sessions_and_save_on_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = GraphsConfig::new(dir.path());
    config.keep_open = true;
    config.save = SaveMode::Manual;
    let mut server = Graphs::new(config);
    let events = Arc::new(StdMutex::new(Vec::new()));
    let sink = events.clone();
    server.set_event_sink(Arc::new(move |event: &Event| sink.lock().unwrap().push(event.clone())));
    run(&server, Command::New { graph: "g".into(), overwrite: false }).unwrap();
    run(&server, read("g", vec![text("abcabc")])).unwrap();
    assert!(info(&server, "g").dirty);

    let (_other_dir, _) = session(false);
    let client = Graphs::new(GraphsConfig::new(dir.path()));
    let err = run(&client, read("g", vec![text("x")])).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Locked);

    server.shutdown().unwrap();
    assert_eq!(info(&client, "g").input_count, 1);
    let events = events.lock().unwrap();
    assert!(events.iter().any(|e| matches!(e, Event::GraphChanged { new_inputs, .. } if new_inputs == &[0])));
    assert!(events.iter().any(|e| matches!(e, Event::Saved { .. })));
}


#[test]
fn import_in_one_shot_mode() {
    let (_dir, session) = session(false);
    run(&session, Command::Create { graph: "a".into(), inputs: vec![text("abcabc")], split: Split::None, overwrite: false }).unwrap();
    let data = match run(&session, Command::Export { graph: "a".into(), format: context_api::types::ExportFormat::Native, gate: Default::default() }).unwrap() {
        CommandResult::Export(export) => export.data,
        other => panic!("{other:?}"),
    };
    let imported = run(&session, Command::Import { graph: "b".into(), data: context_api::types::ImportData::Native { base64: data }, overwrite: false }).unwrap();
    assert!(matches!(imported, CommandResult::Graph(summary) if summary.input_count == 1));
    assert_eq!(info(&session, "b").vertex_count, info(&session, "a").vertex_count);
}

#[test]
fn busy_graphs_are_kept_open() {
    let (_dir, session) = session(true);
    let mut config = session.config().clone();
    config.save = SaveMode::Manual;
    let session = Graphs::new(config);
    run(&session, Command::New { graph: "g".into(), overwrite: false }).unwrap();
    run(&session, read("g", vec![text("abab")])).unwrap();
    let in_use = session.loaded("g", OpenMode::Shared).unwrap();
    for command in [
        Command::Delete { graph: "g".into() },
        Command::New { graph: "g".into(), overwrite: true },
    ] {
        let err = run(&session, command).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Locked);
        assert!(err.message.contains("in use"), "{}", err.message);
    }
    drop(in_use);
    let summary = info(&session, "g");
    assert!(summary.open && summary.dirty && summary.input_count == 1);
    run(&session, Command::Delete { graph: "g".into() }).unwrap();
}

#[test]
fn graph_paths_need_permission() {
    let (dir, session) = session(false);
    let outside = tempfile::tempdir().unwrap();
    let path = outside.path().join("x.ctx").display().to_string();
    let err = run(&session, Command::New { graph: path.clone(), overwrite: false }).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Forbidden);
    run(&session, Command::New { graph: "notes-ctx".into(), overwrite: false }).unwrap();

    let mut config = GraphsConfig::new(dir.path());
    config.allow_fs = Some(dir.path().to_path_buf());
    let below = Graphs::new(config.clone());
    let inside = dir.path().join("sub.ctx").display().to_string();
    run(&below, Command::New { graph: inside, overwrite: false }).unwrap();
    assert_eq!(run(&below, Command::New { graph: path.clone(), overwrite: false }).unwrap_err().kind, ErrorKind::Forbidden);

    config.allow_graph_paths = true;
    run(&Graphs::new(config), Command::New { graph: path, overwrite: false }).unwrap();
}

#[test]
fn deeply_nested_reads_do_not_overflow() {
    let (_dir, session) = session(false);
    // Every prefix of a run of one char is a vertex: nesting depth = length.
    // Inline commands first overflow at depth 3 on this 64 KiB caller stack.
    let length = 3 + 8;
    let run_of_a = "a".repeat(length);
    let response = std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(move || {
            run(&session, Command::Create { graph: "g".into(), inputs: vec![text(&run_of_a)], split: Split::None, overwrite: false })
        })
        .unwrap()
        .join()
        .unwrap();
    assert!(matches!(response, Ok(CommandResult::Read(report)) if report.inputs[0].chars == length));
}

#[test]
fn vertex_inputs_validate() {
    let (_dir, session) = session(false);
    run(&session, Command::Create { graph: "g".into(), inputs: vec![text("abcabca"), text("bcab")], split: Split::None, overwrite: false }).unwrap();
    match run(&session, Command::Vertex { graph: "g".into(), vertex: context_api::types::VertexRef::Text("abca".into()), limits: Default::default() }).unwrap() {
        CommandResult::Vertex(vertex) => {
            assert_eq!(vertex.token.label, "abca");
            assert!(!vertex.is_atom && !vertex.parents.is_empty());
        },
        other => panic!("{other:?}"),
    }
    match run(&session, Command::Validate { graph: "g".into() }).unwrap() {
        CommandResult::Validation(report) => assert!(report.valid, "{report:?}"),
        other => panic!("{other:?}"),
    }
    match run(&session, Command::Inputs { graph: "g".into(), limits: Default::default() }).unwrap() {
        CommandResult::Inputs(list) => assert_eq!(list.items.iter().map(|i| i.width).collect::<Vec<_>>(), [7, 4]),
        other => panic!("{other:?}"),
    }
}
