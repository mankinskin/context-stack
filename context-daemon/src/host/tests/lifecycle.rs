use super::*;

/// A shutdown checks the leases and requests of other tenants and stops
/// admitting requests in one step: a lease request already waiting
/// counts, and once the shutdown began no lease is granted.
#[test]
fn shutdown_checks_holders_and_stops_admitting_in_one_step() {
    let f = fixture();
    f.create("g");
    let (a, _) = f.tenant("a");
    let (b, b_registration) = f.tenant("b");
    f.lease(a, LeaseMode::Exclusive);
    let events = Recorder::default();
    let opts = ExecOptions {
        wait_ms: Some(10_000),
        ..events.opts()
    };
    thread::scope(|s| {
        let lease = s.spawn(|| f.host.lease(b, "g", LeaseMode::Shared, None, &opts));
        events.wait_for(|e| waits(e).iter().any(|w| w.0 == WaitReason::ExclusiveLease));
        // B holds no lease yet, but its request is in progress.
        let holders = f.host.begin_shutdown(Caller::Tenant(a), false).unwrap_err();
        assert_eq!(holders.len(), 1, "{holders:?}");
        assert_eq!(holders[0].public_id.as_deref(), Some(b_registration.public_id.as_str()));
        assert!(!f.host.is_draining(), "a refused shutdown admits as before");
        f.host.release(a, "g").unwrap();
        assert!(lease.join().unwrap().is_ok());
    });
    assert!(f.host.begin_shutdown(Caller::Tenant(a), false).is_err(), "B holds a lease");
    f.host.release(b, "g").unwrap();

    assert_eq!(f.host.begin_shutdown(Caller::Tenant(a), false), Ok(true));
    assert_eq!(f.host.begin_shutdown(Caller::Tenant(a), true), Ok(false), "already draining");
    let err = f.host.lease(b, "g", LeaseMode::Shared, None, &ExecOptions::default()).unwrap_err();
    assert!(matches!(err, ApiError::DaemonUnavailable { .. }), "{err:?}");
    let err = f.run(Caller::Tenant(b), search("g")).unwrap_err();
    assert_eq!(err.kind, ErrorKind::DaemonUnavailable);
    assert!(f.leases("g").is_empty());
    f.host.wait_drained();

    f.host.end_shutdown();
    f.lease(b, LeaseMode::Shared);
    assert_eq!(f.leases("g").len(), 1);
}

/// §8 D2: `close` lets running requests finish, gives queued writers
/// `Closed`, and releases the file lock.
#[test]
fn close_finishes_running_requests_and_fails_queued_writers() {
    let f = fixture();
    f.create("g");
    let (a, _) = f.tenant("a");
    let (b, _) = f.tenant("b");
    let (c, _) = f.tenant("c");
    let stepper = stepper();
    let (closer, writer) = (Recorder::default(), Recorder::default());
    thread::scope(|s| {
        let _release = stepper.release_on_drop();
        let reader = s.spawn(|| {
            f.host.execute(Caller::Tenant(a), Request::with_id(1, read("g", &["xy".repeat(100)])), &stepper.opts())
        });
        stepper.next();
        let close = s.spawn(|| f.host.close(Caller::Tenant(b), "g", true, false, &closer.opts()));
        closer.wait_for(|e| waits(e).iter().any(|w| w.0 == WaitReason::WriterQueue));
        let queued = s.spawn(|| {
            f.host.execute(Caller::Tenant(c), Request::with_id(3, read("g", &["qq".into()])), &writer.opts())
        });
        let wait = waits(&writer.wait_for(|e| !waits(e).is_empty()))[0].clone();
        assert_eq!(wait.1, 2);
        stepper.finish();
        assert!(reader.join().unwrap().is_ok());
        assert!(matches!(close.join().unwrap(), Ok(ControlReply::Closed { .. })));
        assert_eq!(queued.join().unwrap().into_result().unwrap_err().kind, ErrorKind::Closed);
    });
    assert!(ended(&writer.events()) && ended(&closer.events()));
    assert!(f.loaded().is_empty());
    assert!(f.file_lock_free("g"));
    assert!(f.leases("g").is_empty());
}

