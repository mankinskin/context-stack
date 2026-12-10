use super::*;
use super::super::{
    access::Access,
    state::ModelKey,
};
use crate::work::{
    Event as WorkEvent,
    Fixed,
    Kind,
    Models,
    Sample,
    Work,
    WorkTracker,
};

/// §8 D2: two shared holders query concurrently while a read runs.
#[test]
fn shared_holders_query_while_a_read_runs() {
    let f = fixture();
    f.create("g");
    let (a, _) = f.tenant("a");
    let (b, _) = f.tenant("b");
    for tenant in [a, b] {
        f.lease(tenant, LeaseMode::Shared);
    }
    let stepper = stepper();
    thread::scope(|s| {
        let _release = stepper.release_on_drop();
        let reader = s.spawn(|| {
            f.host.execute(Caller::Tenant(a), Request::with_id(1, read("g", &["xy".repeat(100)])), &stepper.opts())
        });
        stepper.next();
        let f = &f;
        let queries: Vec<_> = [a, b]
            .into_iter()
            .map(|tenant| s.spawn(move || f.run(Caller::Tenant(tenant), search("g"))))
            .collect();
        for query in queries {
            query.join().unwrap().unwrap();
        }
        assert!(!reader.is_finished(), "the queries returned while the read runs");
        stepper.finish();
        assert!(reader.join().unwrap().is_ok());
    });
}

/// §8 D2: a queued read gets `wait` events following the running read's
/// ETA, a third read is at position 2 with an estimate at least the
/// second's, with a finite initial estimate before the read reports
/// progress; waits end with `wait_end`.
#[test]
fn queued_reads_wait_with_estimates_of_the_running_read() {
    let f = fixture();
    f.run(Caller::Anonymous, Command::New { graph: "g".into(), overwrite: false }).unwrap();
    // Match the fake reader's rate in the model captured at admission.
    let path = f.host.inner.key("g").unwrap().location.path;
    let mut models = Models::default();
    models.train(Sample::new(Kind::Read, 200.0, Duration::from_secs(5)));
    f.host.inner.lock().models.insert(ModelKey::graph(&path), models.into());
    let (a, a_reg) = f.tenant("a");
    let (b, _) = f.tenant("b");
    let (c, _) = f.tenant("c");
    // Four inputs of 200 chars at 40 chars per second of the test clock.
    let inputs: Vec<String> = ["ab", "cd", "ef", "gh"].iter().map(|pair| pair.repeat(100)).collect();
    let stepper = timed_stepper(Some((f.clock.clone(), 40)));
    let (b_events, c_events) = (Recorder::default(), Recorder::default());
    let latest_eta = |events: &[Event]| waits(events).last().and_then(|wait| wait.2);
    thread::scope(|s| {
        let _release = stepper.release_on_drop();
        let reader = s.spawn(|| f.host.execute(Caller::Tenant(a), Request::with_id(1, read("g", &inputs)), &stepper.opts()));
        stepper.next();
        let second = s.spawn(|| {
            f.host.execute(Caller::Tenant(b), Request::with_id(2, read("g", &["xyz".repeat(34)])), &b_events.opts())
        });
        let first = waits(&b_events.wait_for(|e| !waits(e).is_empty()))[0].clone();
        assert_eq!((first.0, first.1), (WaitReason::WriterQueue, 1));
        assert!(first.2.is_some(), "initial work has a finite estimate");
        let holder = first.3.unwrap();
        assert_eq!((holder.public_id, holder.request), (Some(a_reg.public_id.clone()), Some(1)));
        let third = s.spawn(|| {
            f.host.execute(Caller::Tenant(c), Request::with_id(3, read("g", &["uvw".repeat(10)])), &c_events.opts())
        });
        let first = waits(&c_events.wait_for(|e| !waits(e).is_empty()))[0].clone();
        assert_eq!(first.1, 2);
        assert!(first.2.is_some());

        // Input 0 read: 200 of 800 chars in 5 s, 15 s left. The waits
        // follow the running read's estimate once it is recorded.
        stepper.step_to_input(1);
        // The estimate depends on when the stepper's events arrive; within the
        // tolerance of `assert_eta`.
        let near = |expected: f64| move |eta: u64| (eta as f64 - expected).abs() <= ETA_ANCHOR_TOLERANCE * expected;
        let eta_b = latest_eta(&b_events.wait_for(|e| latest_eta(e).is_some_and(near(15_000.0))));
        assert_eta(eta_b, Duration::from_secs(15));
        // Behind it: 102 chars at the running read's 40 chars per second.
        let behind_b = |e: &[Event]| latest_eta(e).is_some_and(near(17_550.0));
        let (_, position, eta_c, _) = waits(&c_events.wait_for(behind_b)).last().unwrap().clone();
        assert_eq!(position, 2);
        assert!(eta_c.unwrap() >= eta_b.unwrap(), "{eta_c:?} < {eta_b:?}");

        // Input 1 read: 400 of 800 chars in 10 s, 10 s left.
        stepper.step_to_input(2);
        let later = latest_eta(&b_events.wait_for(|e| latest_eta(e).is_some_and(near(10_000.0))));
        assert_eta(later, Duration::from_secs(10));

        stepper.finish();
        assert!(reader.join().unwrap().is_ok());
        assert!(second.join().unwrap().is_ok());
        assert!(third.join().unwrap().is_ok());
    });
    assert!(ended(&b_events.events()), "{:?}", b_events.events());
    assert!(ended(&c_events.events()), "{:?}", c_events.events());
}

