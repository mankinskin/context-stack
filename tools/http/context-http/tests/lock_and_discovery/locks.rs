//! The daemon's lock, socket and lifetime.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_daemon_per_store_on_a_private_socket() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let mut first = spawn_daemon(&store, &[]);
    let mut second = spawn_daemon(&store, &[]);
    let start = Instant::now();
    let (loser, mut winner) = loop {
        if first.try_wait().unwrap().is_some() {
            break (first, second);
        }
        if second.try_wait().unwrap().is_some() {
            break (second, first);
        }
        assert!(start.elapsed() < WAIT, "both daemons kept running");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let output = loser.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(EXIT_ALREADY_RUNNING));
    let log = std::fs::read_to_string(store.join(".daemon.log")).unwrap();
    assert!(log.contains("a daemon already runs"), "{log}");

    let socket = store.join(".daemon.sock");
    let sock = Sock(socket.clone());
    let health = sock.ready().await;
    assert_eq!(health["pid"], winner.id(), "{health}");
    assert_eq!(health["protocol"], 1);
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    assert!(health.get("build_id").is_none(), "{health}");
    assert_eq!(health["binary_replaced"], false, "{health}");
    assert!(health["started_at"].as_u64().is_some_and(|at| at > 0), "{health}");
    assert_eq!(mode(&socket), 0o600);
    assert_eq!(mode(&store.join(".daemon.log")), 0o600);
    assert_eq!(files(&store), [".daemon.lock", ".daemon.log", ".daemon.sock"]);

    // Graph files are the only others; no discovery file is written.
    let (status, reply) = sock.execute(None, create("g", "abcabc")).await;
    assert_eq!(status, 200, "{reply}");
    let others: Vec<String> =
        files(&store).into_iter().filter(|name| !name.starts_with(".daemon.")).collect();
    assert!(others.iter().all(|name| name.starts_with("g.ctx")), "{others:?}");
    assert!(others.iter().all(|name| !name.ends_with(".server.json")), "{others:?}");

    terminate(&winner);
    assert!(wait_exit(&mut winner).success());
    assert!(!socket.exists(), "the socket is removed on exit");
    assert!(store.join("g.ctx").is_file());
    let lock = std::fs::File::open(store.join(".daemon.lock")).unwrap();
    lock.try_lock_exclusive().expect("the lock is released");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_socket_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let mut killed = spawn_daemon(&store, &[]);
    let socket = store.join(".daemon.sock");
    Sock(socket.clone()).ready().await;
    killed.kill().unwrap();
    killed.wait().unwrap();
    assert!(socket.exists(), "SIGKILL leaves the socket behind");
    assert!(UnixStream::connect(&socket).await.is_err());

    let daemon = TestDaemon::start_in(dir, DaemonConfig::new(&store)).await;
    let health = daemon.sock.ready().await;
    assert_eq!(health["pid"], std::process::id());
    daemon.stop().await;
    assert!(!socket.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_store_paths_use_the_runtime_dir() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    mkdir_private(&runtime);
    let store = dir.path().join("s".repeat(110));
    std::fs::create_dir(&store).unwrap();
    chmod(&store, 0o700);

    let mut config = DaemonConfig::new(&store);
    config.runtime_dir = None;
    match Daemon::bind(config.clone()).await {
        Err(Error::Daemon(error)) => {
            assert_eq!(error.kind, ErrorKind::DaemonUnavailable);
            assert!(error.message.contains("XDG_RUNTIME_DIR"), "{error}");
            assert!(!error.hints.is_empty());
        },
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("a long store path needs XDG_RUNTIME_DIR"),
    }

    config.runtime_dir = Some(runtime.clone());
    let expected = socket_path_in(&store, Some(&runtime)).unwrap();
    assert!(expected.starts_with(runtime.join("context-engine")));
    let daemon = TestDaemon::start_in(dir, config).await;
    assert_eq!(daemon.sock.0, expected);
    daemon.sock.ready().await;
    assert_eq!(mode(&expected), 0o600);
    assert!(!store.join(".daemon.sock").exists());
    let status = daemon.sock.status().await;
    assert_eq!(status["socket"], expected.display().to_string());
    daemon.stop().await;
    assert!(!expected.exists());
}

