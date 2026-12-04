//! The store daemon (plan `20261201_PLAN_CONTEXT_DAEMON.md` §8, D3 and
//! D3b): its lock, socket, tenants, controls, events, idle exit and log; the
//! graph locks of the TCP server, which writes no discovery files; and its
//! public listeners with per-client tokens, and `serve`.

#![cfg(unix)]

mod common;

use std::{
    io::BufRead,
    os::unix::fs::{
        DirBuilderExt,
        PermissionsExt,
    },
    path::{
        Path,
        PathBuf,
    },
    process::{
        Child,
        Command,
        ExitStatus,
        Stdio,
    },
    time::{
        Duration,
        Instant,
    },
};

use common::*;
use context_api::{
    daemon::{
        socket_path_in,
        BinaryIdentity,
        EXIT_ALREADY_RUNNING,
    },
    store::{
        GraphStore,
        OpenMode,
    },
    ErrorKind,
};
use context_http::{
    Daemon,
    DaemonConfig,
    Error,
    SaveArg,
    ServerConfig,
    Serving,
};
use fs2::FileExt;
use futures_util::{
    SinkExt,
    StreamExt,
};
use http_body_util::{
    BodyExt,
    Full,
};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use reqwest::StatusCode;
use serde_json::{
    json,
    Value,
};
use tempfile::TempDir;
use tokio::{
    net::UnixStream,
    sync::oneshot,
    task::JoinHandle,
};
use tokio_tungstenite::{
    tungstenite::{
        client::IntoClientRequest,
        Message,
    },
    WebSocketStream,
};

const WAIT: Duration = Duration::from_secs(60);

// ── harness ─────────────────────────────────────────────────────────

type UnixWs = WebSocketStream<UnixStream>;

/// HTTP and WebSocket client of a store socket.
#[derive(Clone)]
struct Sock(PathBuf);

impl Sock {
    async fn try_send(
        &self,
        method: &str,
        path: &str,
        secret: Option<&str>,
        body: String,
    ) -> Result<(u16, Value), String> {
        let stream = UnixStream::connect(&self.0).await.map_err(|e| e.to_string())?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.map_err(|e| e.to_string())?;
        tokio::spawn(connection);
        let mut request = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost")
            .header("content-type", "application/json");
        if let Some(secret) = secret {
            request = request.header("authorization", format!("Bearer {secret}"));
        }
        let response = sender
            .send_request(request.body(Full::new(Bytes::from(body))).unwrap())
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.map_err(|e| e.to_string())?.to_bytes();
        let value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        Ok((status, value))
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        secret: Option<&str>,
        body: Value,
    ) -> (u16, Value) {
        let body = if body.is_null() { String::new() } else { body.to_string() };
        self.try_send(method, path, secret, body)
            .await
            .unwrap_or_else(|err| panic!("{method} {path}: {err}"))
    }

    async fn execute(
        &self,
        secret: Option<&str>,
        request: Value,
    ) -> (u16, Value) {
        self.send("POST", "/v1/execute", secret, request).await
    }

    /// Register a tenant: (secret, public id).
    async fn hello(
        &self,
        name: &str,
    ) -> (String, String) {
        let (status, reply) = self
            .send("POST", "/v1/hello", None, json!({ "name": name, "kind": "cli", "pid": 1, "protocol": 1 }))
            .await;
        assert_eq!(status, 200, "{reply}");
        let ok = &reply["ok"];
        assert_eq!(ok["reply"], "hello", "{reply}");
        (ok["tenant_secret"].as_str().unwrap().into(), ok["public_id"].as_str().unwrap().into())
    }

    async fn lease(
        &self,
        secret: &str,
        graph: &str,
        mode: &str,
    ) -> Value {
        let (status, reply) =
            self.send("POST", "/v1/leases", Some(secret), json!({ "graph": graph, "mode": mode })).await;
        assert_eq!(status, 200, "{reply}");
        reply
    }

    async fn status(&self) -> Value {
        let (status, reply) = self.send("GET", "/v1/status", None, Value::Null).await;
        assert_eq!(status, 200, "{reply}");
        reply["ok"]["status"].clone()
    }

    /// Poll `status` until `done` holds (panics after `within`).
    async fn status_until(
        &self,
        within: Duration,
        done: impl Fn(&Value) -> bool,
    ) -> Value {
        let start = Instant::now();
        loop {
            let status = self.status().await;
            if done(&status) {
                return status;
            }
            assert!(start.elapsed() < within, "status never matched: {status:#}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// `/v1/health` once the daemon answers.
    async fn ready(&self) -> Value {
        let start = Instant::now();
        loop {
            if let Ok((200, health)) = self.try_send("GET", "/v1/health", None, String::new()).await {
                return health;
            }
            assert!(start.elapsed() < WAIT, "daemon at {} never answered", self.0.display());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn ws(
        &self,
        secret: Option<&str>,
        query: &str,
    ) -> UnixWs {
        let stream = UnixStream::connect(&self.0).await.unwrap();
        let mut request = format!("ws://localhost/v1/ws{query}").into_client_request().unwrap();
        if let Some(secret) = secret {
            request.headers_mut().insert("authorization", format!("Bearer {secret}").parse().unwrap());
        }
        tokio_tungstenite::client_async(request, stream).await.expect("ws connects").0
    }
}

/// The next JSON message of `ws` that matches `wanted`.
async fn ws_until(
    ws: &mut UnixWs,
    wanted: impl Fn(&Value) -> bool,
) -> Value {
    loop {
        let message = tokio::time::timeout(WAIT, ws.next())
            .await
            .expect("ws message in time")
            .expect("ws open")
            .expect("ws message");
        if let Message::Text(text) = message {
            let value: Value = serde_json::from_str(text.as_str()).unwrap();
            if wanted(&value) {
                return value;
            }
        }
    }
}

fn tenant<'a>(
    status: &'a Value,
    public_id: &str,
) -> Option<&'a Value> {
    status["tenants"].as_array().unwrap().iter().find(|t| t["public_id"] == public_id)
}

fn graph<'a>(
    status: &'a Value,
    name: &str,
) -> Option<&'a Value> {
    status["graphs"].as_array().unwrap().iter().find(|g| g["graph"] == name)
}

fn create(
    graph: &str,
    text: &str,
) -> Value {
    json!({ "command": "create", "graph": graph, "inputs": [{ "kind": "text", "text": text }] })
}

fn read(
    graph: &str,
    text: &str,
) -> Value {
    json!({ "command": "read", "graph": graph, "inputs": [{ "kind": "text", "text": text }] })
}

/// A daemon served by this test process.
struct TestDaemon {
    dir: TempDir,
    store: PathBuf,
    sock: Sock,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<Result<(), Error>>,
}

impl TestDaemon {
    async fn start_with(configure: impl FnOnce(&mut DaemonConfig)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = DaemonConfig::new(dir.path().join("store"));
        config.runtime_dir = None;
        configure(&mut config);
        Self::start_in(dir, config).await
    }

    async fn start_in(
        dir: TempDir,
        config: DaemonConfig,
    ) -> Self {
        let store = config.store_dir.clone();
        let daemon = Daemon::bind(config).await.expect("daemon binds");
        let sock = Sock(daemon.socket().to_path_buf());
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(daemon.run(async move {
            let _ = stopped.await;
        }));
        Self {
            dir,
            store,
            sock,
            stop: Some(stop),
            task,
        }
    }

    async fn stop(mut self) -> TempDir {
        self.stop.take().unwrap().send(()).unwrap();
        self.exited().await
    }

