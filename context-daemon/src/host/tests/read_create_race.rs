use super::super::access::Access;
use super::*;
use crate::work::{Kind, Phase, Work, WorkContext};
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

#[test]
fn create_and_read_create_reconcile_graph_changes_ahead_in_the_queue() {
    for (create, initially_present) in [(false, true), (false, false), (true, true), (true, false)]
    {
        let dir = tempfile::tempdir().unwrap();
        let host = Host::with_clock(
            GraphsConfig::new(dir.path()),
            HostConfig::this_process(),
            Arc::new(TickClock {
                start: Instant::now(),
                ticks: AtomicU64::new(0),
            }),
        );
        let run = |command| {
            host.execute(
                Caller::Anonymous,
                Request::new(command),
                &ExecOptions::default(),
            )
        };
        if initially_present {
            assert!(
                run(Command::New {
                    graph: "g".into(),
                    overwrite: false
                })
                .is_ok()
            );
            assert!(
                run(Command::Close {
                    graph: "g".into(),
                    save: true
                })
                .is_ok()
            );
        }

        let key = host.inner.key("g").unwrap();
        let run_id = host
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
        let blocker = RunGuard::new(&host.inner, &key, &run_id, None);
        let preceding = if initially_present {
            Command::Delete { graph: "g".into() }
        } else {
            Command::New {
                graph: "g".into(),
                overwrite: false,
            }
        };
        let inputs = vec![Input::Text {
            text: "abc".repeat(20),
            label: None,
        }];
        let read = if create {
            Command::Create {
                graph: "g".into(),
                inputs,
                split: Split::None,
                overwrite: true,
            }
        } else {
            Command::Read {
                graph: "g".into(),
                inputs,
                split: Split::None,
                create: true,
                save: SavePolicy::Now,
                steps: false,
            }
        };
        let new_work = Work::for_command_with_context(&read, WorkContext::default());
        let new_size = new_work
            .phases()
            .iter()
            .find(|p| p.kind == Kind::Save)
            .unwrap()
            .sample_size();
        let initial_size = std::fs::metadata(&key.location.path)
            .ok()
            .map(|m| m.len() as f64);
        let prior_wait = Recorder::default();
        let read_wait = Recorder::default();
        let stepper = stepper();
        thread::scope(|scope| {
            let blocker = blocker;
            let _release = stepper.release_on_drop();
            let prior = scope.spawn(|| {
                host.execute(
                    Caller::Anonymous,
                    Request::with_id(2, preceding),
                    &prior_wait.opts(),
                )
            });
            prior_wait.wait_for(|events| !waits(events).is_empty());
            let wait_sink = read_wait.opts().on_event.unwrap();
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
                host_ref.execute(Caller::Anonymous, Request::with_id(3, read), &opts)
            });
            read_wait.wait_for(|events| !waits(events).is_empty());
            {
                let state = host.inner.lock();
                let ticket = state.access[&key.location.path]
                    .queue
                    .iter()
                    .find(|ticket| ticket.request == Some(3))
                    .unwrap();
                assert_eq!(
                    ticket.work.phases().iter().any(|p| p.kind == Kind::Load),
                    initially_present && !create
                );
                assert_eq!(
                    ticket
                        .work
                        .phases()
                        .iter()
                        .any(|p| p.kind == Kind::ReadCreate),
                    !initially_present && !create
                );
                let save = ticket
                    .work
                    .phases()
                    .iter()
                    .find(|p| p.kind == Kind::Save)
                    .unwrap();
                assert_eq!(
                    save.sample_size(),
                    if create { new_size } else { initial_size.unwrap_or(new_size) }
                );
            }
            drop(blocker);
            assert!(prior.join().unwrap().is_ok());
            stepper.next();
            {
                let state = host.inner.lock();
                let running = state.access[&key.location.path]
                    .running
                    .iter()
                    .find(|running| running.request == Some(3))
                    .unwrap();
                let work = running.progress.with_tracker(|tracker| tracker.work().clone());
                let phases = work.phases();
                assert!(!phases.iter().any(|p| p.kind == Kind::Load));
                assert_eq!(
                    phases.iter().filter(|p| p.kind == Kind::ReadCreate).count(),
                    usize::from(initially_present && !create)
                );
                let kinds: Vec<_> = phases.iter().map(|p| p.kind).collect();
                assert_eq!(
                    kinds,
                    if create {
                        vec![Kind::Create, Kind::Read, Kind::Save]
                    } else if initially_present {
                        vec![Kind::ReadCreate, Kind::Read, Kind::Save]
                    } else {
                        vec![Kind::Read, Kind::Save]
                    }
                );
                let save = phases.iter().find(|p| p.kind == Kind::Save).unwrap();
                let expected = if create || initially_present {
                    new_size
                } else {
                    std::fs::metadata(&key.location.path).unwrap().len() as f64
                };
                assert_eq!(save.sample_size(), expected);
            }
            stepper.finish();
            assert!(reading.join().unwrap().is_ok());
        });
        let state = host.inner.lock();
        assert_eq!(
            state.models[&crate::host::state::ModelKey::graph(&key.location.path)].sample_count(Kind::ReadCreate),
            usize::from(initially_present && !create)
        );
        assert_eq!(
            state.models[&crate::host::state::ModelKey::graph(&key.location.path)].sample_count(Kind::Create),
            usize::from(create)
        );
    }
}
