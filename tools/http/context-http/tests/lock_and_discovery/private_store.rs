//! Stores others can write to, and the private fallback directory.

use super::*;

/// A store that others can write to (a codespace's `/workspaces`) works:
/// the socket, lock and log go to the private `context-engine-<uid>`
/// directory, also when a runtime directory is set, and the store keeps no
/// daemon file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_store_that_others_can_write_to_keeps_no_daemon_file() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    mkdir_private(&runtime);
    let store = dir.path().join("store");
    std::fs::create_dir(&store).unwrap();
    chmod(&store, 0o777);

    let base = dir.path().join("tmp");
    let mut config = DaemonConfig::new(&store);
    config.runtime_dir = Some(runtime.clone());
    config.fallback_dir = Some(base.clone());
    let outside = base.join(format!("context-engine-{}", current_uid()));
    let daemon = TestDaemon::start_in(dir, config).await;
    assert!(daemon.sock.0.starts_with(&outside), "{}", daemon.sock.0.display());
    daemon.sock.ready().await;
    assert_eq!(mode(&daemon.sock.0), 0o600);
    assert_eq!(mode(&outside), 0o700);
    assert_eq!(files(&store), Vec::<String>::new());
    let name = daemon.sock.0.file_stem().unwrap().to_str().unwrap().to_string();
    assert_eq!(files(&outside), [format!("{name}.lock"), format!("{name}.sock")]);
    context_http::open_log_with(&store, Some(&runtime), &base).unwrap();
    assert_eq!(files(&store), Vec::<String>::new());
    assert_eq!(mode(&outside.join(format!("{name}.log"))), 0o600);
    daemon.stop().await;
}

/// Another user with write access to a shared store cannot make the daemon
/// append its log to a file of someone else by planting a symlink where the
/// log or the lock would be.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn planted_symlinks_in_a_shared_store_are_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    mkdir_private(&runtime);
    let store = dir.path().join("store");
    std::fs::create_dir(&store).unwrap();
    chmod(&store, 0o777);
    let victim = dir.path().join("bashrc");
    std::fs::write(&victim, "victim\n").unwrap();
    for name in [".daemon.log", ".daemon.lock", ".daemon.start.lock"] {
        std::os::unix::fs::symlink(&victim, store.join(name)).unwrap();
    }

    let mut child = Command::new(env!("CARGO_BIN_EXE_context-http"))
        .args(["daemon", "run", "--store"])
        .arg(&store)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("daemon process starts");
    // A spawned daemon has no fallback hook: its files are in the real
    // `/tmp/context-engine-<uid>/`, named by this store's hash.
    let socket = socket_path_in(&store, Some(&runtime)).unwrap();
    assert_eq!(socket.parent().unwrap(), Path::new(&format!("/tmp/context-engine-{}", current_uid())));
    Sock(socket.clone()).ready().await;
    terminate(&child);
    assert!(wait_exit(&mut child).success());

    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "victim\n");
    assert_eq!(files(&store), [".daemon.lock", ".daemon.log", ".daemon.start.lock"]);
    let log = std::fs::read_to_string(socket.with_extension("log")).unwrap();
    for extension in ["sock", "lock", "log"] {
        let _ = std::fs::remove_file(socket.with_extension(extension));
    }
    assert!(log.contains("daemon listening"), "{log}");
}

/// Without `$XDG_RUNTIME_DIR` the fallback directory is created with mode
/// 0700, and a directory that others can write to is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tmp_fallback_directory_must_be_private() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("tmp");
    std::fs::create_dir(&base).unwrap();
    let store = dir.path().join("store");
    std::fs::create_dir(&store).unwrap();
    chmod(&store, 0o777);
    let fallback = base.join(format!("context-engine-{}", current_uid()));
    std::fs::create_dir(&fallback).unwrap();
    chmod(&fallback, 0o777);

    let mut config = DaemonConfig::new(&store);
    config.runtime_dir = None;
    config.fallback_dir = Some(base.clone());
    match Daemon::bind(config.clone()).await {
        Err(Error::Config(message)) => assert!(message.contains("writable by other users"), "{message}"),
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("a fallback directory that others can write to is refused"),
    }
    chmod(&fallback, 0o700);
    let daemon = TestDaemon::start_in(dir, config.clone()).await;
    assert!(daemon.sock.0.starts_with(&fallback), "{}", daemon.sock.0.display());
    daemon.sock.ready().await;
    let dir = daemon.stop().await;

    std::fs::remove_dir_all(&fallback).unwrap();
    let daemon = TestDaemon::start_in(dir, config).await;
    assert_eq!(mode(&fallback), 0o700, "created private");
    daemon.stop().await;
}

