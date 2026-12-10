//! A query reads the graph guard, then the pending inputs, then the metadata.

use std::sync::atomic::{
    AtomicBool,
    Ordering,
};

use super::*;
use context_format::native::GraphMeta;
use crate::{
    graphs::PendingSource,
};
use context_api::types::InputRecord;

fn loaded(
    session: &Graphs,
    graph: &str,
) -> Arc<LoadedGraph> {
    let location = session.store().resolve(graph).unwrap();
    session.find_loaded(&location).expect("the graph stays loaded")
}

fn setup() -> (tempfile::TempDir, Graphs, Arc<LoadedGraph>) {
    let (dir, session) = session(true);
    run(&session, Command::New { graph: "g".into(), overwrite: false }).unwrap();
    run(&session, read("g", vec![text("abcabca")])).unwrap();
    let slot = loaded(&session, "g");
    (dir, session, slot)
}

#[test]
fn metadata_published_while_the_source_runs_is_seen() {
    let (_dir, session, slot) = setup();
    let source: PendingSource = Arc::new({
        let slot = slot.clone();
        move || {
            let mut meta: GraphMeta = (*slot.meta()).clone();
            meta.inputs.push(InputRecord {
                id: 1,
                label: "late".into(),
                token: 0,
                width: 1,
                read_at: String::new(),
                vertex: None,
            });
            *slot.meta.write().unwrap() = Arc::new(meta);
            PendingInputs::default()
        }
    });
    let response = session.execute_with(
        Request::new(Command::Inputs { graph: "g".into(), limits: Default::default() }),
        source,
    );
    let Ok(CommandResult::Inputs(list)) = response.into_result() else {
        panic!("inputs failed");
    };
    assert_eq!(list.total, 2, "the metadata is read after the pending inputs");
}

#[test]
fn the_source_runs_with_the_graph_held() {
    let (_dir, session, slot) = setup();
    let written = Arc::new(AtomicBool::new(false));
    let writers = Arc::new(StdMutex::new(Vec::new()));
    let source: PendingSource = Arc::new({
        let (slot, written, writers) = (slot.clone(), written.clone(), writers.clone());
        move || {
            let (slot, flag) = (slot.clone(), written.clone());
            writers.lock().unwrap().push(thread::spawn(move || {
                drop(slot.graph.write());
                flag.store(true, Ordering::SeqCst);
            }));
            thread::sleep(Duration::from_millis(100));
            assert!(
                !written.load(Ordering::SeqCst),
                "the graph was writable while the pending inputs were read"
            );
            PendingInputs::default()
        }
    });
    run_validate(&session, source);
    for writer in writers.lock().unwrap().drain(..) {
        writer.join().unwrap();
    }
    assert!(written.load(Ordering::SeqCst));
}

fn run_validate(
    session: &Graphs,
    source: PendingSource,
) {
    let response = session.execute_with(Request::new(Command::Validate { graph: "g".into() }), source);
    assert!(response.is_ok(), "{response:?}");
}
