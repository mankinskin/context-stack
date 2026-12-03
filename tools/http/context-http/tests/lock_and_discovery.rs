//! The store daemon (plan `20261201_PLAN_CONTEXT_DAEMON.md` §8, D3): its
//! lock, socket, tenants, controls, events, idle exit and log; and the
//! graph locks of the TCP server, which writes no discovery files.

#![cfg(unix)]

mod common;

use std::{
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
    daemon::socket_path_in,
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
    Server,
    ServerConfig,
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
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("a daemon already runs"), "{stderr}");

    let socket = store.join(".daemon.sock");
    let sock = Sock(socket.clone());
    let health = sock.ready().await;
    assert_eq!(health["pid"], winner.id(), "{health}");
    assert_eq!(health["protocol"], 1);
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    assert!(health["build_id"].as_str().is_some_and(|id| !id.is_empty()), "{health}");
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
    GraphStore::new(&store).open("g", OpenMode::Exclusive).expect("the graph lock is released");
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
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o777)).unwrap();
    match Daemon::bind(DaemonConfig::new(&store)).await {
        Err(Error::Config(message)) => assert!(message.contains("writable by other users"), "{message}"),
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("a socket directory writable by others must be refused"),
    }
    assert!(!store.join(".daemon.sock").exists());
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
    let mut ws = sock.ws(None, &format!("?token={secret}")).await;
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
    drop(sock.ws(None, "?token=query-credential").await);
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

    // controls need the store socket
    let (status, reply) = server.execute(json!({ "control": "status" })).await;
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

    let mut config = ServerConfig::new(&store_dir);
    config.addr = "127.0.0.1:0".parse().unwrap();
    config.preload = vec!["missing".into()];
    match Server::bind(config.clone()).await {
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
