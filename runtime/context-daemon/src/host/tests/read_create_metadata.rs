use super::super::access::Access;
use super::*;
use crate::work::{Kind, Phase, Work};

#[test]
fn read_create_propagates_admission_metadata_errors_and_releases_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = events.clone();
    let mut config = HostConfig::this_process();
    config.events = Some(Arc::new(move |event| {
        captured.lock().unwrap().push(event.clone())
    }));
    let host = Host::new(GraphsConfig::new(dir.path()), config);
    for command in [
        Command::New {
            graph: "g".into(),
            overwrite: false,
        },
        Command::Close {
            graph: "g".into(),
            save: true,
        },
    ] {
        assert!(
            host.execute(
                Caller::Anonymous,
                Request::new(command),
                &ExecOptions::default()
            )
            .is_ok()
        );
    }
    let key = host.inner.key("g").unwrap();
    let id = host
        .inner
        .queue_write(
            AdmitRequest {
                key: &key,
                tenant: None,
                access: Access::Write,
                work: Work::single(Phase::Running, Kind::New, 1.0),
                lease: None,
                request: None,
            },
            &ExecOptions::default(),
        )
        .unwrap();
    let blocker = RunGuard::new(&host.inner, &key, &id, None);
    let waiting = Recorder::default();
    thread::scope(|scope| {
        let blocker = blocker;
        let request = scope.spawn(|| {
            host.execute(
                Caller::Anonymous,
                Request::with_id(
                    7,
                    Command::Read {
                        graph: "g".into(),
                        inputs: vec![],
                        split: Split::None,
                        create: true,
                        save: SavePolicy::Defer,
                        steps: false,
                    },
                ),
                &waiting.opts(),
            )
        });
        waiting.wait_for(|events| !waits(events).is_empty());
        std::fs::remove_file(&key.location.path).unwrap();
        std::os::unix::fs::symlink(&key.location.path, &key.location.path).unwrap();
        drop(blocker);
        assert!(!request.join().unwrap().is_ok());
    });
    let state = host.inner.lock();
    let graph = &state.access[&key.location.path];
    assert!(graph.running.is_empty() && graph.queue.is_empty() && graph.writer.is_none());
    assert_eq!(
        state
            .models
            .get(&crate::host::state::ModelKey::graph(&key.location.path))
            .map_or(0, |m| m.sample_count(Kind::ReadCreate)),
        0
    );
    drop(state);
    assert!(!events.lock().unwrap().iter().any(|event| matches!(
        event, Event::GraphBusy { holder, .. } if holder.request == Some(7)
    )));
}
