//! The connection path of the CLI (daemon plan task D4, §8): `--daemon
//! off|auto|connect|start`, starting the store's daemon, the daemon host
//! lookup, version and protocol checks, the socket owner check, the spawned
//! daemon's environment, wait lines and the load-time hint.

#![cfg(all(unix, feature = "server"))]

mod common;

use std::{
    fs,
    io::Read,
    os::unix::{
        fs::{
            MetadataExt,
            PermissionsExt,
        },
        net::UnixListener,
    },
    path::{
        Path,
        PathBuf,
    },
    process::{
        Child,
        Stdio,
    },
    time::{
        Duration,
        Instant,
    },
};

use common::Store;
use context_api::{
    Command,
    ConnectOptions,
    Control,
    DaemonMode,
    Lifetime,
    Request,
    TenantKind,
    client::RemoteBackend,
    connect::daemon_running,
    daemon::{
        LOCK_FILE,
        LOG_FILE,
        SOCKET_FILE,
    },
};
use fs2::FileExt;
use predicates::prelude::*;
use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_context-cli");
/// Any in-process load prints the load-time hint with this hook.
const HINT_HOOK: &str = "CONTEXT_TEST_LOAD_HINT_MS";
const LOADED: &str = "keeps it loaded";

/// `<bin> --store <store>` with a clean environment.
fn cli_at(
    bin: &Path,
    store: &Path,
) -> assert_cmd::Command {
    let mut cmd = assert_cmd::Command::new(bin);
    for var in [
        "CONTEXT_SERVER",
        "CONTEXT_STORE",
        "CONTEXT_TOKEN",
        "CONTEXT_DAEMON",
        "CONTEXT_DAEMON_TIMEOUT",
        HINT_HOOK,
        "CONTEXT_TEST_NOT_A_DAEMON_HOST",
        "CONTEXT_TEST_SOCKET_UID",
    ] {
        cmd.env_remove(var);
    }
    cmd.arg("--store").arg(store);
    cmd
}

fn cli(store: &Path) -> assert_cmd::Command {
    cli_at(Path::new(BIN), store)
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// `daemon status --format json`.
fn status(store: &Path) -> Value {
    let output = cli(store).args(["daemon", "status", "--format", "json"]).output().unwrap();
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("{err}: {}{}", String::from_utf8_lossy(&output.stdout), stderr(&output)))
}

fn daemon_pid(store: &Path) -> Option<u32> {
    status(store)["status"]["daemon"]["pid"].as_u64().map(|pid| pid as u32)
}

fn alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
        && !fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| stat.contains(") Z "))
}

/// Stops the store's daemon (if any) when dropped.
struct Stopper(PathBuf);

impl Drop for Stopper {
    fn drop(&mut self) {
        let pid = daemon_running(&self.0).unwrap_or(false).then(|| daemon_pid(&self.0)).flatten();
        let _ = cli(&self.0).args(["-q", "daemon", "stop", "--force"]).timeout(Duration::from_secs(60)).output();
        if let Some(pid) = pid {
            let deadline = Instant::now() + Duration::from_secs(10);
            while alive(pid) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if alive(pid) {
                let _ = std::process::Command::new("kill").args(["-9", &pid.to_string()]).status();
            }
        }
    }
}

/// The arguments of a process.
fn cmdline(pid: u32) -> Vec<String> {
    fs::read(format!("/proc/{pid}/cmdline"))
        .unwrap()
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect()
}

/// A daemon run by the test itself, killed when dropped.
struct TestDaemon(Child);

impl Drop for TestDaemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A daemon run by the test itself (`daemon run ARGS`), ready when this
/// returns.
fn run_daemon(
    store: &Path,
    args: &[&str],
) -> TestDaemon {
    run_daemon_at(Path::new(BIN), store, args)
}

