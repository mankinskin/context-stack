use super::{
    leases::{
        create_g,
        leased,
    },
    *,
};

fn lock_file(
    session: &Graphs,
) -> std::fs::File {
    use fs2::FileExt;
    let location = session.store().resolve("g").unwrap();
    let file = std::fs::OpenOptions::new().create(true).write(true).open(location.lock_path()).unwrap();
    file.lock_exclusive().unwrap();
    file
}

#[test]
fn lock_wait_reports_the_holder_and_succeeds_after_release() {
    let dir = tempfile::tempdir().unwrap();
    let creator = leased(dir.path());
    create_g(&creator);

    let mut config = GraphsConfig::new(dir.path());
    config.keep_open = true;
    config.lease = true;
    config.lock_wait = Some(Duration::from_secs(10));
    let waiter = Graphs::new(config);
    let span = context_telemetry::test::span("file_lock_wait");
    info(&waiter, "g");

    let held = lock_file(&waiter);
    let release = thread::spawn(move || {
        thread::sleep(Duration::from_millis(400));
        fs2::FileExt::unlock(&held).unwrap();
    });
    run(&waiter, read("g", vec![text("xyzxyz")])).unwrap();
    release.join().unwrap();
    assert_eq!(info(&waiter, "g").input_count, 2);
    use context_api::event::Event;
    let events: Vec<_> = span.recorder().signals::<crate::host::FileWait>().into_iter()
        .map(|signal| crate::host::file_wait(signal, None))
        .collect();
    let waits: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Wait { reason, holder, graph, .. } => Some((reason.clone(), holder.clone(), graph.clone())),
            _ => None,
        })
        .collect();
    assert!(!waits.is_empty());
    for (reason, holder, graph) in waits {
        assert_eq!(reason, context_api::control::WaitReason::FileLock);
        assert_eq!(graph, "g");
        assert_eq!(holder.unwrap().pid, Some(std::process::id()));
    }
    assert!(events.iter().any(|e| matches!(e, Event::WaitEnd { .. })));
}

#[test]
fn lock_wait_times_out_with_locked() {
    let dir = tempfile::tempdir().unwrap();
    let creator = leased(dir.path());
    create_g(&creator);
    let mut config = GraphsConfig::new(dir.path());
    config.keep_open = true;
    config.lease = true;
    config.lock_wait = Some(Duration::from_millis(200));
    let waiter = Graphs::new(config);
    let _held = lock_file(&waiter);
    let start = Instant::now();
    let err = run(&waiter, read("g", vec![text("zz")])).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Locked);
    assert!(start.elapsed() >= Duration::from_millis(200));
}
