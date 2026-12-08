//! Silent, incompatible and replaced daemons, the daemon host lookup and
//! the daemon log.

use super::*;

#[test]
fn a_silent_or_incompatible_daemon_fails_and_runs_nothing() {
    let store = Store::new();
    // The lock is held but nothing answers on the socket.
    let lock = fs::File::create(store.path().join(LOCK_FILE)).unwrap();
    lock.lock_exclusive().unwrap();
    let started = Instant::now();
    cli(store.path())
        .args(["--daemon-timeout", "1s", "read", "g", "--create", "-t", "xyz"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("does not answer within 1 s"))
        .stderr(predicate::str::contains("hint: to troubleshoot"));
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert!(!store.graph_path("g").exists(), "nothing ran");
    drop(lock);

    // A daemon of another protocol (`connect` never replaces it).
    let mut daemon = run_daemon(store.path(), &["--report-protocol", "2"]);
    cli(store.path())
        .args(["--daemon", "connect", "read", "g", "--create", "-t", "xyz"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("error: daemon incompatible: daemon "))
        .stderr(predicate::str::contains("(protocol 2, pid "))
        .stderr(predicate::str::contains("(protocol 1)"))
        .stderr(predicate::str::contains("hint: to replace it now"))
        .stderr(predicate::str::contains("hint: the daemon log: "))
        .stderr(predicate::str::contains("--daemon off").not());
    assert!(!store.graph_path("g").exists(), "nothing ran");
    cli(store.path()).args(["-q", "daemon", "stop", "--force"]).assert().success();
    assert!(exited(&mut daemon));
}

#[test]
fn protocol_mismatch_replaces_only_an_idle_daemon_and_a_replaced_binary_gives_one_note() {
    let store = Store::new();
    create(store.path());
    let socket = store.path().join(SOCKET_FILE);

    // Busy (a loaded graph): `start` does not replace it.
    let mut busy = run_daemon(store.path(), &["--report-protocol", "2"]);
    RemoteBackend::unix(&socket).control(Control::Load { graph: "g".into() }).unwrap();
    cli(store.path())
        .args(["--daemon", "start", "search", "g", "bca"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("daemon incompatible"))
        .stderr(predicate::str::contains("hint: the daemon is busy"))
        .stderr(predicate::str::contains("loaded graphs: g"));
    assert!(busy.0.try_wait().unwrap().is_none(), "the busy daemon still runs");
    cli(store.path()).args(["-q", "daemon", "stop", "--force"]).assert().success();
    assert!(exited(&mut busy));

    // Idle: `start` stops it and starts a daemon of this protocol.
    let mut idle = run_daemon(store.path(), &["--report-protocol", "2"]);
    cli(store.path())
        .args(["--daemon", "start", "search", "g", "bca"])
        .assert()
        .success()
        .stdout(predicate::str::contains("found"));
    assert!(exited(&mut idle), "the idle daemon was replaced");
    assert_eq!(status(store.path())["status"]["daemon"]["protocol"], 1);
    cli(store.path()).args(["-q", "daemon", "stop", "--force"]).assert().success();

    // Same protocol, same binary: no note. Another build installed over the
    // daemon's binary: one note, and `daemon status` shows it.
    let dir = link_dir();
    let installed = link(host(), dir.path(), "context-http");
    let mut other = run_daemon_at(&installed, store.path(), &[]);
    let output = cli(store.path()).args(["search", "g", "bca"]).output().unwrap();
    assert!(output.status.success());
    assert_eq!(stderr(&output).matches("note: ").count(), 0, "{}", stderr(&output));
    assert_eq!(status(store.path())["status"]["daemon"]["binary_replaced"], false);

    let next = dir.path().join("context-http.new");
    fs::copy(host(), &next).unwrap();
    fs::rename(&next, &installed).unwrap();
    let output = cli(store.path()).args(["search", "g", "bca"]).output().unwrap();
    assert!(output.status.success());
    let stderr = stderr(&output);
    assert_eq!(stderr.matches("note: ").count(), 1, "{stderr}");
    assert!(stderr.contains("runs a binary that was replaced since it started"), "{stderr}");
    assert!(stderr.contains("daemon stop"), "{stderr}");
    assert_eq!(status(store.path())["status"]["daemon"]["binary_replaced"], true);
    let text = cli(store.path()).args(["daemon", "status"]).output().unwrap();
    assert!(String::from_utf8_lossy(&text.stdout).contains("binary: replaced"), "{:?}", text);
    cli(store.path()).args(["-q", "daemon", "stop", "--force"]).assert().success();
    assert!(exited(&mut other));
}

/// A temporary directory next to the binary (one filesystem, so the binary
/// can be hard-linked into it).
fn link_dir() -> tempfile::TempDir {
    private_tempdir_in(Path::new(env!("CARGO_TARGET_TMPDIR")))
}

/// `dir/name` as a hard link of `binary`.
fn link(
    binary: &Path,
    dir: &Path,
    name: &str,
) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    fs::hard_link(binary, &path).unwrap();
    path
}

/// `--daemon start` with `bin` and `PATH`; the daemon's program (argv[0]).
fn started_host(
    bin: &Path,
    store: &Path,
    path: &str,
) -> Result<String, String> {
    let mut cmd = cli_at(bin, store);
    cmd.env("PATH", path);
    let output = cmd.args(["--daemon", "start", "-q", "list"]).output().unwrap();
    if !output.status.success() {
        return Err(stderr(&output));
    }
    let pid = daemon_pid(store).unwrap();
    let program = cmdline(pid)[0].clone();
    cli(store).args(["-q", "daemon", "stop", "--force"]).assert().success();
    Ok(program)
}

#[test]
fn the_daemon_host_is_next_to_the_caller_then_on_path() {
    let dir = link_dir();
    let store = dir.path().join("store");
    fs::create_dir(&store).unwrap();
    make_private(&store);
    let _stop = Stopper(store.clone());
    let system = "/usr/bin:/bin";

    // `context-http` next to the caller.
    let caller = link(Path::new(BIN), &dir.path().join("a"), "context-cli");
    let next = link(host(), &dir.path().join("a"), "context-http");
    assert_eq!(started_host(&caller, &store, system).unwrap(), next.display().to_string());
    // `context-http` on PATH.
    let caller = link(Path::new(BIN), &dir.path().join("b"), "context-cli");
    let on_path = link(host(), &dir.path().join("p"), "context-http");
    let path = format!("{}:{system}", dir.path().join("p").display());
    assert_eq!(started_host(&caller, &store, &path).unwrap(), on_path.display().to_string());
    // None: `DaemonUnavailable` with the install hint.
    let err = started_host(&caller, &store, system).unwrap_err();
    assert!(err.contains("error: daemon unavailable"), "{err}");
    assert!(err.contains("no daemon host found"), "{err}");
    assert!(err.contains("hint: install context-http"), "{err}");
    assert!(!daemon_running(&store).unwrap());
}

/// `daemon start` spawns `context-http daemon run` (redesign D2): a fake
/// `context-http` on `PATH` records its arguments.
#[test]
fn daemon_start_spawns_context_http_with_the_store_and_its_flags() {
    let dir = link_dir();
    let store = dir.path().join("store");
    fs::create_dir(&store).unwrap();
    make_private(&store);
    let _stop = Stopper(store.clone());
    // No `context-http` next to the caller: the one on PATH is the host.
    let caller = link(Path::new(BIN), &dir.path().join("a"), "context-cli");
    let fake = dir.path().join("p");
    fs::create_dir(&fake).unwrap();
    let argv = dir.path().join("argv");
    let script = fake.join("context-http");
    fs::write(&script, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", argv.display())).unwrap();
    chmod(&script, 0o700);

    let output = cli_at(&caller, &store)
        .env("PATH", format!("{}:/usr/bin:/bin", fake.display()))
        .args(["--daemon-timeout", "2s", "daemon", "start", "--idle-exit", "1m"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "the fake host runs no daemon");
    assert!(stderr(&output).contains("context-http daemon run"), "{}", stderr(&output));
    let store = store.canonicalize().unwrap();
    assert_eq!(
        fs::read_to_string(&argv).unwrap().lines().collect::<Vec<_>>(),
        ["daemon", "run", "--store", store.to_str().unwrap(), "--idle-exit", "60000ms"]
    );
    assert!(!daemon_running(&store).unwrap());
}

#[test]
fn a_daemon_that_cannot_start_reports_its_log() {
    let store = Store::new();
    create(store.path());
    let graph = fs::read(store.graph_path("g")).unwrap();
    for file in [LOCK_FILE, LOG_FILE, ".daemon.start.lock"] {
        fs::write(store.path().join(file), "").unwrap();
    }
    // The daemon cannot create its socket in a read-only store.
    chmod(store.path(), 0o500);
    let output = cli(store.path())
        .args(["--daemon", "start", "read", "g", "-t", "xyz"])
        .output()
        .unwrap();
    make_private(store.path());
    let stderr = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("error: daemon unavailable"), "{stderr}");
    assert!(stderr.contains("the daemon could not start"), "{stderr}");
    assert!(stderr.contains("hint: last lines of"), "{stderr}");
    assert!(stderr.contains("Permission denied"), "{stderr}");
    assert!(stderr.contains("daemon status"), "{stderr}");
    assert!(!stderr.contains("--daemon off"), "{stderr}");
    // Nothing ran.
    assert_eq!(fs::read(store.graph_path("g")).unwrap(), graph);
}