#[test]
fn blocked_close_has_estimates_behind_a_write_and_a_search() {
    let f = fixture();
    let inner = &f.host.inner;
    let key = inner.key("g").unwrap();
    let write = Command::New {
        graph: "g".into(),
        overwrite: false,
    };
    f.run(Caller::Anonymous, write.clone()).unwrap();
    let search = search("g");
    let opts = ExecOptions::default();
    let events = Recorder::default();
    let mut models = Models::default();
    models.train(Sample::new(Kind::New, 1.0, Duration::from_secs(6)));
    models.train(Sample::new(Kind::Search, 1.0, Duration::from_secs(8)));
    inner.lock().models.insert(ModelKey::graph(&key.location.path), models.into());

    thread::scope(|s| {
        let writer = inner.queue_write(
            AdmitRequest {
                key: &key,
                tenant: None,
                access: Access::Write,
                work: Work::for_command(&write, key.file_size()),
                lease: None,
                request: Some(1),
            },
            &opts,
        ).unwrap();
        let write = RunGuard::new(inner, &key, &writer, None);
        let query = inner.admit_query(
            AdmitQuery {
                key: &key,
                tenant: None,
                action: LeaseAction::None,
                work: Some(Work::for_command(&search, key.file_size())),
                request: Some(2),
            },
            &opts,
        ).unwrap();
        let search = RunGuard::new(inner, &key, &query, None);
        for run in [writer, query] {
            run.progress.apply(WorkEvent::BeginFixed(Fixed::Operation));
        }
        let close = s.spawn(|| {
            f.host.close(Caller::Anonymous, "g", false, false, &events.opts())
        });
        let writer_wait = events.wait_for(|e| !waits(e).is_empty());
        let [(reason, _, eta, holder)] = waits(&writer_wait).try_into().unwrap();
        assert_eq!((reason, eta), (WaitReason::WriterQueue, Some(8_000)));
        assert_eq!(holder.unwrap().request, Some(1));
        drop(write);

        let search_wait = events.wait_for(|e| waits(e).iter().any(|w| w.0 == WaitReason::LeaseUpgrade));
        let (_, _, eta, holder) = waits(&search_wait).pop().unwrap();
        assert_eq!(eta, Some(8_000));
        assert_eq!(holder.unwrap().request, Some(2));
        assert_eq!(f.host.graph_status()[0].queue[0].eta_ms, eta);
        drop(search);
        assert!(close.join().unwrap().is_ok());
    });
}

#[test]
fn blocked_load_estimate_is_only_the_loaders_loading_phase() {
    let f = fixture();
    drop(GraphStore::new(f.dir.path()).create("g", false).unwrap());
    let inner = &f.host.inner;
    let key = inner.key("g").unwrap();
    let bytes = key.file_size();
    let started = f.clock.now();
    let mut models = Models::default();
    models.train(Sample::new(Kind::Load, bytes as f64, Duration::from_secs(12)));
    models.train(Sample::new(Kind::Search, 1.0, Duration::from_secs(30)));
    let models = Arc::new(models);
    let only_load = WorkTracker::new(Work::load(false, bytes), started, models.clone());
    inner.lock().models.insert(ModelKey::graph(&key.location.path), models);

    let run = inner.admit_query(
        AdmitQuery {
            key: &key,
            tenant: None,
            action: LeaseAction::None,
            work: Some(Work::for_command(&search("g"), bytes)),
            request: Some(1),
        },
        &ExecOptions::default(),
    ).unwrap();
    let _loader = RunGuard::new(inner, &key, &run, None);
    inner.lock().access.get_mut(&key.location.path).unwrap().loading = Some(run.run);
    f.clock.advance(Duration::from_secs(5));

    let expected = only_load.remaining(f.clock.now());
    let opts = ExecOptions {
        wait_ms: Some(0),
        ..ExecOptions::default()
    };
    let error = f.host.execute(Caller::Anonymous, Request::with_id(2, search("g")), &opts)
        .into_result().unwrap_err();
    assert_eq!(error.kind, ErrorKind::Locked);
    assert_eq!(error.holder.unwrap().request, Some(1));
    assert_eq!(error.eta_ms, Some(millis(expected)));
}

