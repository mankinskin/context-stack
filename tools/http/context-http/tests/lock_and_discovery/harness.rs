//! The test harness: clients of a store socket and test daemons.

use super::*;

pub(crate) type UnixWs = WebSocketStream<UnixStream>;

/// HTTP and WebSocket client of a store socket.
#[derive(Clone)]
pub(crate) struct Sock(pub(crate) PathBuf);

impl Sock {
    pub(crate) async fn try_send(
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

    pub(crate) async fn send(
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

    pub(crate) async fn execute(
        &self,
        secret: Option<&str>,
        request: Value,
    ) -> (u16, Value) {
        self.send("POST", "/v1/execute", secret, request).await
    }

    /// Register a tenant: (secret, public id).
    pub(crate) async fn hello(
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

    pub(crate) async fn lease(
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

    pub(crate) async fn status(&self) -> Value {
        let (status, reply) = self.send("GET", "/v1/status", None, Value::Null).await;
        assert_eq!(status, 200, "{reply}");
        reply["ok"]["status"].clone()
    }

    /// Poll `status` until `done` holds (panics after `within`).
    pub(crate) async fn status_until(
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
    pub(crate) async fn ready(&self) -> Value {
        let start = Instant::now();
        loop {
            if let Ok((200, health)) = self.try_send("GET", "/v1/health", None, String::new()).await {
                return health;
            }
            assert!(start.elapsed() < WAIT, "daemon at {} never answered", self.0.display());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub(crate) async fn ws(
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
pub(crate) async fn ws_until(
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

pub(crate) fn create(
    graph: &str,
    text: &str,
) -> Value {
    json!({ "command": "create", "graph": graph, "inputs": [{ "kind": "text", "text": text }] })
}

pub(crate) fn read(
    graph: &str,
    text: &str,
) -> Value {
    json!({ "command": "read", "graph": graph, "inputs": [{ "kind": "text", "text": text }] })
}

/// A daemon served by this test process.
pub(crate) struct TestDaemon {
    pub(crate) dir: TempDir,
    pub(crate) store: PathBuf,
    pub(crate) sock: Sock,
    pub(crate) stop: Option<oneshot::Sender<()>>,
    pub(crate) task: JoinHandle<Result<(), Error>>,
}

impl TestDaemon {
    pub(crate) async fn start_with(configure: impl FnOnce(&mut DaemonConfig)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = DaemonConfig::new(dir.path().join("store"));
        config.runtime_dir = None;
        configure(&mut config);
        Self::start_in(dir, config).await
    }

    pub(crate) async fn start_in(
        dir: TempDir,
        config: DaemonConfig,
    ) -> Self {
        let store = config.store_dir.clone();
        context_telemetry::test::init();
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

    pub(crate) async fn stop(mut self) -> TempDir {
        self.stop.take().unwrap().send(()).unwrap();
        self.exited().await
    }

    /// Wait until the daemon exits (by itself, unless stopped).
    pub(crate) async fn exited(self) -> TempDir {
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
pub(crate) fn spawn_daemon(
    store: &Path,
    args: &[&str],
) -> Child {
    testing::spawn_daemon(
        Path::new(env!("CARGO_BIN_EXE_context-http")),
        store,
        args,
        &["XDG_RUNTIME_DIR", "RUST_LOG"],
        Stdio::piped(),
    )
}

pub(crate) fn wait_exit(child: &mut Child) -> ExitStatus {
    testing::wait_exit(child, WAIT)
        .unwrap_or_else(|| panic!("daemon process {} did not exit", child.id()))
}

/// File names in `dir`, sorted.
/// The files of a running daemon in its store: a debug daemon also writes
/// the maximal trace directory.
pub(crate) fn daemon_files() -> Vec<&'static str> {
    let mut names = vec![".daemon.lock", ".daemon.log", ".daemon.sock"];
    if cfg!(debug_assertions) {
        names.push(".daemon.trace");
    }
    names
}

pub(crate) fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Wait until `graph` can be opened exclusively: a child that another
/// test forks while the lock is held keeps a copy of the locked file until
/// its exec, so a release is not seen at once.
pub(crate) async fn wait_released(
    store: &GraphStore,
    graph: &str,
) {
    let start = Instant::now();
    loop {
        match store.open(graph, OpenMode::Exclusive) {
            Ok(held) => return drop(held),
            Err(err) => assert!(start.elapsed() < WAIT, "{graph} is not released: {err}"),
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
