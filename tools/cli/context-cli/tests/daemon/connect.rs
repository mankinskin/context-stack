//! Starting the daemon and the `--daemon` modes on warm and cold stores.

use super::*;

#[test]
fn auto_on_a_cold_store_runs_in_process_and_leaves_no_daemon() {
    let store = Store::new();
    create(store.path());
    cli(store.path())
        .env(HINT_HOOK, "0")
        .args(["search", "g", "bca"])
        .assert()
        .success()
        .stdout(predicate::str::contains("found"))
        .stderr(predicate::str::contains(LOADED));
    for file in [LOCK_FILE, SOCKET_FILE, LOG_FILE] {
        assert!(!store.path().join(file).exists(), "{file}");
    }
}

#[test]
fn start_then_auto_and_connect_use_the_daemon() {
    let store = Store::new();
    let _stop = Stopper(store.path().into());
    create(store.path());
    // Clients starting at once start one daemon.
    let starts: Vec<Child> = (0..3)
        .map(|_| {
            std::process::Command::new(BIN)
                .env_remove("CONTEXT_DAEMON")
                .arg("--store")
                .arg(store.path())
                .args(["--daemon", "start", "-q", "search", "g", "bca"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut child in starts {
        assert!(child.wait().unwrap().success());
    }
    let log = fs::read_to_string(store.path().join(LOG_FILE)).unwrap();
    assert_eq!(log.matches("daemon listening").count(), 1, "{log}");
    assert!(daemon_running(store.path()).unwrap());
    // The daemon holds `g`: commands use it without a local load (no
    // `Locked`, no load-time hint).
    for mode in [&["--daemon", "connect"][..], &[]] {
        let started = Instant::now();
        cli(store.path())
            .env(HINT_HOOK, "0")
            .args(mode)
            .args(["search", "g", "bca"])
            .assert()
            .success()
            .stdout(predicate::str::contains("found"))
            .stderr(predicate::str::contains(LOADED).not());
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    }
    cli(store.path()).args(["read", "g", "-t", "xyz"]).assert().success();
    let graphs = &status(store.path())["status"]["graphs"];
    assert_eq!(graphs[0]["graph"], "g");
    assert_eq!(graphs[0]["loaded"], true);
}

/// A long-lived client (shell, MCP) whose daemon restarted sends `hello`
/// again on `UnknownTenant` and says so once.
#[test]
fn a_long_lived_client_registers_again_after_a_daemon_restart() {
    let store = Store::new();
    let _stop = Stopper(store.path().into());
    create(store.path());
    cli(store.path()).args(["--daemon", "start", "-q", "list"]).assert().success();
    let mut options = ConnectOptions::new(store.path(), "test", TenantKind::Shell);
    options.daemon = DaemonMode::Connect;
    options.lifetime = Lifetime::LongLived;
    let connection = context_api::connect(options).unwrap();
    assert!(connection.remote().unwrap().is_registered());
    let info = || {
        connection.backend().execute(Request::new(Command::Info {
            graph: "g".into(),
        }))
    };
    assert!(info().is_ok());
    assert!(connection.take_notes().iter().all(|note| !note.contains("registered again")));
    assert_eq!(status(store.path())["status"]["tenants"][0]["name"], "test");
    cli(store.path()).args(["-q", "daemon", "stop", "--force"]).assert().success();
    cli(store.path()).args(["--daemon", "start", "-q", "list"]).assert().success();
    let response = info();
    assert!(response.is_ok(), "{response:?}");
    let notes = connection.take_notes();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("registered again"), "{notes:?}");
    assert_eq!(status(store.path())["status"]["tenants"][0]["name"], "test");
}

#[test]
fn daemon_off_on_a_graph_the_daemon_holds_is_locked_with_hints() {
    let store = Store::new();
    let _stop = Stopper(store.path().into());
    create(store.path());
    cli(store.path()).args(["--daemon", "start", "-q", "search", "g", "bca"]).assert().success();
    let pid = daemon_pid(store.path()).unwrap();
    cli(store.path())
        .args(["--daemon", "off", "read", "g", "-t", "xyz"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains(format!("graph g is locked by the store daemon (pid {pid})")))
        .stderr(predicate::str::contains("hint: to use the daemon"))
        .stderr(predicate::str::contains("hint: to release the graph: context-cli close g"));
    // `close` releases it; then in process works.
    cli(store.path()).args(["close", "g"]).assert().success().stdout(predicate::str::contains("closed g"));
    cli(store.path()).args(["--daemon", "off", "search", "g", "bca"]).assert().success();
}

#[test]
fn connect_on_a_cold_store_fails_and_starts_nothing() {
    let store = Store::new();
    create(store.path());
    cli(store.path())
        .args(["--daemon", "connect", "search", "g", "bca"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("error: daemon unavailable for store"))
        .stderr(predicate::str::contains("no daemon runs for this store"))
        .stderr(predicate::str::contains("hint: to start one: context-cli daemon start"))
        .stderr(predicate::str::contains("hint: to run without a daemon"));
    for file in [LOCK_FILE, SOCKET_FILE, LOG_FILE] {
        assert!(!store.path().join(file).exists(), "{file}");
    }
}

#[test]
fn auto_after_the_daemon_exited_runs_in_process() {
    let store = Store::new();
    create(store.path());
    // What a killed daemon leaves: a free lock and a stale socket.
    fs::write(store.path().join(LOCK_FILE), "").unwrap();
    drop(UnixListener::bind(store.path().join(SOCKET_FILE)).unwrap());
    assert!(store.path().join(SOCKET_FILE).exists());
    cli(store.path())
        .env(HINT_HOOK, "0")
        .args(["search", "g", "bca"])
        .assert()
        .success()
        .stderr(predicate::str::contains(LOADED));
}

/// A daemon whose lock was held when the client looked, and that stopped
/// before its socket answered, is a connection error under `auto`: the
/// client saw a daemon, so it never runs in process (§5.7).
#[test]
fn auto_fails_when_the_daemon_it_saw_stops_before_answering() {
    use std::io::{
        BufRead,
        BufReader,
    };
    let store = Store::new();
    let lock = fs::File::create(store.path().join(LOCK_FILE)).unwrap();
    lock.lock_exclusive().unwrap();
    let mut child = std::process::Command::new(BIN)
        .env_remove("CONTEXT_DAEMON")
        .env_remove("CONTEXT_SERVER")
        .arg("--store")
        .arg(store.path())
        .args(["--daemon-timeout", "30s", "read", "g", "--create", "-t", "xyz"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut text = String::new();
    // The client waits for the socket: it has seen the lock held.
    while !text.contains("waiting for the daemon") {
        assert!(stderr.read_line(&mut text).unwrap() > 0, "{text}");
    }
    drop(lock);
    stderr.read_to_string(&mut text).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1), "{text}");
    assert!(text.contains("error: daemon unavailable for store"), "{text}");
    assert!(text.contains("stopped before it answered"), "{text}");
    assert!(text.contains("hint: to run without a daemon"), "{text}");
    assert!(!store.graph_path("g").exists(), "nothing ran in process");
}

/// The lock is checked before the socket path is derived: a free lock on a
/// store whose socket path is too long (and no `XDG_RUNTIME_DIR`) means no
/// daemon, so `auto` runs in process. A daemon that cannot have a socket
/// there fails before it creates its lock file.
#[test]
fn auto_with_a_free_lock_on_a_long_store_path_runs_in_process() {
    let store = Store::new();
    let long = store.path().join("s".repeat(110));
    fs::create_dir(&long).unwrap();
    // Private: a store that others can write to gets a socket in /tmp.
    make_private(&long);
    cli(&long)
        .env_remove("XDG_RUNTIME_DIR")
        .args(["daemon", "run"])
        .timeout(Duration::from_secs(30))
        .assert()
        .failure()
        .stderr(predicate::str::contains("XDG_RUNTIME_DIR is not set"));
    assert!(!long.join(LOCK_FILE).exists(), "a failed start leaves no lock file");
    fs::write(long.join(LOCK_FILE), "").unwrap();
    cli(&long)
        .env_remove("XDG_RUNTIME_DIR")
        .args(["read", "g", "--create", "-t", "xyz"])
        .assert()
        .success();
    assert!(long.join("g.ctx").exists(), "it ran in process");
}

/// A long-lived connection (MCP, D5) learns that its event channel broke
/// when the daemon stops, and `reconnect` reaches the new daemon, registers
/// again and reopens the channel.
#[test]
fn a_long_lived_connection_reports_a_lost_channel_and_reconnects() {
    let store = Store::new();
    let _stop = Stopper(store.path().into());
    create(store.path());
    cli(store.path()).args(["--daemon", "start", "-q", "list"]).assert().success();
    let first = daemon_pid(store.path()).unwrap();
    let mut options = ConnectOptions::new(store.path(), "test", TenantKind::Shell);
    options.daemon = DaemonMode::Connect;
    options.lifetime = Lifetime::LongLived;
    let mut connection = context_api::connect(options).unwrap();
    connection.open_channel(|_| {}).unwrap();
    assert!(connection.channel_lost().is_none());
    cli(store.path()).args(["-q", "daemon", "stop", "--force"]).assert().success();
    let deadline = Instant::now() + Duration::from_secs(20);
    while connection.channel_lost().is_none() {
        assert!(Instant::now() < deadline, "the lost channel was not reported");
        std::thread::sleep(Duration::from_millis(20));
    }
    cli(store.path()).args(["--daemon", "start", "-q", "list"]).assert().success();
    let second = daemon_pid(store.path()).unwrap();
    assert_ne!(first, second);
    connection.reconnect().unwrap();
    let context_api::connect::Route::Daemon { daemon, .. } = connection.route() else {
        panic!("{:?}", connection.route())
    };
    assert_eq!(daemon.pid, second);
    assert!(connection.channel_lost().is_none());
    let response = connection.backend().execute(Request::new(Command::Info { graph: "g".into() }));
    assert!(response.is_ok(), "{response:?}");
    assert!(connection.take_notes().iter().any(|note| note.contains("registered") || note.contains("registration")));
    let tenants = &status(store.path())["status"]["tenants"];
    assert_eq!(tenants[0]["name"], "test", "{tenants}");
}
