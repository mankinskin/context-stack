//! The TCP server and `serve`.

use super::*;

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
    chmod(&store_dir, 0o700);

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