/// A daemon refuses to start while a daemon holds the lock of the other
/// place (the store was made private or shared since).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_daemon_refuses_when_the_other_places_lock_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("tmp");
    mkdir_private(&base);
    let store = dir.path().join("store");
    std::fs::create_dir(&store).unwrap();
    let mut config = DaemonConfig::new(&store);
    config.runtime_dir = None;
    config.fallback_dir = Some(base.clone());

    for mode in [0o700, 0o777] {
        chmod(&store, mode);
        let candidates =
            context_api::daemon::daemon_candidates_with(&store, None, &base).unwrap();
        // The lock of the place that is not the primary.
        let other = &candidates[1].lock;
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        chmod(other.parent().unwrap(), 0o700);
        let lock = std::fs::File::create(other).unwrap();
        lock.try_lock_exclusive().unwrap();
        match Daemon::bind(config.clone()).await {
            Err(Error::AlreadyRunning(_, path)) => assert_eq!(&path, other, "mode {mode:o}"),
            Err(other) => panic!("mode {mode:o}: {other}"),
            Ok(_) => panic!("mode {mode:o}: a second daemon must not start"),
        }
        drop(lock);
        assert!(!candidates[0].socket.exists(), "no socket was bound");
        // A child that another test forks while the lock was held keeps a
        // copy of the locked file until its exec: wait for the release.
        let start = Instant::now();
        while std::fs::File::open(other).unwrap().try_lock_exclusive().is_err() {
            assert!(start.elapsed() < WAIT, "the lock of the other place is released");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let daemon = TestDaemon::start_in(tempfile::tempdir().unwrap(), config.clone()).await;
        daemon.stop().await;
    }
}

/// `binary_replaced` follows the file the daemon watches, on `/health`,
/// `hello` and `status`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_reports_a_replaced_binary() {
    let scratch = tempfile::tempdir().unwrap();
    let binary = scratch.path().join("context-http");
    std::fs::write(&binary, b"old build").unwrap();
    let watched = BinaryIdentity::of(&binary).unwrap();
    let daemon = TestDaemon::start_with(|config| config.binary = Some(watched)).await;
    let sock = daemon.sock.clone();

    assert_eq!(sock.ready().await["binary_replaced"], false);
    assert_eq!(sock.status().await["daemon"]["binary_replaced"], false);

    // `cargo install` writes a new file and renames it over the old one.
    let installed = scratch.path().join("installed");
    std::fs::write(&installed, b"old build").unwrap();
    std::fs::rename(&installed, &binary).unwrap();
    assert_eq!(sock.ready().await["binary_replaced"], true);
    assert_eq!(sock.status().await["daemon"]["binary_replaced"], true);
    let (status, reply) = sock
        .send("POST", "/v1/hello", None, json!({ "name": "c", "kind": "cli", "pid": 1, "protocol": 1 }))
        .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["ok"]["daemon"]["binary_replaced"], true, "{reply}");
    daemon.stop().await;
}

/// A configuration error is logged once (not by `tracing` and again on
/// stderr, which the client appends to the same log) and is not the exit
/// code of a taken lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_configuration_error_is_logged_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    std::fs::create_dir(&store).unwrap();
    chmod(&store, 0o700);
    std::fs::write(store.join(".daemon.sock"), "").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_context-http"))
        .args(["daemon", "run", "--store"])
        .arg(&store)
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty(), "{}", String::from_utf8_lossy(&output.stderr));
    let log = std::fs::read_to_string(store.join(".daemon.log")).unwrap();
    assert_eq!(log.matches("is not a socket").count(), 1, "{log}");
}
