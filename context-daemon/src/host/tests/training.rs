use super::*;
use crate::host::state::ModelKey;
use crate::graphs::SaveMode;
use context_api::types::VertexRef;
use crate::work::{
    Kind,
    Work,
};
use std::sync::atomic::AtomicU64;

struct TickClock {
    start: Instant,
    ticks: AtomicU64,
}

impl Clock for TickClock {
    fn now(&self) -> Instant {
        self.start + Duration::from_millis(self.ticks.fetch_add(1, Ordering::SeqCst))
    }

    fn unix_ms(&self) -> u64 {
        1_800_000_000_000
    }
}

fn host_with_tick_clock(config: GraphsConfig) -> Host {
    Host::with_clock(
        config,
        HostConfig::this_process(),
        Arc::new(TickClock {
            start: Instant::now(),
            ticks: AtomicU64::new(0),
        }),
    )
}

fn execute(
    host: &Host,
    command: Command,
) -> bool {
    host.execute(Caller::Anonymous, Request::new(command), &ExecOptions::default()).is_ok()
}

fn count(
    host: &Host,
    path: &std::path::Path,
    kind: Kind,
) -> usize {
    let state = host.inner.lock();
    state
        .models
        .get(&ModelKey::Graph(path.to_path_buf()))
        .map_or(0, |models| models.sample_count(kind))
}

#[test]
fn failed_request_after_cold_load_does_not_train_the_load() {
    let dir = tempfile::tempdir().unwrap();
    let host = host_with_tick_clock(GraphsConfig::new(dir.path()));
    assert!(execute(&host, Command::New { graph: "g".into(), overwrite: false }));
    assert!(execute(&host, read("g", &["abcabd".into()])));
    host.close(Caller::Anonymous, "g", false, false, &ExecOptions::default()).unwrap();
    let path = host.inner.key("g").unwrap().location.path;
    let before = count(&host, &path, Kind::Load);
    let failing = Command::Vertex {
        graph: "g".into(),
        vertex: VertexRef::Index(9999),
        limits: Default::default(),
    };
    assert!(!execute(&host, failing));
    assert_eq!(count(&host, &path, Kind::Load), before);
    assert!(execute(&host, search("g")));
    assert_eq!(count(&host, &path, Kind::Load), before);
}

#[test]
fn successful_cold_load_trains_the_load_once() {
    let dir = tempfile::tempdir().unwrap();
    let host = host_with_tick_clock(GraphsConfig::new(dir.path()));
    assert!(execute(&host, Command::New { graph: "g".into(), overwrite: false }));
    assert!(execute(&host, read("g", &["abcabd".into()])));
    host.close(Caller::Anonymous, "g", false, false, &ExecOptions::default()).unwrap();
    let path = host.inner.key("g").unwrap().location.path;
    let before = count(&host, &path, Kind::Load);
    assert!(execute(&host, search("g")));
    assert_eq!(count(&host, &path, Kind::Load), before + 1);
}

#[test]
fn auto_save_is_planned_and_trained_after_a_runtime_switch_to_on_write() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = GraphsConfig::new(dir.path());
    config.save = SaveMode::Manual;
    let host = host_with_tick_clock(config);
    assert!(execute(&host, Command::New { graph: "g".into(), overwrite: false }));
    host.graphs().set_save_mode(SaveMode::OnWrite);
    let command = read("g", &["abcabd".into()]);
    let key = host.inner.key("g").unwrap();
    let context = host.inner.work_context(&key).unwrap();
    let work = Work::for_command_with_context(&command, context);
    assert!(work.phases().iter().any(|phase| phase.kind == Kind::Save));
    let before = count(&host, &key.location.path, Kind::Save);
    assert!(execute(&host, command));
    assert_eq!(count(&host, &key.location.path, Kind::Save), before + 1);
}