/// §8 D2: `close` by a shared holder waits for another holder's running
/// query (a lease-upgrade wait), refuses new requests meanwhile, and
/// gets `Busy` while another tenant holds an exclusive lease.
#[test]
fn close_upgrades_after_running_queries() {
    let f = fixture();
    f.create("g");
    let (a, _) = f.tenant("a");
    let (b, b_reg) = f.tenant("b");
    let (c, _) = f.tenant("c");
    f.lease(a, LeaseMode::Shared);
    f.lease(b, LeaseMode::Shared);
    let key = f.host.inner.key("g").unwrap();
    let run = f.host.inner.admit_query(
        AdmitQuery {
            key: &key,
            tenant: Some(b),
            action: LeaseAction::Implicit,
            work: None,
            request: Some(7),
        },
        &ExecOptions::default(),
    ).unwrap();
    let query = RunGuard::new(&f.host.inner, &key, &run, Some(b));
    let closer = Recorder::default();
    thread::scope(|s| {
        let close = s.spawn(|| f.host.close(Caller::Tenant(a), "g", true, false, &closer.opts()));
        let wait = waits(&closer.wait_for(|e| !waits(e).is_empty()))[0].clone();
        assert_eq!(wait.0, WaitReason::LeaseUpgrade);
        assert_eq!(wait.3.unwrap().public_id, Some(b_reg.public_id.clone()));
        assert_eq!(f.run(Caller::Tenant(c), search("g")).unwrap_err().kind, ErrorKind::Closed);
        assert!(!close.is_finished());
        drop(query);
        assert!(matches!(close.join().unwrap(), Ok(ControlReply::Closed { .. })));
    });
    assert!(f.loaded().is_empty() && f.file_lock_free("g"));

    f.lease(b, LeaseMode::Exclusive);
    let err = f.host.close(Caller::Tenant(a), "g", true, false, &ExecOptions::default()).unwrap_err();
    match err {
        ApiError::Busy { holder, eta_ms, .. } => {
            assert_eq!(holder.unwrap().public_id, Some(b_reg.public_id));
            assert!(eta_ms.is_some());
        },
        other => panic!("{other:?}"),
    }
}

/// §8 D2: one-shot callers close without taking a lease first.
#[test]
fn one_shot_callers_close_without_a_lease() {
    let f = fixture();
    f.create("g");
    f.create("h");
    f.run(Caller::Anonymous, search("g")).unwrap();
    let closed = f.host.close(Caller::Anonymous, "g", true, false, &ExecOptions::default()).unwrap();
    assert!(matches!(closed, ControlReply::Closed { graph, .. } if graph == "g"));
    let closed = f.run(Caller::Anonymous, Command::Close { graph: "h".into(), save: true }).unwrap();
    assert!(matches!(closed, CommandResult::Closed { graph, .. } if graph == "h"));
    assert!(f.loaded().is_empty() && f.file_lock_free("g") && f.file_lock_free("h"));
    f.run(Caller::Anonymous, search("g")).unwrap();
    assert_eq!(f.loaded(), ["g"]);
}

