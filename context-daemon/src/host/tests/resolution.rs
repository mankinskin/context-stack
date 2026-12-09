use super::*;
use crate::host::state::ModelKey;
use crate::work::Kind;
use std::sync::atomic::AtomicU64;

pub(super) struct TickClock {
    pub(super) start: Instant,
    pub(super) ticks: AtomicU64,
}

impl Clock for TickClock {
    fn now(&self) -> Instant {
        self.start + Duration::from_millis(self.ticks.fetch_add(1, Ordering::SeqCst))
    }

    fn unix_ms(&self) -> u64 {
        1_800_000_000_000
    }
}

#[test]
fn host_trains_resolution_only_after_successful_read_and_create() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    std::fs::write(&path, "ab\ncd").unwrap();
    let mut config = SessionConfig::new(dir.path());
    config.allow_fs = Some(dir.path().to_path_buf());
    let host = Host::with_clock(
        config,
        HostConfig::this_process(),
        Arc::new(TickClock {
            start: Instant::now(),
            ticks: AtomicU64::new(0),
        }),
    );
    let inputs = || {
        vec![
            Input::File {
                path: path.display().to_string(),
            },
            Input::Text {
                text: "é".into(),
                label: None,
            },
        ]
    };
    let create = || Command::Create {
        graph: "g".into(),
        inputs: inputs(),
        split: Split::Lines,
        overwrite: false,
    };
    let execute = |command| {
        host.execute(
            Caller::Anonymous,
            Request::new(command),
            &ExecOptions::default(),
        )
    };
    assert!(execute(create()).is_ok());
    let key = host.inner.key("g").unwrap();
    let counts = || {
        let state = host.inner.lock();
        let models = state.models.get(&ModelKey::graph(&key.location.path)).unwrap();
        (
            models.sample_count(Kind::Resolve),
            models.sample_count(Kind::Create),
            models.sample_count(Kind::Read),
        )
    };
    assert_eq!(counts(), (1, 1, 3));
    assert!(!execute(create()).is_ok());
    assert_eq!(counts(), (1, 1, 3));
    assert!(
        execute(Command::Read {
            graph: "g".into(),
            inputs: inputs(),
            split: Split::Lines,
            create: false,
            save: SavePolicy::Defer,
            steps: false,
        })
        .is_ok()
    );
    assert_eq!(counts(), (2, 1, 6));
}

#[test]
fn read_create_records_graph_creation_only_when_needed() {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::with_clock(
        SessionConfig::new(dir.path()),
        HostConfig::this_process(),
        Arc::new(TickClock {
            start: Instant::now(),
            ticks: AtomicU64::new(0),
        }),
    );
    let command = || Command::Read {
        graph: "new".into(),
        inputs: vec![Input::Text { text: "abc".into(), label: None }],
        split: Split::None,
        create: true,
        save: SavePolicy::Defer,
        steps: false,
    };
    let key = host.inner.key("new").unwrap();
    let before = host.inner.work_context(&key, &command()).unwrap();
    let work = crate::work::Work::for_command_with_context(&command(), before);
    assert!(work.phases().iter().any(|phase| phase.kind == Kind::ReadCreate));
    let run = || host.execute(Caller::Anonymous, Request::new(command()), &ExecOptions::default());
    assert!(run().is_ok());
    assert!(run().is_ok());
    let state = host.inner.lock();
    assert_eq!(state.models[&ModelKey::graph(&key.location.path)].sample_count(Kind::ReadCreate), 1);
    assert_eq!(state.models[&ModelKey::graph(&key.location.path)].sample_count(Kind::Create), 0);
}
