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
    let waits = span.recorder().signals::<crate::host::FileWait>();
    assert!(waits.len() >= 2);
    assert!(waits.iter().all(|wait| wait.graph == "g"));
    assert!(waits.iter().filter(|wait| !wait.ended).all(|wait| wait.pid == Some(std::process::id())));
    assert!(waits.iter().any(|wait| wait.ended));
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
