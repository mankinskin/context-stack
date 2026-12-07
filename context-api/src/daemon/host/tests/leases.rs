use super::*;

/// §8 D2: `Busy` with the holder and an estimate while another tenant
/// holds an exclusive lease; success after `release`.
#[test]
fn exclusive_leases_make_others_busy_until_released() {
    let f = fixture();
    f.create("g");
    let (a, a_reg) = f.tenant("a");
    let (b, _) = f.tenant("b");
    f.lease(a, LeaseMode::Exclusive);
    for command in [search("g"), read("g", &["zz".into()])] {
        let err = f.run(Caller::Tenant(b), command).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Locked);
        assert_eq!(err.holder.unwrap().public_id, Some(a_reg.public_id.clone()));
        assert_eq!(err.eta_ms, Some(millis(EXCLUSIVE_IDLE)));
    }
    f.run(Caller::Tenant(a), read("g", &["qq".into()])).unwrap();
    f.host.release(a, "g").unwrap();
    f.run(Caller::Tenant(b), search("g")).unwrap();
}

/// §8 D2: an exclusive lease expires after `exclusive-idle`; a forced
/// close before that is refused.
#[test]
fn exclusive_leases_expire_and_forced_closes_wait_for_it() {
    let f = fixture();
    f.create("g");
    let (a, _) = f.tenant("a");
    let (b, _) = f.tenant("b");
    f.host.open_channel(a, noop()).unwrap();
    f.lease(a, LeaseMode::Exclusive);
    f.clock.advance(EXCLUSIVE_IDLE - Duration::from_secs(1));
    let err = f.host.close(Caller::Tenant(b), "g", true, true, &ExecOptions::default()).unwrap_err();
    assert!(matches!(err, ApiError::Busy { eta_ms: Some(1000), .. }), "{err:?}");
    f.clock.advance(Duration::from_secs(1));
    f.host.close(Caller::Tenant(b), "g", true, true, &ExecOptions::default()).unwrap();
    assert!(f.loaded().is_empty() && f.leases("g").is_empty());
}

/// §8 D2: an implicit lease expires after `lease-idle` and the graph
/// unloads; a pinned lease of a tenant with an open channel keeps its
/// graph; without a channel the pinned lease is capped.
#[test]
fn implicit_leases_expire_and_pinned_leases_keep_graphs() {
    let f = fixture();
    f.create("g");
    f.create("h");
    let (a, _) = f.tenant("a");
    let (b, _) = f.tenant("b");
    let (c, _) = f.tenant("c");
    f.host.open_channel(a, noop()).unwrap();
    f.host.open_channel(b, noop()).unwrap();
    f.run(Caller::Tenant(a), search("h")).unwrap();
    assert!(!f.leases("h")[0].pinned);
    let pinned = f.host.lease(b, "g", LeaseMode::Shared, None, &ExecOptions::default()).unwrap();
    assert_eq!(pinned, ControlReply::Lease { graph: "g".into(), mode: LeaseMode::Shared, pinned: true, ttl_ms: None, capped: false });
    let capped = f.host.lease(c, "g", LeaseMode::Shared, None, &ExecOptions::default()).unwrap();
    assert_eq!(capped, ControlReply::Lease { graph: "g".into(), mode: LeaseMode::Shared, pinned: true, ttl_ms: Some(millis(LEASE_IDLE)), capped: true });

    f.clock.advance(LEASE_IDLE - Duration::from_secs(1));
    assert_eq!(f.host.reap().unloaded, Vec::<String>::new());
    assert_eq!(f.leases("h").len(), 1);
    f.clock.advance(Duration::from_secs(1) + GRAPH_IDLE);
    assert_eq!(f.host.reap().unloaded, ["h"]);
    assert!(f.leases("h").is_empty() && f.file_lock_free("h"));
    assert_eq!(f.loaded(), ["g"]);
    let leases = f.leases("g");
    assert_eq!(leases.len(), 1, "{leases:?}");
    assert_eq!(leases[0].name, "b");
}

/// §8 D2: a long-running request keeps its lease (and graph) alive.
#[test]
fn running_requests_keep_their_lease() {
    let f = fixture();
    f.create("g");
    let (a, _) = f.tenant("a");
    let stepper = stepper();
    thread::scope(|s| {
        let _release = stepper.release_on_drop();
        let reader = s.spawn(|| {
            f.host.execute(Caller::Tenant(a), Request::with_id(1, read("g", &["xy".repeat(100)])), &stepper.opts())
        });
        stepper.next();
        f.clock.advance(LEASE_IDLE + GRAPH_IDLE + EXCLUSIVE_IDLE);
        assert_eq!(f.host.reap(), Reaped::default());
        assert_eq!(f.leases("g").len(), 1);
        stepper.finish();
        assert!(reader.join().unwrap().is_ok());
    });
    assert_eq!(f.host.reap(), Reaped::default());
    assert_eq!(f.leases("g").len(), 1);
    f.clock.advance(LEASE_IDLE + GRAPH_IDLE);
    assert_eq!(f.host.reap().unloaded, ["g"]);
}