/// With `wait_ms` a request waits for another tenant's exclusive lease
/// and runs after `release`, or gets `Busy` at its deadline.
#[test]
fn requests_with_wait_ms_wait_for_exclusive_leases() {
    let f = fixture();
    f.create("g");
    let (a, _) = f.tenant("a");
    let (b, _) = f.tenant("b");
    for released in [true, false] {
        f.lease(a, LeaseMode::Exclusive);
        let events = Recorder::default();
        let opts = ExecOptions {
            wait_ms: Some(10_000),
            ..events.opts()
        };
        thread::scope(|s| {
            let query = s.spawn(|| f.host.execute(Caller::Tenant(b), Request::with_id(4, search("g")), &opts));
            events.wait_for(|e| waits(e).iter().any(|w| w.0 == WaitReason::ExclusiveLease));
            if released {
                f.host.release(a, "g").unwrap();
                assert!(query.join().unwrap().is_ok());
            } else {
                f.clock.advance(Duration::from_secs(10));
                let err = query.join().unwrap().into_result().unwrap_err();
                assert_eq!(err.kind, ErrorKind::Locked);
                assert!(err.holder.is_some() && err.eta_ms.is_some());
            }
        });
        assert!(ended(&events.events()));
    }
}

/// §8 D2: a graph locked by another process gives `Locked` with that
/// process's pid and no estimate.
#[cfg(target_os = "linux")]
#[test]
fn locked_graphs_name_the_holding_process() {
    let f = fixture();
    let store = GraphStore::new(f.dir.path());
    drop(store.create("g", false).unwrap());
    let _held = store.open("g", OpenMode::Exclusive).unwrap();
    let err = f.run(Caller::Anonymous, search("g")).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Locked);
    assert_eq!(err.holder.and_then(|holder| holder.pid), Some(std::process::id()));
    assert_eq!(err.eta_ms, None);
}

/// A sink that panics while its write waits in the queue, or while an
/// exclusive lease is announced, leaves nothing behind.
#[test]
fn panicking_sinks_leave_no_ticket_or_run_behind() {
    let f = fixture();
    f.create("g");
    let (a, _) = f.tenant("a");
    let (b, _) = f.tenant("b");
    let (c, _) = f.tenant("c");
    let panics_on = |wait: bool| -> EventSink {
        Arc::new(move |event: &Event| {
            if matches!(event, Event::Wait { .. }) == wait && matches!(event, Event::Wait { .. } | Event::GraphBusy { .. }) {
                panic!("sink panics");
            }
        })
    };
    let idle_graph = || {
        let state = f.host.inner.lock();
        let graph = &state.access[&f.host.inner.key("g").unwrap().location.path];
        graph.queue.is_empty() && graph.running.is_empty() && graph.closing.is_none()
    };
    let stepper = stepper();
    thread::scope(|s| {
        let _release = stepper.release_on_drop();
        let reader = s.spawn(|| {
            f.host.execute(Caller::Tenant(a), Request::with_id(1, read("g", &["xy".repeat(100)])), &stepper.opts())
        });
        stepper.next();
        let opts = ExecOptions {
            wait_ms: None,
            on_event: Some(panics_on(true)),
        };
        let request = Request::with_id(2, read("g", &["qq".into()]));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            f.host.execute(Caller::Tenant(b), request, &opts)
        }));
        assert!(result.is_err());
        assert!(f.host.graph_status()[0].queue.is_empty());
        stepper.finish();
        assert!(reader.join().unwrap().is_ok());
    });
    assert!(idle_graph());

    f.lease(c, LeaseMode::Shared);
    f.host.open_channel(c, panics_on(false)).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        f.host.lease(b, "g", LeaseMode::Exclusive, None, &ExecOptions::default())
    }));
    assert!(result.is_err());
    assert!(idle_graph());
    assert!(f.leases("g").iter().all(|lease| lease.mode == LeaseMode::Shared));
    f.host.release(c, "g").unwrap();

    f.run(Caller::Tenant(b), read("g", &["zz".into()])).unwrap();
    f.host.close(Caller::Tenant(b), "g", true, false, &ExecOptions::default()).unwrap();
    assert!(f.host.is_idle());
}

/// Debug builds detect a sink that calls back into the host.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "called back into the Host")]
fn sinks_calling_back_into_the_host_are_detected() {
    let f = fixture();
    f.create("g");
    let (a, _) = f.tenant("a");
    let (b, _) = f.tenant("b");
    f.lease(a, LeaseMode::Shared);
    let host = Arc::downgrade(&f.host.inner);
    f.host.open_channel(a, Arc::new(move |_: &Event| {
        if let Some(inner) = host.upgrade() {
            Host { inner }.reap();
        }
    })).unwrap();
    let _ = f.host.lease(b, "g", LeaseMode::Exclusive, None, &ExecOptions::default());
}
