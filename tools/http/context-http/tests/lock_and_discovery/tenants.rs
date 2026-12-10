//! Tenants and events.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_excess_tenant_websocket_closes_with_a_channel_limit_error() {
    let daemon = TestDaemon::start_with(|_| {}).await;
    let sock = daemon.sock.clone();
    let (secret, _) = sock.hello("watcher").await;
    let limit = context_daemon::HostConfig::this_process().max_event_channels_per_tenant;
    let list = || Message::Text(json!({"id": 1, "command": "list"}).to_string().into());
    let mut channels = Vec::new();
    for _ in 0..limit {
        let mut ws = sock.ws(Some(&secret), "").await;
        ws.send(list()).await.unwrap();
        let reply = ws_until(&mut ws, |frame| frame["id"] == 1).await;
        assert!(reply.get("ok").is_some(), "{reply}");
        channels.push(ws);
    }

    let mut excess = sock.ws(Some(&secret), "").await;
    let _ = excess.send(list()).await;
    let message = tokio::time::timeout(WAIT, excess.next()).await.unwrap().unwrap().unwrap();
    let Message::Close(Some(close)) = message else { panic!("expected channel rejection, got {message:?}") };
    assert_eq!(u16::from(close.code), 1008);
    assert!(close.reason.contains(&format!("{limit} open event channels")), "{close:?}");
    drop(channels);
    daemon.stop().await;
}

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
        tokio::spawn(async move { sock.execute(Some(&blocker), read("g", &corpus(1500))).await })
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