/// §5.3: once the tenant's last channel closes, its pinned leases end
/// `lease-idle` later even while the tenant stays active; a channel
/// reopened before that keeps them.
#[test]
fn pinned_leases_end_lease_idle_after_their_channel_closes() {
    let f = fixture();
    f.create("g");
    f.create("h");
    let (a, _) = f.tenant("a");
    let active_for = |duration: Duration| {
        for _ in 0..2 {
            f.clock.advance(duration / 2);
            f.run(Caller::Tenant(a), search("h")).unwrap();
        }
    };
    let channel = f.host.open_channel(a, noop()).unwrap();
    f.lease(a, LeaseMode::Shared);
    f.host.close_channel(a, channel);
    active_for(LEASE_IDLE - Duration::from_secs(2));
    let channel = f.host.open_channel(a, noop()).unwrap();
    active_for(LEASE_IDLE * 2);
    assert!(f.leases("g")[0].pinned);

    f.host.close_channel(a, channel);
    active_for(LEASE_IDLE - Duration::from_secs(2));
    assert_eq!(f.host.reap(), Reaped::default());
    assert!(f.leases("g")[0].pinned);
    active_for(Duration::from_secs(2));
    assert!(f.leases("g").is_empty());
    active_for(GRAPH_IDLE);
    assert_eq!(f.host.reap().unloaded, ["g"]);

    // An exclusive lease ends too, although its holder keeps using it.
    let channel = f.host.open_channel(a, noop()).unwrap();
    f.lease(a, LeaseMode::Exclusive);
    f.host.close_channel(a, channel);
    for _ in 0..3 {
        f.clock.advance(LEASE_IDLE / 3);
        f.run(Caller::Tenant(a), search("g")).unwrap();
    }
    let leases = f.leases("g");
    assert_eq!((leases.len(), leases[0].mode, leases[0].pinned), (1, LeaseMode::Shared, false));
}

/// A lease whose graph fails to load is rolled back: it blocks no one.
#[test]
fn failed_leases_are_rolled_back() {
    let f = fixture();
    let store = GraphStore::new(f.dir.path());
    drop(store.create("g", false).unwrap());
    let (a, _) = f.tenant("a");
    let (b, _) = f.tenant("b");
    let held = store.open("g", OpenMode::Exclusive).unwrap();
    for mode in [LeaseMode::Exclusive, LeaseMode::Shared] {
        let err = f.host.lease(a, "g", mode, None, &ExecOptions::default()).unwrap_err();
        assert!(matches!(err, ApiError::Locked { .. }), "{err:?}");
        assert!(f.leases("g").is_empty());
    }
    drop(held);
    f.run(Caller::Tenant(b), search("g")).unwrap();
    f.host.lease(b, "g", LeaseMode::Exclusive, None, &ExecOptions::default()).unwrap();
}

/// An exclusive lease with a ttl is estimated by the earlier of its ttl
/// and the idle time, in `Busy`, and in `status`; the `Busy` message
/// names the lease and its holder.
#[test]
fn lease_estimates_use_the_ttl() {
    let f = fixture();
    f.create("g");
    let (a, a_reg) = f.tenant("a");
    let (b, _) = f.tenant("b");
    f.host.open_channel(a, noop()).unwrap();
    f.host.lease(a, "g", LeaseMode::Exclusive, Some(120_000), &ExecOptions::default()).unwrap();
    f.clock.advance(Duration::from_secs(20));
    let status = f.leases("g")[0].expires_in_ms;
    assert_eq!(status, Some(100_000));
    let err = f.host.close(Caller::Tenant(b), "g", true, true, &ExecOptions::default()).unwrap_err();
    let ApiError::Busy { eta_ms, reason, holder, .. } = &err else { panic!("{err:?}") };
    assert_eq!((*eta_ms, *reason), (status, Some(WaitReason::ExclusiveLease)));
    assert_eq!(holder.as_ref().unwrap().public_id, Some(a_reg.public_id));
    assert_eq!(
        err.to_string(),
        "graph 'g' is held by an exclusive lease of a; it ends when the holder releases it or after ~1m 40s"
    );
}

/// A lease's ttl counts from its grant, after the upgrade wait.
#[test]
fn lease_ttls_count_from_the_grant() {
    let f = fixture();
    f.create("g");
    let (a, _) = f.tenant("a");
    let (b, _) = f.tenant("b");
    f.host.open_channel(a, noop()).unwrap();
    let key = f.host.inner.key("g").unwrap();
    let run = f.host.inner.admit_query(Some(b), &key, LeaseAction::Implicit, Some(7), &ExecOptions::default()).unwrap();
    let query = RunGuard::new(&f.host.inner, &key, run, Some(b));
    let events = Recorder::default();
    thread::scope(|s| {
        let lease = s.spawn(|| f.host.lease(a, "g", LeaseMode::Exclusive, Some(10_000), &events.opts()));
        events.wait_for(|e| waits(e).iter().any(|w| w.0 == WaitReason::LeaseUpgrade));
        f.clock.advance(Duration::from_secs(8));
        drop(query);
        let reply = lease.join().unwrap().unwrap();
        assert!(matches!(reply, ControlReply::Lease { ttl_ms: Some(10_000), capped: false, .. }), "{reply:?}");
    });
    let exclusive = |f: &Fixture| f.leases("g").into_iter().find(|lease| lease.mode == LeaseMode::Exclusive);
    assert_eq!(exclusive(&f).unwrap().expires_in_ms, Some(10_000));
    f.clock.advance(Duration::from_secs(9));
    assert!(exclusive(&f).is_some());
    f.clock.advance(Duration::from_secs(1));
    assert!(exclusive(&f).is_none());
}