    /// Wait until the daemon exits (by itself, unless stopped).
    async fn exited(self) -> TempDir {
        let Self { dir, stop, task, .. } = self;
        tokio::time::timeout(WAIT, task)
            .await
            .expect("daemon exits")
            .unwrap()
            .expect("clean exit");
        drop(stop);
        dir
    }
}

/// `context-http daemon run --store STORE ARGS` with stderr piped.
fn spawn_daemon(
    store: &Path,
    args: &[&str],
) -> Child {
    Command::new(env!("CARGO_BIN_EXE_context-http"))
        .args(["daemon", "run", "--store"])
        .arg(store)
        .args(args)
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("daemon process starts")
}

fn wait_exit(child: &mut Child) -> ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        assert!(start.elapsed() < WAIT, "daemon process {} did not exit", child.id());
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn terminate(child: &Child) {
    // SAFETY: sends a signal to our own child process.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
}

fn uid() -> u32 {
    // SAFETY: getuid has no preconditions.
    unsafe { libc::getuid() }
}

/// File names in `dir`, sorted.
fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

// ── lock, socket and lifetime ───────────────────────────────────────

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
    std::fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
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

fn chmod(
    path: &Path,
    mode: u32,
) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A store that others can write to (a codespace's `/workspaces`) works:
/// the socket, lock and log go to the private `context-engine-<uid>`
/// directory, also when a runtime directory is set, and the store keeps no
/// daemon file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_store_that_others_can_write_to_keeps_no_daemon_file() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
    let store = dir.path().join("store");
    std::fs::create_dir(&store).unwrap();
    chmod(&store, 0o777);

    let base = dir.path().join("tmp");
    let mut config = DaemonConfig::new(&store);
    config.runtime_dir = Some(runtime.clone());
    config.fallback_dir = Some(base.clone());
    let outside = base.join(format!("context-engine-{}", uid()));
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
    std::fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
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
    assert_eq!(socket.parent().unwrap(), Path::new(&format!("/tmp/context-engine-{}", uid())));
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
    let fallback = base.join(format!("context-engine-{}", uid()));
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
        std::fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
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

/// A daemon refuses to start while a daemon holds the lock of the other
/// place (the store was made private or shared since).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_daemon_refuses_when_the_other_places_lock_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("tmp");
    std::fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_exit_saves_and_removes_the_socket() {
    let daemon = TestDaemon::start_with(|config| {
        config.save = SaveArg::Manual;
        config.timing.lease_idle = Duration::from_millis(200);
        config.timing.graph_idle = Duration::from_millis(200);
        config.idle_exit = Duration::from_millis(300);
    })
    .await;
    let sock = daemon.sock.clone();
    let store = daemon.store.clone();
    let (status, reply) = sock.execute(None, create("g", "abcabc")).await;
    assert_eq!(status, 200, "{reply}");
    let (status, reply) = sock.execute(None, read("g", "the idle text")).await;
    assert_eq!(status, 200, "{reply}");
    // A connected tenant does not keep the daemon alive.
    let (secret, _) = sock.hello("idle").await;
    let _ws = sock.ws(Some(&secret), "").await;
    let _dir = daemon.exited().await;
    assert!(!sock.0.exists(), "the socket is removed");
    let reply = local_execute(&one_shot_session(&store), json!({ "command": "info", "graph": "g" }));
    assert_eq!(ok(&reply, "graph")["input_count"], 2, "the read was saved: {reply}");
    GraphStore::new(&store).open("g", OpenMode::Exclusive).expect("the graph lock is released");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_is_refused_while_others_hold_leases() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    sock.execute(None, create("g", "abcabc")).await;
    let (holder, holder_id) = sock.hello("holder").await;
    sock.lease(&holder, "g", "shared").await;
    let (other, _) = sock.hello("other").await;

    let (status, reply) = sock.send("POST", "/v1/daemon/shutdown", Some(&other), json!({})).await;
    assert_eq!((status, error_kind(&reply)), (409, "locked"), "{reply}");
    assert!(reply["error"]["message"].as_str().unwrap().contains(&holder_id), "{reply}");
    assert!(!reply["error"]["hints"].as_array().unwrap().is_empty(), "{reply}");
    assert_eq!(reply["error"]["holder"]["public_id"], holder_id.as_str());
    let (status, reply) = sock.execute(None, json!({ "control": "shutdown" })).await;
    assert_eq!(status, 409, "anonymous: {reply}");

    let (status, reply) =
        sock.send("POST", "/v1/daemon/shutdown", Some(&other), json!({ "force": true })).await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["ok"]["reply"], "shutting_down");
    daemon.exited().await;
    assert!(!sock.0.exists());
}

/// The replies of `ws` by id until the daemon closes it.
async fn replies_until_closed(ws: &mut UnixWs) -> Vec<Value> {
    let mut replies = Vec::new();
    loop {
        match tokio::time::timeout(WAIT, ws.next()).await.expect("ws closes in time") {
            Some(Ok(Message::Text(text))) => {
                let value: Value = serde_json::from_str(text.as_str()).unwrap();
                if !value["id"].is_null() {
                    replies.push(value);
                }
            },
            Some(Ok(Message::Close(_)) | Err(_)) | None => return replies,
            Some(Ok(_)) => {},
        }
    }
}

/// Make saves of `graph` fail: its temporary file path is a directory.
fn block_saves(
    store: &Path,
    graph: &str,
) -> PathBuf {
    let blocker = store.join(format!(".{graph}.ctx.tmp.{}", std::process::id()));
    std::fs::create_dir(&blocker).unwrap();
    blocker
}

fn input_count(
    store: &Path,
    graph: &str,
) -> u64 {
    let reply = local_execute(&one_shot_session(store), json!({ "command": "info", "graph": graph }));
    ok(&reply, "graph")["input_count"].as_u64().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_finishes_queued_websocket_writes_before_saving() {
    let daemon = TestDaemon::start_with(|config| {
        config.save = SaveArg::Manual;
        config.keepalive = Duration::from_secs(600);
    })
    .await;
    let sock = daemon.sock.clone();
    let store = daemon.store.clone();
    let (status, reply) = sock.execute(None, create("g", "abcabc")).await;
    assert_eq!(status, 200, "{reply}");
    let mut ws = sock.ws(None, "").await;
    let send = |id: u64, text: &str| {
        let mut request = read("g", text);
        request["id"] = id.into();
        Message::Text(request.to_string().into())
    };
    ws.send(send(1, &corpus(6000))).await.unwrap();
    sock.status_until(WAIT, |s| graph(s, "g").is_some_and(|g| !g["running"].is_null())).await;
    ws.send(send(2, "the queued write")).await.unwrap();
    sock.status_until(WAIT, |s| graph(s, "g").is_some_and(|g| g["queue"].as_array().unwrap().len() == 1))
        .await;

    let (status, reply) = sock.send("POST", "/v1/daemon/shutdown", None, json!({})).await;
    assert_eq!((status, &reply["ok"]["reply"]), (200, &json!("shutting_down")), "{reply}");
    // Admissions stopped: a request sent now is refused.
    ws.send(send(3, "too late")).await.unwrap();
    let replies = replies_until_closed(&mut ws).await;
    let _dir = daemon.exited().await;

    let reply = |id: u64| replies.iter().find(|r| r["id"] == id).unwrap_or_else(|| panic!("no reply {id}: {replies:?}"));
    assert!(reply(1)["ok"].is_object(), "{}", reply(1));
    assert!(reply(2)["ok"].is_object(), "the queued write ran: {}", reply(2));
    assert_eq!(error_kind(reply(3)), "daemon_unavailable", "{}", reply(3));
    assert_eq!(input_count(&store, "g"), 3, "both reads were saved");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_save_keeps_the_daemon_and_its_graphs() {
    let daemon = TestDaemon::start_with(|config| {
        config.save = SaveArg::Manual;
    })
    .await;
    let sock = daemon.sock.clone();
    let store = daemon.store.clone();
    sock.execute(None, create("g", "abcabc")).await;
    let (status, reply) = sock.execute(None, read("g", "unsaved text")).await;
    assert_eq!(status, 200, "{reply}");
    let blocker = block_saves(&store, "g");

    let (status, reply) = sock.send("POST", "/v1/daemon/shutdown", None, json!({})).await;
    assert_eq!(status, 200, "{reply}");
    let status = sock.status_until(WAIT, |s| s["exit_error"].is_object()).await;
    let message = status["exit_error"]["message"].as_str().unwrap();
    assert!(message.contains("g: "), "{status:#}");
    assert_eq!(graph(&status, "g").unwrap()["loaded"], true, "{status:#}");
    assert!(sock.0.exists());
    // Requests are admitted again (between the retries).
    let start = Instant::now();
    loop {
        let (code, reply) = sock.execute(None, json!({ "command": "info", "graph": "g" })).await;
        if code == 200 {
            assert_eq!(ok(&reply, "graph")["dirty"], true, "{reply}");
            break;
        }
        assert_eq!(error_kind(&reply), "daemon_unavailable", "{reply}");
        assert!(start.elapsed() < WAIT, "{reply}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Once saving works, the retried exit saves and exits.
    std::fs::remove_dir(&blocker).unwrap();
    let _dir = daemon.exited().await;
    assert!(!sock.0.exists());
    assert_eq!(input_count(&store, "g"), 2, "the read was saved");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forced_shutdown_exits_naming_unsaved_graphs() {
    let mut daemon = TestDaemon::start_with(|config| {
        config.save = SaveArg::Manual;
    })
    .await;
    let sock = daemon.sock.clone();
    let store = daemon.store.clone();
    sock.execute(None, create("g", "abcabc")).await;
    sock.execute(None, read("g", "unsaved text")).await;
    let blocker = block_saves(&store, "g");

    let (status, reply) = sock.send("POST", "/v1/daemon/shutdown", None, json!({ "force": true })).await;
    assert_eq!(status, 200, "{reply}");
    let result = tokio::time::timeout(WAIT, &mut daemon.task).await.expect("daemon exits").unwrap();
    match result {
        Err(Error::Shutdown(error)) => assert!(error.message.contains("g: "), "{error:?}"),
        other => panic!("expected a shutdown error, got {other:?}"),
    }
    assert!(!sock.0.exists());
    std::fs::remove_dir(&blocker).unwrap();
    // A process spawned by a parallel test inherits every open lock file
    // until its exec, so the release can lag behind the exit.
    let start = Instant::now();
    loop {
        match GraphStore::new(&store).open("g", OpenMode::Exclusive) {
            Ok(_) => break,
            Err(error) => assert!(start.elapsed() < WAIT, "the graph lock is released: {error:?}"),
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(input_count(&store, "g"), 1, "the read was not saved");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn periodic_saves_let_graphs_unload_and_the_daemon_exit() {
    let daemon = TestDaemon::start_with(|config| {
        config.save = SaveArg::Interval(Duration::from_millis(20));
        config.timing.lease_idle = Duration::from_millis(200);
        config.timing.graph_idle = Duration::from_millis(200);
        config.idle_exit = Duration::from_millis(300);
    })
    .await;
    let sock = daemon.sock.clone();
    let store = daemon.store.clone();
    sock.execute(None, create("g", "abcabc")).await;
    let (status, reply) = sock.execute(None, read("g", "periodically saved")).await;
    assert_eq!(status, 200, "{reply}");
    let _dir = daemon.exited().await;
    assert!(!sock.0.exists());
    assert_eq!(input_count(&store, "g"), 2);
}

// ── tenants and events ──────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_websocket_follows_the_idle_rule() {
    let daemon = TestDaemon::start_with(|config| {
        config.keepalive = Duration::from_millis(100);
        config.timing.lease_idle = Duration::from_millis(800);
    })
    .await;
    let sock = daemon.sock.clone();
    let (silent, silent_id) = sock.hello("silent").await;
    let (live, live_id) = sock.hello("live").await;
    // Never read: it answers no ping.
    let silent_ws = sock.ws(Some(&silent), "").await;
    let mut live_ws = sock.ws(Some(&live), "").await;
    let reader = tokio::spawn(async move { while let Some(Ok(_)) = live_ws.next().await {} });
    let open = |status: &Value, id: &str| tenant(status, id).is_some_and(|t| t["channel_open"] == true);
    sock.status_until(WAIT, |s| open(s, &silent_id) && open(s, &live_id)).await;

    sock.status_until(WAIT, |s| tenant(s, &silent_id).is_some_and(|t| t["channel_open"] == false))
        .await;
    let status = sock.status_until(WAIT, |s| tenant(s, &silent_id).is_none()).await;
    assert!(open(&status, &live_id), "the answering channel stays: {status:#}");
    let (code, reply) = sock.execute(Some(&silent), json!({ "command": "list" })).await;
    assert_eq!((code, error_kind(&reply)), (404, "unknown_tenant"), "{reply}");

    drop(silent_ws);
    reader.abort();
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn graph_busy_reaches_tenants_leasing_the_graph() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    sock.execute(None, create("g", "abcabc")).await;
    let (watcher, _) = sock.hello("watcher").await;
    let (writer, writer_id) = sock.hello("writer").await;
    let mut ws = sock.ws(Some(&watcher), "").await;
    let lease = sock.lease(&watcher, "g", "shared").await;
    assert_eq!(lease["ok"]["pinned"], true);
    assert_eq!(lease["ok"]["capped"], false, "the channel is open: {lease}");

    let (status, reply) = sock.execute(Some(&writer), read("g", "the busy text")).await;
    assert_eq!(status, 200, "{reply}");
    let busy = ws_until(&mut ws, |e| e["event"] == "graph_busy").await;
    assert_eq!(busy["graph"], "g");
    assert_eq!(busy["holder"]["public_id"], writer_id.as_str(), "{busy}");
    assert_eq!(busy["holder"]["tenant"], "writer");
    let changed = ws_until(&mut ws, |e| e["event"] == "graph_changed").await;
    assert_eq!(changed["graph"], "g");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_wait_events_and_the_write_limit() {
    let daemon = TestDaemon::start_with(|config| {
        // The test reads its channel only at the end.
        config.keepalive = Duration::from_secs(600);
    })
    .await;
    let sock = daemon.sock.clone();
    sock.execute(None, create("g", "the quick brown fox")).await;
    let (blocker, blocker_id) = sock.hello("blocker").await;
    let (queuer, queuer_id) = sock.hello("queuer").await;
    let mut ws = sock.ws(Some(&queuer), "").await;

    let long = {
        let sock = sock.clone();
        tokio::spawn(async move { sock.execute(Some(&blocker), read("g", &corpus(6000))).await })
    };
    let running = |s: &Value| {
        graph(s, "g").is_some_and(|g| g["running"]["public_id"] == blocker_id.as_str())
    };
    sock.status_until(WAIT, running).await;
    let queued: Vec<_> = (0..4)
        .map(|i| {
            let (sock, secret) = (sock.clone(), queuer.clone());
            tokio::spawn(async move { sock.execute(Some(&secret), read("g", &format!("queued {i}"))).await })
        })
        .collect();
    let mine = |s: &Value| {
        graph(s, "g").map_or(0, |g| {
            g["queue"].as_array().unwrap().iter().filter(|e| e["waiter"]["public_id"] == queuer_id.as_str()).count()
        })
    };
    sock.status_until(WAIT, |s| mine(s) == 4).await;

    // The fifth queued write of one tenant gets `Busy`.
    let (code, reply) = sock.execute(Some(&queuer), read("g", "fifth")).await;
    assert_eq!((code, error_kind(&reply)), (409, "locked"), "{reply}");
    assert!(
        reply["error"]["message"].as_str().unwrap().contains("too many queued requests of this client on 'g'"),
        "{reply}"
    );

    // `status` lists tenants, leases, loaded graphs and queues with estimates.
    let status = sock
        .status_until(WAIT, |s| graph(s, "g").is_some_and(|g| g["queue"][0]["eta_ms"].is_u64()))
        .await;
    assert!(tenant(&status, &blocker_id).is_some() && tenant(&status, &queuer_id).is_some(), "{status:#}");
    let g = graph(&status, "g").unwrap();
    assert_eq!(g["loaded"], true);
    assert!(g["leases"].as_array().unwrap().iter().any(|l| l["public_id"] == blocker_id.as_str()), "{g:#}");
    let queue = g["queue"].as_array().unwrap();
    assert_eq!(queue.len(), 4, "{g:#}");
    assert!(queue.iter().all(|e| e["reason"] == "writer_queue"), "{g:#}");
    assert!(!long.is_finished(), "the read ended before the checks");

    // The waiting tenant's channel got `wait` events, then `wait_end`.
    let wait = ws_until(&mut ws, |e| e["event"] == "wait").await;
    assert_eq!(wait["reason"], "writer_queue", "{wait}");
    assert_eq!(wait["holder"]["public_id"], blocker_id.as_str(), "{wait}");
    let (code, reply) = long.await.unwrap();
    assert_eq!(code, 200, "{reply}");
    for request in queued {
        let (code, reply) = request.await.unwrap();
        assert_eq!(code, 200, "{reply}");
    }
    ws_until(&mut ws, |e| e["event"] == "wait_end").await;
    daemon.stop().await;
}

// ── security ────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn other_uids_and_open_socket_dirs_are_refused() {
    let daemon = TestDaemon::start_with(|config| {
        config.forge_peer_uid = Some(uid() + 1);
    })
    .await;
    let refused = daemon.sock.try_send("GET", "/v1/health", None, String::new()).await;
    assert!(refused.is_err(), "{refused:?}");
    daemon.stop().await;

    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    std::fs::create_dir(&store).unwrap();
    // The socket directory is `context-engine-<uid>` (the store is not
    // private), and others may write to it.
    chmod(&store, 0o777);
    let base = dir.path().join("tmp");
    let outside = base.join(format!("context-engine-{}", uid()));
    std::fs::create_dir_all(&outside).unwrap();
    chmod(&outside, 0o777);
    let mut config = DaemonConfig::new(&store);
    config.fallback_dir = Some(base.clone());
    match Daemon::bind(config).await {
        Err(Error::Config(message)) => assert!(message.contains("writable by other users"), "{message}"),
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("a socket directory writable by others must be refused"),
    }
    assert!(!store.join(".daemon.sock").exists());
    assert_eq!(files(&outside), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_inputs_and_graph_paths_are_refused() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    sock.execute(None, create("g", "abcabc")).await;
    let file = daemon.dir.path().join("notes.txt");
    std::fs::write(&file, "secret notes").unwrap();
    let (code, reply) = sock
        .execute(None, json!({ "command": "read", "graph": "g",
            "inputs": [{ "kind": "file", "path": file.display().to_string() }] }))
        .await;
    assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "{reply}");

    let in_store = daemon.store.join("g.ctx").display().to_string();
    let elsewhere = daemon.dir.path().join("x.ctx").display().to_string();
    for graph in [in_store.as_str(), elsewhere.as_str(), "x.ctx"] {
        let (code, reply) = sock.execute(None, json!({ "command": "info", "graph": graph })).await;
        assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "{graph}: {reply}");
        let (code, reply) = sock.execute(None, create(graph, "abc")).await;
        assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "{graph}: {reply}");
    }
    assert!(!daemon.dir.path().join("x.ctx").exists());
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tenant_secrets_count_only_in_the_authorization_header() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    sock.execute(None, create("g", "abcabc")).await;
    let (secret, public_id) = sock.hello("t").await;
    sock.lease(&secret, "g", "shared").await;

    // In a query string it is not looked at: the WebSocket is anonymous.
    let mut ws = sock.ws(None, &format!("?secret={secret}")).await;
    ws.send(Message::Text(json!({ "id": 1, "control": "lease", "graph": "g", "mode": "exclusive" }).to_string().into()))
        .await
        .unwrap();
    let reply = ws_until(&mut ws, |m| m["id"] == 1).await;
    assert_eq!(error_kind(&reply), "invalid_input", "{reply}");
    assert!(reply["error"]["message"].as_str().unwrap().contains("registered tenant"), "{reply}");

    // In a body it is no credential either: anonymous, or refused.
    let (code, reply) = sock.execute(None, json!({ "control": "lease", "graph": "g", "mode": "exclusive" })).await;
    assert_eq!((code, error_kind(&reply)), (400, "invalid_input"), "{reply}");
    let (code, reply) = sock
        .execute(None, json!({ "control": "lease", "graph": "g", "mode": "exclusive", "tenant_secret": secret }))
        .await;
    assert_eq!((code, error_kind(&reply)), (400, "invalid_input"), "{reply}");

    let status = sock.status().await;
    let leases = &graph(&status, "g").unwrap()["leases"];
    assert_eq!(leases.as_array().unwrap().len(), 1, "{leases}");
    assert_eq!(leases[0]["public_id"], public_id.as_str());
    assert_eq!(leases[0]["mode"], "shared");
    assert!(!status.to_string().contains(&secret), "status never shows a secret");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tenants_cannot_release_or_close_for_others() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    sock.execute(None, create("g", "abcabc")).await;
    let (owner, owner_id) = sock.hello("owner").await;
    let (other, _) = sock.hello("other").await;
    sock.lease(&owner, "g", "exclusive").await;

    // A public id is no credential, and a control names no tenant.
    let (code, reply) =
        sock.send("DELETE", "/v1/leases/g", Some(&owner_id), Value::Null).await;
    assert_eq!((code, error_kind(&reply)), (404, "unknown_tenant"), "{reply}");
    let (code, reply) =
        sock.send("DELETE", "/v1/leases/g", Some(&other), json!({ "public_id": owner_id })).await;
    assert_eq!((code, error_kind(&reply)), (400, "invalid_input"), "{reply}");
    // Releasing only ever releases the caller's own lease.
    let (code, reply) = sock.send("DELETE", "/v1/leases/g", Some(&other), Value::Null).await;
    assert_eq!(code, 200, "{reply}");
    let (code, reply) = sock.send("POST", "/v1/graphs/g/close", Some(&other), json!({})).await;
    assert_eq!((code, error_kind(&reply)), (409, "locked"), "{reply}");
    assert_eq!(reply["error"]["holder"]["public_id"], owner_id.as_str(), "{reply}");

    let status = sock.status().await;
    let g = graph(&status, "g").unwrap();
    assert_eq!(g["loaded"], true);
    assert_eq!(g["leases"][0]["public_id"], owner_id.as_str(), "{g:#}");
    assert_eq!(g["leases"][0]["mode"], "exclusive");
    // The owner can.
    let (code, reply) = sock.send("POST", "/v1/graphs/g/close", Some(&owner), Value::Null).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(reply["ok"]["reply"], "closed");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_log_has_no_input_text_or_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let mut child = spawn_daemon(&store, &[]);
    let sock = Sock(store.join(".daemon.sock"));
    sock.ready().await;
    let (secret, public_id) = sock.hello("logged").await;
    let (code, reply) = sock
        .execute(Some(&secret), json!({ "command": "read", "graph": "g", "create": true,
            "inputs": [{ "kind": "text", "text": "zebra input text" }] }))
        .await;
    assert_eq!(code, 200, "{reply}");
    let (code, reply) = sock
        .execute(Some(&secret), json!({ "command": "search", "graph": "g", "query": "zebra input" }))
        .await;
    assert_eq!(code, 200, "{reply}");
    drop(sock.ws(None, "?secret=query-credential").await);
    let (code, reply) = sock.send("POST", "/v1/daemon/shutdown", Some(&secret), json!({ "force": true })).await;
    assert_eq!(code, 200, "{reply}");
    assert!(wait_exit(&mut child).success());

    let log = std::fs::read_to_string(store.join(".daemon.log")).unwrap();
    assert!(log.contains("bytes=16"), "reads are logged by size: {log}");
    assert!(log.contains(&public_id), "{log}");
    for leaked in ["zebra", secret.as_str(), "query-credential", "Bearer", "authorization"] {
        assert!(!log.contains(leaked), "the log contains {leaked:?}: {log}");
    }
}

// ── the TCP server ──────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_server_holds_graph_locks_and_writes_no_discovery_files() {
    let server = TestServer::start().await;
    let (status, _) = server.execute(json!({ "command": "new", "graph": "g" })).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!server.store().join("g.ctx.server.json").exists());

    // a one-shot client (the CLI) cannot write the served graph
    let cli = one_shot_session(&server.store());
    let reply = local_execute(&cli, read("g", "abc"));
    assert_eq!(error_kind(&reply), "locked");

    // closing releases the lock, the next use takes it again
    let (status, _) = server.execute(json!({ "command": "close", "graph": "g" })).await;
    assert_eq!(status, StatusCode::OK);
    let store = GraphStore::new(server.store());
    drop(store.open("g", OpenMode::Exclusive).expect("released by close"));
    let (status, _) = server.post_text("/v1/graphs/g/read", "abcab").await;
    assert_eq!(status, StatusCode::OK);
    assert!(store.open("g", OpenMode::Exclusive).is_err());

    // a graph held by another process: 409
    let held = store.create("held", false).unwrap();
    let (status, locked) = server.post_text("/v1/graphs/held/read", "abc").await;
    assert_eq!((status, error_kind(&locked)), (StatusCode::CONFLICT, "locked"));
    drop(held);

    // the daemon-wide controls need the store socket
    let (status, reply) = server.execute(json!({ "control": "shutdown" })).await;
    assert_eq!((status, error_kind(&reply)), (StatusCode::FORBIDDEN, "forbidden"), "{reply}");

    // shutdown keeps the graphs and releases the locks
    let dir = server.stop().await;
    let store_dir = dir.path().join("store");
    assert!(store_dir.join("g.ctx").is_file());
    assert!(files(&store_dir).iter().all(|name| !name.ends_with(".server.json")));
    store.open("g", OpenMode::Exclusive).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preload_opens_graphs() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let cli = one_shot_session(&store_dir);
    let created = local_execute(&cli, create("p", "abcabc"));
    assert!(created.get("ok").is_some());
    // The daemon refuses a store directory that others can write to.
    std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

    let mut config = ServerConfig::new(&store_dir);
    config.addr = "127.0.0.1:0".parse().unwrap();
    config.token = Some(TOKEN.into());
    config.preload = vec!["missing".into()];
    match Serving::bind(config.clone()).await {
        Err(Error::Preload { graph, error }) => {
            assert_eq!(graph, "missing");
            assert_eq!(error.kind, ErrorKind::NotFound);
        },
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("preload of a missing graph must fail"),
    }

    config.preload = vec!["p".into()];
    let server = TestServer::start_in(dir, config).await;
    let (_, health) = server.get("/v1/health").await;
    assert_eq!(health["graphs_open"], json!(["p"]));
    let reply = local_execute(&cli, read("p", "x"));
    assert_eq!(error_kind(&reply), "locked");
    server.stop().await;
}

// ── public listeners and per-client tokens (D3b) ─────────────────────

/// Open a public listener through the socket; its address.
async fn listen(sock: &Sock) -> String {
    let (code, reply) = sock.send("POST", "/v1/daemon/listen", None, json!({ "addr": "127.0.0.1:0" })).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(reply["ok"]["reply"], "listening", "{reply}");
    reply["ok"]["addr"].as_str().unwrap().into()
}

/// Issue a token through the socket; its value.
async fn issue(
    sock: &Sock,
    name: &str,
    permissions: &[&str],
) -> String {
    let (code, reply) =
        sock.send("POST", "/v1/daemon/tokens", None, json!({ "name": name, "permissions": permissions })).await;
    assert_eq!(code, 200, "{reply}");
    reply["ok"]["token"].as_str().unwrap().into()
}

/// A request to a public listener with `credential` (a token or a tenant
/// secret).
async fn tcp(
    method: reqwest::Method,
    url: &str,
    credential: Option<&str>,
    body: Value,
) -> (u16, Value) {
    let mut request = reqwest::Client::new().request(method, url);
    if let Some(credential) = credential {
        request = request.bearer_auth(credential);
    }
    if !body.is_null() {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

async fn post(
    addr: &str,
    path: &str,
    credential: Option<&str>,
    body: Value,
) -> (u16, Value) {
    tcp(reqwest::Method::POST, &format!("http://{addr}{path}"), credential, body).await
}

async fn get(
    addr: &str,
    path: &str,
    credential: Option<&str>,
) -> (u16, Value) {
    tcp(reqwest::Method::GET, &format!("http://{addr}{path}"), credential, Value::Null).await
}

/// Register a tenant on a public listener: (secret, public id).
async fn hello_tcp(
    addr: &str,
    token: &str,
    name: &str,
    kind: &str,
) -> (String, String) {
    let (code, reply) =
        post(addr, "/v1/hello", Some(token), json!({ "name": name, "kind": kind, "pid": 1, "protocol": 1 })).await;
    assert_eq!(code, 200, "{reply}");
    (reply["ok"]["tenant_secret"].as_str().unwrap().into(), reply["ok"]["public_id"].as_str().unwrap().into())
}

fn holders(
    status: &Value,
    name: &str,
) -> Vec<String> {
    graph(status, name)
        .map(|g| g["leases"].as_array().unwrap().iter().map(|l| l["public_id"].as_str().unwrap().into()).collect())
        .unwrap_or_default()
}

/// A `context-http` process serving: the first line it printed.
struct ServeProcess {
    child: Child,
    url: String,
    addr: String,
    pid: u32,
    token: Option<String>,
}

impl ServeProcess {
    fn start(
        store: &Path,
        args: &[&str],
    ) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_context-http"))
            .arg("--store")
            .arg(store)
            .args(["--http", "127.0.0.1:0"])
            .args(args)
            .env_remove("CONTEXT_TOKEN")
            .env_remove("CONTEXT_STORE")
            .env_remove("XDG_RUNTIME_DIR")
            .env("RUST_LOG", "warn")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("serve process starts");
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let listening: Value =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("no listening line ({e}): {line:?}"));
        let url = listening["listening"].as_str().unwrap().to_string();
        Self {
            child,
            addr: url.trim_start_matches("http://").to_string(),
            url,
            pid: listening["pid"].as_u64().unwrap() as u32,
            token: listening["token"].as_str().map(String::from),
        }
    }

    /// Ctrl-C.
    fn interrupt(&mut self) -> ExitStatus {
        // SAFETY: sends a signal to our own child process.
        unsafe { libc::kill(self.child.id() as i32, libc::SIGINT) };
        wait_exit(&mut self.child)
    }
}

impl Drop for ServeProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_attaches_to_a_running_daemon_without_a_second_process() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let mut daemon = spawn_daemon(&store, &[]);
    let sock = Sock(store.join(".daemon.sock"));
    sock.ready().await;

    let mut serve = ServeProcess::start(&store, &["--token", "attach-token", "--save", "manual"]);
    // The listener is the running daemon's: its pid answers, and nobody
    // else holds the store.
    assert_eq!(serve.pid, daemon.id());
    assert_eq!(serve.token, None, "a given token is not printed");
    let (code, health) = get(&serve.addr, "/v1/health", None).await;
    assert_eq!((code, health["pid"].as_u64()), (200, Some(daemon.id() as u64)), "{health}");
    let lock = std::fs::File::open(store.join(".daemon.lock")).unwrap();
    assert!(lock.try_lock_exclusive().is_err(), "the daemon still holds the lock");
    assert_eq!(files(&store), [".daemon.lock", ".daemon.log", ".daemon.sock"]);

    // The token `default` works; requests without it do not.
    assert_eq!(get(&serve.addr, "/v1/graphs", Some("attach-token")).await.0, 200);
    assert_eq!(get(&serve.addr, "/v1/graphs", None).await.0, 401);
    assert_eq!(get(&serve.addr, "/v1/graphs", Some("other")).await.0, 401);
    let status = sock.status().await;
    assert_eq!(status["listeners"][0]["addr"], serve.addr.as_str(), "{status:#}");
    assert_eq!(status["tokens"][0]["name"], "default", "{status:#}");
    assert_eq!(status["settings"]["save"], "manual", "--save reached the running daemon: {status:#}");

    // Ctrl-C closes the listener and the token, and leaves the daemon.
    assert!(serve.interrupt().success());
    let status = sock.status().await;
    assert_eq!((status["listeners"].as_array().unwrap().len(), status["tokens"].as_array().unwrap().len()), (0, 0));
    assert!(reqwest::Client::new().get(format!("{}/v1/health", serve.url)).send().await.is_err());
    assert!(daemon.try_wait().unwrap().is_none(), "the daemon keeps running");
    let (code, reply) = sock.send("POST", "/v1/daemon/shutdown", None, json!({ "force": true })).await;
    assert_eq!(code, 200, "{reply}");
    assert!(wait_exit(&mut daemon).success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_generates_a_token_and_refuses_requests_without_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let mut serve = ServeProcess::start(&store, &[]);
    let token = serve.token.clone().expect("the generated token is printed");
    assert!(token.len() >= 32, "{token}");
    assert_eq!(get(&serve.addr, "/v1/graphs", None).await.0, 401);
    assert_eq!(get(&serve.addr, "/v1/graphs", Some("guess")).await.0, 401);
    assert_eq!(get(&serve.addr, "/v1/graphs", Some(&token)).await.0, 200);
    // `serve` is the store's daemon: its socket shows the token's name,
    // not its value.
    let sock = Sock(store.join(".daemon.sock"));
    let (code, tokens) = sock.send("GET", "/v1/daemon/tokens", None, Value::Null).await;
    assert_eq!(code, 200, "{tokens}");
    assert_eq!(tokens["ok"]["tokens"][0]["name"], "default");
    assert!(!tokens.to_string().contains(&token), "{tokens}");
    assert!(!sock.status().await.to_string().contains(&token));
    assert!(serve.interrupt().success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_tokens_cannot_use_admin_controls() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let addr = listen(&daemon.sock).await;
    let token = issue(&daemon.sock, "all", &["query", "write", "delete"]).await;
    let forbidden = |(code, reply): (u16, Value)| {
        assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "{reply}");
    };
    for (path, body) in [
        ("/v1/daemon/shutdown", json!({ "force": true })),
        ("/v1/daemon/configure", json!({ "save": "manual" })),
        ("/v1/daemon/listen", json!({ "addr": "127.0.0.1:0" })),
        ("/v1/daemon/unlisten", json!({ "addr": addr })),
        ("/v1/daemon/tokens", json!({ "name": "mine", "permissions": ["query"] })),
    ] {
        forbidden(post(&addr, path, Some(&token), body).await);
    }
    forbidden(get(&addr, "/v1/daemon/tokens", Some(&token)).await);
    forbidden(tcp(reqwest::Method::DELETE, &format!("http://{addr}/v1/daemon/tokens/all"), Some(&token), Value::Null).await);
    for control in [json!({ "control": "shutdown" }), json!({ "control": "token_list" })] {
        forbidden(post(&addr, "/v1/execute", Some(&token), control).await);
    }
    let mut ws = Ws::connect_with(&format!("ws://{addr}/v1/ws"), Some(&token)).await;
    ws.send(json!({ "id": 1, "control": "configure", "idle_exit_ms": 1 })).await;
    let (_, reply) = ws.until_id(1).await;
    assert_eq!(error_kind(&reply), "forbidden", "{reply}");

    // Nothing changed, and the socket can.
    let status = daemon.sock.status().await;
    assert_eq!(status["listeners"].as_array().unwrap().len(), 1, "{status:#}");
    assert_eq!(status["tokens"].as_array().unwrap().len(), 1, "{status:#}");
    assert_eq!(status["settings"]["save"], "on_read");
    let (code, reply) = daemon.sock.send("POST", "/v1/daemon/configure", None, json!({ "save": "manual" })).await;
    assert_eq!((code, reply["ok"]["settings"]["save"].as_str()), (200, Some("manual")), "{reply}");
    // The token does what graph clients need.
    assert_eq!(post(&addr, "/v1/hello", Some(&token), json!({ "name": "c", "kind": "cli", "pid": 1, "protocol": 1 })).await.0, 200);
    assert_eq!(get(&addr, "/v1/status", Some(&token)).await.0, 200);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_tokens_cannot_use_trace_log_commands() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let addr = listen(&daemon.sock).await;
    let token = issue(&daemon.sock, "all", &["query", "write", "delete"]).await;
    let victim = daemon.dir.path().join("victim.log");
    std::fs::write(&victim, "keep").unwrap();
    for request in [
        json!({ "command": "get_log", "graph": "g", "filename": victim.to_str().unwrap() }),
        json!({ "command": "get_log", "graph": "g", "filename": "a.log" }),
        json!({ "command": "delete_log", "graph": "g", "filename": victim.to_str().unwrap() }),
        json!({ "command": "delete_log", "graph": "g", "filename": "a.log" }),
    ] {
        let (code, reply) = post(&addr, "/v1/execute", Some(&token), request).await;
        assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "{reply}");
    }
    assert!(victim.exists());
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn per_client_tokens_work_independently_and_revocation_ends_tenants() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    let addr = listen(&sock).await;
    let alpha = issue(&sock, "alpha", &["query", "write", "delete"]).await;
    let beta = issue(&sock, "beta", &["query"]).await;
    let gamma = issue(&sock, "gamma", &["query", "write"]).await;
    assert_ne!(alpha, beta);
    let (code, reply) =
        sock.send("POST", "/v1/daemon/tokens", None, json!({ "name": "alpha", "permissions": ["query"] })).await;
    assert_eq!((code, error_kind(&reply)), (409, "already_exists"), "{reply}");

    // Permissions: query, write and delete are separate.
    let exec = |credential: &str, request: Value| {
        let (addr, credential) = (addr.clone(), credential.to_string());
        async move {
            // A process spawned by a parallel test holds inherited graph
            // locks until its exec; `locked` is then transient.
            let start = Instant::now();
            loop {
                let (code, reply) = post(&addr, "/v1/execute", Some(&credential), request.clone()).await;
                if reply["error"]["kind"] != "locked" || start.elapsed() > WAIT {
                    return (code, reply);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    let (code, reply) = exec(&alpha, create("g", "abcabc")).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(exec(&beta, json!({ "command": "search", "graph": "g", "query": "abc" })).await.0, 200);
    for request in [read("g", "x"), create("h", "x"), json!({ "command": "close", "graph": "g" })] {
        let (code, reply) = exec(&beta, request).await;
        assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "a token without write: {reply}");
    }
    assert_eq!(exec(&gamma, read("g", "bcabx")).await.0, 200);
    for request in
        [json!({ "command": "delete", "graph": "g" }), json!({ "command": "new", "graph": "g", "overwrite": true })]
    {
        let (code, reply) = exec(&gamma, request).await;
        assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "a token without delete: {reply}");
    }
    assert_eq!(exec(&gamma, json!({ "command": "search", "graph": "g", "query": "abc" })).await.0, 200);
    for (request, expected) in [
        (json!({ "command": "new", "graph": "g", "overwrite": true }), 200),
        (create("g", "abcabc"), 409),
        (json!({ "command": "delete", "graph": "g" }), 200),
        (create("g", "abcabc"), 200),
    ] {
        let (code, reply) = exec(&alpha, request.clone()).await;
        assert_eq!(code, expected, "{request}: {reply}");
    }

    // Tenants of two tokens lease the same graph and work independently.
    let (alpha_secret, alpha_id) = hello_tcp(&addr, &alpha, "alpha-client", "cli").await;
    let (beta_secret, beta_id) = hello_tcp(&addr, &beta, "beta-client", "cli").await;
    for secret in [&alpha_secret, &beta_secret] {
        let (code, reply) = post(&addr, "/v1/leases", Some(secret), json!({ "graph": "g", "mode": "shared" })).await;
        assert_eq!(code, 200, "{reply}");
    }
    // Their secrets carry their token's permissions.
    let (code, reply) = exec(&beta_secret, read("g", "x")).await;
    assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "{reply}");
    assert_eq!(exec(&alpha_secret, read("g", "bcabx")).await.0, 200);
    let mut channel = Ws::connect_with(&format!("ws://{addr}/v1/ws"), Some(&alpha_secret)).await;
    let status = sock.status().await;
    let mut both = holders(&status, "g");
    both.sort();
    let mut expected = vec![alpha_id.clone(), beta_id.clone()];
    expected.sort();
    assert_eq!(both, expected, "{status:#}");

    // `status` and `token list` show names, never values.
    let (code, tokens) = sock.send("GET", "/v1/daemon/tokens", None, Value::Null).await;
    assert_eq!(code, 200, "{tokens}");
    let names: Vec<&str> =
        tokens["ok"]["tokens"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["alpha", "beta", "gamma"]);
    let shown = format!("{tokens}{status}");
    for value in [&alpha, &beta, &gamma, &alpha_secret, &beta_secret] {
        assert!(!shown.contains(value.as_str()), "a credential is shown: {shown}");
    }
    // A client sees neither tokens nor listeners.
    let (code, own) = get(&addr, "/v1/status", Some(&beta_secret)).await;
    assert_eq!(code, 200, "{own}");
    assert_eq!(own["ok"]["status"]["tokens"], json!([]));
    assert_eq!(own["ok"]["status"]["listeners"], json!([]));
    assert!(holders(&own["ok"]["status"], "g").contains(&beta_id), "a client sees the graphs it leases: {own}");
    let (code, other) = get(&addr, "/v1/status", Some(&gamma)).await;
    assert_eq!((code, other["ok"]["status"]["graphs"].clone()), (200, json!([])), "and no others: {other}");

    // Revoking alpha ends its tenants and releases their leases ...
    let (code, reply) = sock.send("DELETE", "/v1/daemon/tokens/alpha", None, Value::Null).await;
    assert_eq!((code, reply["ok"]["reply"].as_str()), (200, Some("token_revoked")), "{reply}");
    let status = sock.status().await;
    assert_eq!(holders(&status, "g"), [beta_id.clone()], "{status:#}");
    assert!(tenant(&status, &alpha_id).is_none(), "{status:#}");
    assert_eq!(status["tokens"].as_array().unwrap().len(), 2);
    let closed = tokio::time::timeout(WAIT, async {
        loop {
            match channel.stream.next().await {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                Some(Ok(_)) => {},
            }
        }
    })
    .await;
    assert!(closed.is_ok(), "the WebSocket of a revoked token closes");
    // ... and refuses it from then on, while the others keep working.
    let (code, reply) = exec(&alpha, create("h", "x")).await;
    assert_eq!((code, error_kind(&reply)), (403, "forbidden"), "{reply}");
    assert_eq!(post(&addr, "/v1/hello", Some(&alpha), json!({ "name": "x", "kind": "cli", "pid": 1, "protocol": 1 })).await.0, 403);
    assert_eq!(exec(&alpha_secret, json!({ "command": "list" })).await.0, 401);
    assert_eq!(exec(&beta, json!({ "command": "list" })).await.0, 200);
    assert_eq!(exec(&beta_secret, json!({ "command": "list" })).await.0, 200);
    assert_eq!(exec(&gamma, read("g", "q")).await.0, 200);
    let (code, reply) = sock.send("DELETE", "/v1/daemon/tokens/alpha", None, Value::Null).await;
    assert_eq!((code, error_kind(&reply)), (404, "not_found"), "{reply}");
    daemon.stop().await;
}

/// `curl` with the given arguments: (HTTP status, body).
async fn curl(args: Vec<String>) -> (u16, Value) {
    tokio::task::spawn_blocking(move || {
        let output = Command::new("curl")
            .args(["-s", "-w", "\n%{http_code}"])
            .args(&args)
            .output()
            .expect("curl runs");
        let text = String::from_utf8(output.stdout).unwrap();
        let (body, code) = text.rsplit_once('\n').unwrap();
        (code.parse().unwrap(), serde_json::from_str(body).unwrap_or(Value::String(body.into())))
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn anonymous_requests_take_no_lasting_lease() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    let addr = listen(&sock).await;
    let token = issue(&sock, "anon", &["query", "write"]).await;
    let (code, reply) = sock.execute(None, create("g", "abcabc")).await;
    assert_eq!(code, 200, "{reply}");

    let by_tcp = curl(vec![
        "-H".into(),
        format!("Authorization: Bearer {token}"),
        format!("http://{addr}/v1/graphs/g/search?q=abc"),
    ])
    .await;
    assert_eq!(by_tcp.0, 200, "{:?}", by_tcp.1);
    assert!(by_tcp.1.get("ok").is_some(), "{:?}", by_tcp.1);
    let by_socket = curl(vec![
        "--unix-socket".into(),
        sock.0.display().to_string(),
        "http://localhost/v1/graphs/g/search?q=abc".into(),
    ])
    .await;
    assert_eq!(by_socket.0, 200, "{:?}", by_socket.1);
    assert_eq!(by_socket.1["ok"], by_tcp.1["ok"]);
    // No lease is left behind, nor any tenant.
    let status = sock.status().await;
    assert_eq!(holders(&status, "g"), Vec::<String>::new(), "{status:#}");
    assert_eq!(status["tenants"], json!([]));

    // An anonymous request cannot take an exclusive or pinned lease ...
    for mode in ["exclusive", "shared"] {
        let (code, reply) = post(&addr, "/v1/leases", Some(&token), json!({ "graph": "g", "mode": mode })).await;
        assert!(code >= 400, "an anonymous {mode} lease was granted: {reply}");
        let (code, reply) = sock.send("POST", "/v1/leases", None, json!({ "graph": "g", "mode": mode })).await;
        assert!(code >= 400, "an anonymous {mode} lease was granted: {reply}");
    }
    assert_eq!(holders(&sock.status().await, "g"), Vec::<String>::new());
    // ... but its `close` works.
    let (code, reply) = post(&addr, "/v1/graphs/g/close", Some(&token), json!({})).await;
    assert_eq!((code, reply["ok"]["reply"].as_str()), (200, Some("closed")), "{reply}");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewer_sees_other_tenants_reads_through_the_subprotocol() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    let addr = listen(&sock).await;
    let token = issue(&sock, "viewer", &["query"]).await;
    let (code, reply) = sock.execute(None, create("g", "abcabc")).await;
    assert_eq!(code, 200, "{reply}");

    // A browser registers as a viewer, leases the graph and opens its
    // event channel with the tenant secret in the subprotocol only.
    let (secret, viewer_id) = hello_tcp(&addr, &token, "browser", "viewer").await;
    let (code, reply) = post(&addr, "/v1/leases", Some(&secret), json!({ "graph": "g", "mode": "shared" })).await;
    assert_eq!(code, 200, "{reply}");
    let subprotocol = |credential: &str| {
        let mut request = format!("ws://{addr}/v1/ws").into_client_request().unwrap();
        request
            .headers_mut()
            .insert("sec-websocket-protocol", format!("context.v1, context.bearer.{credential}").parse().unwrap());
        request
    };
    let (stream, response) = tokio_tungstenite::connect_async(subprotocol(&secret)).await.expect("ws connects");
    assert_eq!(response.headers()["sec-websocket-protocol"], "context.v1");
    assert!(!format!("{:?}", response.headers()).contains(&secret), "the credential is not echoed");
    let mut viewer = Ws { stream };
    sock.status_until(WAIT, |status| tenant(status, &viewer_id).is_some_and(|t| t["channel_open"] == true)).await;

    // Another tenant (an MCP server on the socket) reads. Its secret is
    // bound to the socket: a public listener does not know it.
    let (mcp, _) = sock.hello("mcp").await;
    assert_eq!(get(&addr, "/v1/graphs", Some(&mcp)).await.0, 401);
    let (code, reply) = sock.execute(Some(&mcp), read("g", "bcabx")).await;
    assert_eq!(code, 200, "{reply}");
    let changed = tokio::time::timeout(WAIT, async {
        loop {
            let event = viewer.recv().await;
            if event["event"] == "graph_changed" {
                return event;
            }
        }
    })
    .await
    .expect("the viewer receives graph_changed");
    assert_eq!(changed["graph"], "g", "{changed}");

    // A token in the subprotocol authenticates an anonymous WebSocket too.
    let (stream, _) = tokio_tungstenite::connect_async(subprotocol(&token)).await.expect("ws connects");
    let mut anonymous = Ws { stream };
    anonymous.send(json!({ "id": 1, "command": "list" })).await;
    let (_, reply) = anonymous.until_id(1).await;
    assert!(reply.get("ok").is_some(), "{reply}");
    // No credential, or a wrong one, is refused.
    assert!(tokio_tungstenite::connect_async(format!("ws://{addr}/v1/ws")).await.is_err());
    assert!(tokio_tungstenite::connect_async(subprotocol("wrong")).await.is_err());
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_never_exits_when_idle_and_unlisten_restores_the_idle_exit() {
    let daemon = TestDaemon::start_with(|config| {
        config.idle_exit = Duration::from_millis(300);
    })
    .await;
    let sock = daemon.sock.clone();
    let addr = listen(&sock).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(sock.status().await["listeners"][0]["addr"], addr.as_str(), "an idle daemon with a listener stays up");
    let (code, reply) = sock.send("POST", "/v1/daemon/unlisten", None, json!({ "addr": addr })).await;
    assert_eq!((code, reply["ok"]["reply"].as_str()), (200, Some("unlistened")), "{reply}");
    assert!(reqwest::Client::new().get(format!("http://{addr}/v1/health")).send().await.is_err());
    let (code, reply) = sock.send("POST", "/v1/daemon/unlisten", None, json!({ "addr": addr })).await;
    assert_eq!((code, error_kind(&reply)), (404, "not_found"), "{reply}");
    // Without a listener the normal idle exit applies again.
    let dir = daemon.exited().await;
    assert!(!dir.path().join("store/.daemon.sock").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_query_token_is_no_credential_and_is_never_logged() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let mut child = spawn_daemon(&store, &[]);
    let sock = Sock(store.join(".daemon.sock"));
    sock.ready().await;
    let addr = listen(&sock).await;
    let (code, issued) = sock
        .send(
            "POST",
            "/v1/daemon/tokens",
            None,
            json!({ "name": "old", "permissions": ["query"], "token": "query-token-value" }),
        )
        .await;
    assert_eq!(code, 200, "{issued}");

    // A valid token in the query string, and no header: no credential.
    let refused = tokio_tungstenite::connect_async(format!("ws://{addr}/v1/ws?token=query-token-value")).await;
    match refused {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status(), 401);
        },
        other => panic!("the query token must be refused with 401, got {:?}", other.map(|(_, r)| r.status())),
    }
    // The same token in the header still authenticates.
    let mut ws = Ws::connect_with(&format!("ws://{addr}/v1/ws"), Some("query-token-value")).await;
    ws.send(json!({ "id": 1, "command": "list" })).await;
    let (_, reply) = ws.until_id(1).await;
    assert!(reply.get("ok").is_some(), "{reply}");
    let (code, reply) = sock.send("POST", "/v1/daemon/shutdown", None, json!({ "force": true })).await;
    assert_eq!(code, 200, "{reply}");
    assert!(wait_exit(&mut child).success());

    let log = std::fs::read_to_string(store.join(".daemon.log")).unwrap();
    for leaked in ["query-token-value", "Bearer"] {
        assert!(!log.contains(leaked), "the log contains {leaked:?}: {log}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_socket_gets_the_log_tail_in_error_hints() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let mut child = spawn_daemon(&store, &[]);
    let sock = Sock(store.join(".daemon.sock"));
    sock.ready().await;
    let addr = listen(&sock).await;
    let token = issue(&sock, "reader", &["query", "write"]).await;
    std::fs::write(store.join("bad.ctx"), b"this is not a graph file").unwrap();

    let info = json!({ "command": "info", "graph": "bad" });
    let (code, reply) = sock.execute(None, info.clone()).await;
    assert_eq!((code, error_kind(&reply)), (500, "corrupt"), "{reply}");
    let hints = reply["error"]["hints"].to_string();
    assert!(hints.contains("daemon log") && hints.contains("request"), "the socket gets the log tail: {reply}");
    let (code, reply) = post(&addr, "/v1/execute", Some(&token), info).await;
    assert_eq!((code, error_kind(&reply)), (500, "corrupt"), "{reply}");
    assert!(!reply.to_string().contains("daemon log"), "a public client gets no log tail: {reply}");

    let (code, reply) = sock.send("POST", "/v1/daemon/shutdown", None, json!({ "force": true })).await;
    assert_eq!(code, 200, "{reply}");
    assert!(wait_exit(&mut child).success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn configure_save_changes_the_policy_of_the_running_daemon() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    let store = daemon.store.clone();
    let saved = || GraphStore::new(&store).summary("g").map(|s| s.input_count).unwrap_or(0);
    let configure = |body: Value| {
        let sock = sock.clone();
        async move { sock.send("POST", "/v1/daemon/configure", None, body).await }
    };
    let (code, reply) = sock.execute(None, json!({ "command": "new", "graph": "g" })).await;
    assert_eq!(code, 200, "{reply}");
    // on-read (the default) saves every read.
    assert_eq!(sock.execute(None, read("g", "abcabc")).await.0, 200);
    assert_eq!(saved(), 1);

    let (code, reply) = configure(json!({ "save": "manual" })).await;
    assert_eq!((code, reply["ok"]["settings"]["save"].as_str()), (200, Some("manual")), "{reply}");
    assert_eq!(sock.execute(None, read("g", "bcabx")).await.0, 200);
    assert_eq!(saved(), 1, "manual does not save a read");

    // The autosave task of the running daemon starts with the policy ...
    let (code, reply) = configure(json!({ "save": "interval", "save_interval_ms": 50 })).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(reply["ok"]["settings"]["save_interval_ms"], 50, "{reply}");
    let start = Instant::now();
    while saved() < 2 {
        assert!(start.elapsed() < WAIT, "no periodic save");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // ... changes its period, and stops with the next policy.
    let (code, reply) = configure(json!({ "save_interval_ms": 40 })).await;
    assert_eq!((code, reply["ok"]["settings"]["save"].as_str()), (200, Some("interval")), "{reply}");
    let (code, reply) = configure(json!({ "save": "manual" })).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(sock.status().await["settings"]["save_interval_ms"], Value::Null);
    assert_eq!(sock.execute(None, read("g", "cabxx")).await.0, 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(saved(), 2, "no autosave under manual");
    let (code, reply) = configure(json!({ "save": "on_read" })).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(sock.execute(None, read("g", "xxabc")).await.0, 200);
    assert_eq!(saved(), 4);

    // An invalid change changes nothing.
    for body in [json!({ "save_interval_ms": 10 }), json!({ "save": "interval", "save_interval_ms": 0 })] {
        let (code, reply) = configure(body).await;
        assert_eq!((code, error_kind(&reply)), (400, "invalid_input"), "{reply}");
    }
    assert_eq!(sock.status().await["settings"]["save"], "on_read");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn end_removes_the_callers_own_tenant_and_needs_a_tenant() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    sock.execute(None, create("g", "abcabc")).await;
    let (leaver, leaver_id) = sock.hello("leaver").await;
    let (_, stayer_id) = sock.hello("stayer").await;
    sock.lease(&leaver, "g", "shared").await;

    let (code, reply) = sock.execute(None, json!({ "control": "end" })).await;
    assert_eq!((code, error_kind(&reply)), (400, "invalid_input"), "{reply}");
    assert!(tenant(&sock.status().await, &leaver_id).is_some());

    let (code, reply) = sock.execute(Some(&leaver), json!({ "control": "end" })).await;
    assert_eq!((code, reply["ok"]["reply"].as_str()), (200, Some("ended")), "{reply}");
    let status = sock.status().await;
    assert!(tenant(&status, &leaver_id).is_none(), "{status:#}");
    assert!(tenant(&status, &stayer_id).is_some(), "{status:#}");
    assert_eq!(graph(&status, "g").unwrap()["leases"], json!([]), "{status:#}");
    let (code, reply) = sock.execute(Some(&leaver), json!({ "control": "end" })).await;
    assert_eq!((code, error_kind(&reply)), (404, "unknown_tenant"), "{reply}");
    daemon.stop().await;
}