/// A close that times out while draining leaves the tickets queued
/// behind it: a writer runs, and a second close drains and commits.
#[test]
fn closes_that_time_out_leave_the_queue_behind_them() {
    let f = fixture();
    f.create("g");
    let (a, _) = f.tenant("a");
    let (b, _) = f.tenant("b");
    let (c, _) = f.tenant("c");
    let key = f.host.inner.key("g").unwrap();
    for second_close in [false, true] {
        let run = f.host.inner.admit_query(
            AdmitQuery {
                key: &key,
                tenant: Some(a),
                action: LeaseAction::Implicit,
                work: None,
                request: Some(7),
            },
            &ExecOptions::default(),
        ).unwrap();
        let query = RunGuard::new(&f.host.inner, &key, &run, Some(a));
        let stepper = stepper();
        let (closer, behind) = (Recorder::default(), Recorder::default());
        let close_opts = ExecOptions {
            wait_ms: Some(1000),
            ..closer.opts()
        };
        thread::scope(|s| {
            let _release = stepper.release_on_drop();
            let reader = s.spawn(|| {
                f.host.execute(Caller::Tenant(a), Request::with_id(1, read("g", &["xy".repeat(100)])), &stepper.opts())
            });
            stepper.next();
            let close = s.spawn(|| f.host.close(Caller::Tenant(b), "g", true, false, &close_opts));
            closer.wait_for(|e| waits(e).iter().any(|w| w.0 == WaitReason::WriterQueue));
            let queued = s.spawn(|| {
                if second_close {
                    f.host.close(Caller::Tenant(c), "g", true, false, &behind.opts()).map(|_| ()).map_err(|e| format!("{e:?}"))
                } else {
                    let request = Request::with_id(3, read("g", &["qq".into()]));
                    f.host.execute(Caller::Tenant(c), request, &behind.opts()).into_result().map(|_| ()).map_err(|e| format!("{e:?}"))
                }
            });
            behind.wait_for(|e| waits(e).iter().any(|w| w.1 == 2));
            stepper.finish();
            assert!(reader.join().unwrap().is_ok());
            closer.wait_for(|e| waits(e).iter().any(|w| w.0 == WaitReason::LeaseUpgrade));
            f.clock.advance(Duration::from_secs(1));
            assert!(matches!(close.join().unwrap(), Err(ApiError::Busy { .. })));
            if second_close {
                behind.wait_for(|e| waits(e).iter().any(|w| w.0 == WaitReason::LeaseUpgrade));
                drop(query);
                queued.join().unwrap().unwrap();
                assert!(f.loaded().is_empty());
            } else {
                queued.join().unwrap().unwrap();
                drop(query);
            }
        });
        assert!(ended(&behind.events()));
        f.host.close(Caller::Tenant(b), "g", true, false, &ExecOptions::default()).unwrap();
        assert!(f.loaded().is_empty() && f.file_lock_free("g"));
    }
}

/// A close queued behind another close gets `Closed` when the first
/// one commits, and does not close the graph once it is loaded again.
#[test]
fn a_close_queued_behind_a_close_gets_closed() {
    let f = fixture();
    f.create("g");
    let (a, _) = f.tenant("a");
    let (b, _) = f.tenant("b");
    let (c, _) = f.tenant("c");
    let stepper = stepper();
    let (first, second) = (Recorder::default(), Recorder::default());
    thread::scope(|s| {
        let _release = stepper.release_on_drop();
        let reader = s.spawn(|| {
            f.host.execute(Caller::Tenant(a), Request::with_id(1, read("g", &["xy".repeat(100)])), &stepper.opts())
        });
        stepper.next();
        let close_b = s.spawn(|| f.host.close(Caller::Tenant(b), "g", true, false, &first.opts()));
        first.wait_for(|e| !waits(e).is_empty());
        let close_c = s.spawn(|| f.host.close(Caller::Tenant(c), "g", true, false, &second.opts()));
        second.wait_for(|e| waits(e).iter().any(|w| w.1 == 2));
        stepper.finish();
        assert!(reader.join().unwrap().is_ok());
        assert!(matches!(close_b.join().unwrap(), Ok(ControlReply::Closed { .. })));
        assert!(matches!(close_c.join().unwrap(), Err(ApiError::Closed { .. })));
    });
    f.run(Caller::Tenant(a), search("g")).unwrap();
    assert_eq!(f.loaded(), ["g"]);
}