/// [`run_daemon`] with the binary at `bin`.
fn run_daemon_at(
    bin: &Path,
    store: &Path,
    args: &[&str],
) -> TestDaemon {
    let child = std::process::Command::new(bin)
        .env_remove("CONTEXT_STORE")
        .arg("--store")
        .arg(store)
        .args(["daemon", "run"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let socket = store.join(SOCKET_FILE);
    let deadline = Instant::now() + Duration::from_secs(20);
    while RemoteBackend::unix(&socket).health_within(Duration::from_secs(1)).is_err() {
        assert!(Instant::now() < deadline, "the daemon did not answer");
        std::thread::sleep(Duration::from_millis(20));
    }
    TestDaemon(child)
}

/// Wait until the daemon exits.
fn exited(daemon: &mut TestDaemon) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if daemon.0.try_wait().unwrap().is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn create(store: &Path) {
    cli(store).args(["--daemon", "off", "create", "g", "abcabca", "bcab"]).assert().success();
}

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
    fs::set_permissions(&long, fs::Permissions::from_mode(0o700)).unwrap();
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

#[test]
fn auto_with_a_silent_or_incompatible_daemon_fails_and_runs_nothing() {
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
    assert!(!store.graph_path("g").exists(), "nothing ran in process");
    drop(lock);

    // A daemon of another protocol.
    let _stop = Stopper(store.path().into());
    let mut daemon = run_daemon(store.path(), &["--report-protocol", "2"]);
    cli(store.path())
        .args(["read", "g", "--create", "-t", "xyz"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("error: daemon incompatible: daemon "))
        .stderr(predicate::str::contains("(protocol 2, pid "))
        .stderr(predicate::str::contains("(protocol 1)"))
        .stderr(predicate::str::contains("hint: to replace it now"));
    assert!(!store.graph_path("g").exists(), "nothing ran in process");
    cli(store.path()).args(["-q", "daemon", "stop", "--force"]).assert().success();
    assert!(exited(&mut daemon));
}

#[test]
fn protocol_mismatch_replaces_only_an_idle_daemon_and_a_replaced_binary_gives_one_note() {
    let store = Store::new();
    let _stop = Stopper(store.path().into());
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
    let installed = link(dir.path(), "context-cli");
    let mut other = run_daemon_at(&installed, store.path(), &[]);
    let output = cli(store.path()).args(["search", "g", "bca"]).output().unwrap();
    assert!(output.status.success());
    assert_eq!(stderr(&output).matches("note: ").count(), 0, "{}", stderr(&output));
    assert_eq!(status(store.path())["status"]["daemon"]["binary_replaced"], false);

    let next = dir.path().join("context-cli.new");
    fs::copy(BIN, &next).unwrap();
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
    let dir = tempfile::Builder::new().tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// `dir/name` as a hard link of the CLI binary.
fn link(
    dir: &Path,
    name: &str,
) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    fs::hard_link(BIN, &path).unwrap();
    path
}

/// `--daemon start` with `bin` and `PATH`, as a caller that does not host
/// the daemon itself unless `hosts`; the daemon's program (argv[0]).
fn started_host(
    bin: &Path,
    store: &Path,
    path: &str,
    hosts: bool,
) -> Result<String, String> {
    let mut cmd = cli_at(bin, store);
    cmd.env("PATH", path);
    if !hosts {
        cmd.env("CONTEXT_TEST_NOT_A_DAEMON_HOST", "1");
    }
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
#[cfg(debug_assertions)]
fn the_daemon_host_is_the_caller_then_its_directory_then_path() {
    let dir = link_dir();
    let store = dir.path().join("store");
    fs::create_dir(&store).unwrap();
    fs::set_permissions(&store, fs::Permissions::from_mode(0o700)).unwrap();
    let _stop = Stopper(store.clone());
    let system = "/usr/bin:/bin";

    // The caller hosts the daemon.
    assert_eq!(started_host(Path::new(BIN), &store, system, true).unwrap(), BIN);
    // `context-http` next to the caller.
    let caller = link(&dir.path().join("a"), "context-cli");
    let next = link(&dir.path().join("a"), "context-http");
    assert_eq!(started_host(&caller, &store, system, false).unwrap(), next.display().to_string());
    // `context-http` on PATH.
    let caller = link(&dir.path().join("b"), "context-cli");
    let on_path = link(&dir.path().join("p"), "context-http");
    let path = format!("{}:{system}", dir.path().join("p").display());
    assert_eq!(started_host(&caller, &store, &path, false).unwrap(), on_path.display().to_string());
    // None: `DaemonUnavailable` with the install hint.
    let err = started_host(&caller, &store, system, false).unwrap_err();
    assert!(err.contains("error: daemon unavailable"), "{err}");
    assert!(err.contains("no daemon host found"), "{err}");
    assert!(err.contains("hint: install context-http"), "{err}");
    assert!(!daemon_running(&store).unwrap());
}

#[test]
fn a_daemon_that_cannot_start_reports_its_log() {
    let store = Store::new();
    create(store.path());
    for file in [LOCK_FILE, LOG_FILE, ".daemon.start.lock"] {
        fs::write(store.path().join(file), "").unwrap();
    }
    // The daemon cannot create its socket in a read-only store.
    fs::set_permissions(store.path(), fs::Permissions::from_mode(0o500)).unwrap();
    let output = cli(store.path())
        .args(["--daemon", "start", "read", "g", "-t", "xyz"])
        .output()
        .unwrap();
    fs::set_permissions(store.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let stderr = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("error: daemon unavailable"), "{stderr}");
    assert!(stderr.contains("the daemon could not start"), "{stderr}");
    assert!(stderr.contains("hint: last lines of"), "{stderr}");
    assert!(stderr.contains("Permission denied"), "{stderr}");
    assert!(stderr.contains("hint: to run without a daemon"), "{stderr}");
    // Nothing ran in process.
    cli(store.path())
        .args(["--daemon", "off", "inputs", "g"])
        .assert()
        .success()
        .stdout(predicate::str::contains("xyz").not());
}

/// A text of `len` chars that takes a while to read.
fn words(len: usize) -> String {
    let words = ["alpha", "beta", "gamma", "delta", "eps", "zeta", "eta", "theta", "iota", "kappa"];
    let mut seed: u64 = 7;
    let mut text = String::new();
    while text.len() < len {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        text.push_str(words[(seed >> 33) as usize % words.len()]);
        text.push(' ');
    }
    text.truncate(len);
    text
}

#[test]
fn a_queued_read_prints_wait_lines_with_and_without_an_estimate() {
    let store = Store::new();
    let _stop = Stopper(store.path().into());
    cli(store.path()).args(["--daemon", "start", "-q", "new", "g"]).assert().success();
    let text = store.path().join("long.txt");
    fs::write(&text, words(5000)).unwrap();
    let mut first = std::process::Command::new(BIN)
        .env_remove("CONTEXT_DAEMON")
        .arg("--store")
        .arg(store.path())
        .args(["read", "g", "-f"])
        .arg(&text)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while status(store.path())["status"]["graphs"][0]["running"].is_null() {
        assert!(Instant::now() < deadline, "the first read did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Queued behind the first read: no rate is known before the first
    // read has run for a while, then its estimate appears.
    let output = cli(store.path()).args(["read", "g", "-t", "xyzzy"]).output().unwrap();
    assert!(first.wait().unwrap().success());
    let stderr = stderr(&output);
    assert!(output.status.success(), "{stderr}");
    let waits: Vec<&str> = stderr.lines().filter(|line| line.starts_with("waiting for g: write by")).collect();
    assert!(
        waits.iter().any(|line| line.ends_with(", 1 ahead") && !line.contains(" left)")),
        "a wait without an estimate: {stderr}"
    );
    assert!(
        waits.iter().any(|line| line.contains(" left), 1 ahead")),
        "a wait with an estimate: {stderr}"
    );
}

/// `--wait` in process: the file lock of another process is waited for,
/// shown as a wait line naming its pid without an estimate.
#[test]
fn wait_in_process_shows_the_file_lock_holder() {
    use context_api::store::{
        GraphStore,
        OpenMode,
    };
    let store = Store::new();
    create(store.path());
    let held = GraphStore::new(store.path()).open("g", OpenMode::Exclusive).unwrap();
    let child = std::process::Command::new(BIN)
        .env_remove("CONTEXT_DAEMON")
        .arg("--store")
        .arg(store.path())
        .args(["--daemon", "off", "--wait", "20s", "read", "g", "-t", "xyz"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(700));
    drop(held);
    let output = child.wait_with_output().unwrap();
    let stderr = stderr(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!("waiting for g: file lock held by pid {}\n", std::process::id())),
        "{stderr}"
    );
}

#[test]
fn a_slow_in_process_load_prints_the_hint_once() {
    let store = Store::new();
    create(store.path());
    for mode in [&["--daemon", "off"][..], &[]] {
        let output = cli(store.path()).env(HINT_HOOK, "0").args(mode).args(["search", "g", "bca"]).output().unwrap();
        let stderr = stderr(&output);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(stderr.matches("hint: graph g loaded in").count(), 1, "{stderr}");
        assert!(stderr.contains("s; `--daemon start` keeps it loaded"), "{stderr}");
    }
    // Under a second (the real threshold): nothing.
    cli(store.path())
        .args(["search", "g", "bca"])
        .assert()
        .success()
        .stderr(predicate::str::contains("hint:").not());
}

#[test]
#[cfg(debug_assertions)]
fn a_socket_of_another_uid_is_refused_before_any_request() {
    let store = Store::new();
    let lock = fs::File::create(store.path().join(LOCK_FILE)).unwrap();
    lock.lock_exclusive().unwrap();
    let listener = UnixListener::bind(store.path().join(SOCKET_FILE)).unwrap();
    listener.set_nonblocking(true).unwrap();
    // The hook makes the client expect another owner than the real one.
    let other = (fs::metadata(store.path()).unwrap().uid() + 1).to_string();
    cli(store.path())
        .env("CONTEXT_TEST_SOCKET_UID", &other)
        .args(["--daemon", "connect", "list"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains(format!("not by this user (uid {other}); refusing to use it")));
    match listener.accept() {
        Err(err) => assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock),
        Ok((mut stream, _)) => {
            let mut sent = Vec::new();
            let _ = stream.read_to_end(&mut sent);
            panic!("the client connected and sent {} bytes", sent.len());
        },
    }
}

#[test]
#[cfg(target_os = "linux")]
fn the_spawned_daemon_gets_only_the_allowed_environment() {
    let store = Store::new();
    let _stop = Stopper(store.path().into());
    cli(store.path())
        .env("CONTEXT_TEST_SECRET", "do-not-pass")
        .env("RUST_LOG", "info")
        .args(["--daemon", "start", "-q", "list"])
        .assert()
        .success();
    let pid = daemon_pid(store.path()).unwrap();
    let environ = fs::read(format!("/proc/{pid}/environ")).unwrap();
    let names: Vec<String> = environ
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| String::from_utf8_lossy(entry).split('=').next().unwrap().to_string())
        .collect();
    let allowed = ["PATH", "HOME", "XDG_RUNTIME_DIR", "RUST_LOG"];
    assert!(names.iter().all(|name| allowed.contains(&name.as_str())), "{names:?}");
    assert!(names.contains(&"RUST_LOG".to_string()) && names.contains(&"PATH".to_string()), "{names:?}");
    // Detached: its own session, in the store directory.
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields: Vec<&str> = stat.rsplit_once(')').unwrap().1.split_whitespace().collect();
    assert_eq!(fields[3], pid.to_string(), "session id (setsid): {stat}");
    assert_eq!(
        fs::read_link(format!("/proc/{pid}/cwd")).unwrap(),
        store.path().canonicalize().unwrap()
    );
    assert_eq!(fs::read_link(format!("/proc/{pid}/fd/0")).unwrap(), Path::new("/dev/null"));
    assert_eq!(fs::read_link(format!("/proc/{pid}/fd/1")).unwrap(), Path::new("/dev/null"));
    assert_eq!(
        fs::read_link(format!("/proc/{pid}/fd/2")).unwrap(),
        store.path().canonicalize().unwrap().join(LOG_FILE)
    );
}

fn tenant_names(store: &Path) -> Vec<String> {
    status(store)["status"]["tenants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tenant| tenant["name"].as_str().unwrap().to_string())
        .collect()
}

/// A shell registers as a tenant and ends it when it exits; a one-shot
/// command leaves none.
#[test]
fn a_shell_exit_ends_its_tenant_and_a_one_shot_command_leaves_none() {
    let store = Store::new();
    let _stop = Stopper(store.path().into());
    create(store.path());
    cli(store.path()).args(["--daemon", "start", "-q", "list"]).assert().success();
    cli(store.path()).args(["search", "g", "bca"]).assert().success();
    assert_eq!(tenant_names(store.path()), Vec::<String>::new());
    cli(store.path())
        .args(["--daemon", "connect", "shell"])
        .write_stdin("search g bca\n")
        .assert()
        .success();
    assert_eq!(tenant_names(store.path()), Vec::<String>::new());
}