/// A client finds a daemon that started before its store was made
/// writable for others (its socket is in the store).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_finds_a_daemon_whose_store_changed_mode() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    daemon.sock.ready().await;
    chmod(&daemon.store, 0o777);
    let socket = daemon.sock.0.clone();
    let store = daemon.store.clone();
    let connection = tokio::task::spawn_blocking(move || {
        let mut options = context_api::connect::ConnectOptions::new(&store, "test", context_api::TenantKind::Cli);
        options.daemon = context_api::connect::DaemonMode::Connect;
        options.start_timeout = Duration::from_secs(10);
        context_api::connect::connect(options)
    })
    .await
    .unwrap()
    .unwrap_or_else(|err| panic!("{err}"));
    match connection.route() {
        context_api::connect::Route::Daemon { socket: used, .. } => assert_eq!(used, &socket),
        other => panic!("{other:?}"),
    }
    daemon.stop().await;
}

/// Without `$XDG_RUNTIME_DIR`, a `chmod` of the store in either direction
/// while the daemon runs hides neither the daemon from a client nor from
/// `serve`, and no second daemon starts for the store.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chmod_of_the_store_does_not_hide_the_daemon() {
    for (before, after) in [(0o700, 0o777), (0o777, 0o700)] {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("tmp");
        mkdir_private(&base);
        let store = dir.path().join("store");
        std::fs::create_dir(&store).unwrap();
        chmod(&store, before);
        let mut config = DaemonConfig::new(&store);
        config.runtime_dir = None;
        config.fallback_dir = Some(base.clone());
        let daemon = TestDaemon::start_in(dir, config.clone()).await;
        let sock = daemon.sock.clone();
        sock.ready().await;
        chmod(&store, after);

        let dirs = (None, base.clone());
        let found = {
            let (store, dirs) = (store.clone(), dirs.clone());
            tokio::task::spawn_blocking(move || {
                let mut options =
                    context_api::connect::ConnectOptions::new(&store, "test", context_api::TenantKind::Cli);
                options.daemon = context_api::connect::DaemonMode::Connect;
                options.socket_dirs = Some(dirs);
                context_api::connect::connect(options).map(|connection| match connection.route() {
                    context_api::connect::Route::Daemon { socket, .. } => socket.clone(),
                    other => panic!("{other:?}"),
                })
            })
            .await
            .unwrap()
        };
        assert_eq!(found.unwrap_or_else(|err| panic!("{before:o} to {after:o}: {err}")), sock.0);

        let mut server = ServerConfig::new(&store);
        server.addr = "127.0.0.1:0".parse().unwrap();
        server.token = Some("t".into());
        server.socket_dirs = Some(dirs);
        let (stop, stopped) = oneshot::channel::<()>();
        let attached = tokio::spawn(context_http::serve(server, async move {
            let _ = stopped.await;
        }));
        let start = Instant::now();
        let status = loop {
            let status = sock.status().await;
            if !status["listeners"].as_array().unwrap().is_empty() {
                break status;
            }
            assert!(start.elapsed() < WAIT, "serve did not attach ({before:o} to {after:o})");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(status["tokens"][0]["name"], "default", "{status:#}");
        stop.send(()).unwrap();
        attached.await.unwrap().unwrap_or_else(|err| panic!("{err}"));
        daemon.stop().await;
    }
}
