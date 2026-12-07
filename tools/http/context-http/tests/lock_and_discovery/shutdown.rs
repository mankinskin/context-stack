//! Idle exit, shutdown and periodic saves.

use super::*;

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
