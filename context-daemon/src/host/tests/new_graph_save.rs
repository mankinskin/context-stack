use super::super::cost::{
    Access,
    Cost,
};
use super::*;
use crate::work::{
    Kind,
    Phase,
    Work,
};

#[test]
fn file_growth_while_queued_refines_new_graph_save_estimate() {
    for create in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input");
        std::fs::write(&path, "x\n".repeat(50)).unwrap();
        let mut config = SessionConfig::new(dir.path());
        config.allow_fs = Some(dir.path().to_path_buf());
        let host = Host::new(config, HostConfig::this_process());
        let inputs = vec![
            Input::Text {
                text: "é".into(),
                label: None,
            },
            Input::File {
                path: path.display().to_string(),
            },
        ];
        let command = if create {
            Command::Create {
                graph: "g".into(),
                inputs,
                split: Split::Lines,
                overwrite: false,
            }
        } else {
            Command::Read {
                graph: "g".into(),
                inputs,
                split: Split::Lines,
                create: true,
                save: SavePolicy::Now,
                steps: false,
            }
        };
        let key = host.inner.key("g").unwrap();
        let save_index = |work: &Work| {
            work.phases()
                .iter()
                .position(|p| p.kind == Kind::Save)
                .unwrap()
        };
        let id = host
            .inner
            .queue_write(
                None,
                &key,
                Access::Write,
                Cost::Zero,
                Work::single(Phase::Running, Kind::New, 1.0),
                None,
                None,
                None,
                &ExecOptions::default(),
            )
            .unwrap();
        let blocker = RunGuard::new(&host.inner, &key, id, None);
        let waiting = Recorder::default();
        let stepper = stepper();
        thread::scope(|scope| {
            let blocker = blocker;
            let _release = stepper.release_on_drop();
            let wait_sink = waiting.opts().on_event.unwrap();
            let step_sink = stepper.opts().on_event.unwrap();
            let opts = ExecOptions {
                on_event: Some(Arc::new(move |event| {
                    wait_sink(event);
                    step_sink(event);
                })),
                ..Default::default()
            };
            let host_ref = &host;
            let reading = scope.spawn(move || {
                host_ref.execute(Caller::Anonymous, Request::with_id(4, command), &opts)
            });
            waiting.wait_for(|events| !waits(events).is_empty());
            let initial = {
                let state = host.inner.lock();
                let ticket = state.graphs[&key.location.path]
                    .queue
                    .iter()
                    .find(|ticket| ticket.request == Some(4))
                    .unwrap();
                ticket.work.phases()[save_index(&ticket.work)].sample_size()
            };
            std::fs::write(&path, "x\n".repeat(100)).unwrap();
            drop(blocker);
            stepper.next();
            let actual = {
                let state = host.inner.lock();
                let running = state.graphs[&key.location.path]
                    .running
                    .iter()
                    .find(|run| run.request == Some(4))
                    .unwrap();
                let tracker = &running.work_tracker;
                tracker.phase_size(save_index(tracker.work())).unwrap()
            };
            assert!((actual / initial - 202.0 / 102.0).abs() < 1e-10);
            stepper.finish();
            assert!(reading.join().unwrap().is_ok());
        });
    }
}
