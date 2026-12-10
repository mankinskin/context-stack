//! Progress, queueing and unloading.

use super::*;

#[test]
fn read_progress_reaches_its_reader_and_a_queued_read_reports_the_wait() {
    let store = Store::new();
    let mut a = Mcp::spawn(store.path(), &[]);
    let mut b = Mcp::spawn(store.path(), &[]);
    assert!(!a.call("context_create_graph", json!({"graph": "g", "texts": []})).is_error);
    let first = a.start("context_read", read_args("g", &words(2000)));
    store.wait_until("A's read runs", |store| {
        !store.status()["graphs"][0]["running"].is_null()
    });
    let second = b.start("context_read", read_args("g", "xyzzy"));
    let second = b.finish(second);
    let first = a.finish(first);
    assert!(!first.is_error, "{:?}", first.texts);
    assert!(!second.is_error, "{:?}", second.texts);

    // A's own progress: its read only, never blocked.
    assert!(first.progress.len() >= 2);
    assert!(first.messages().iter().all(|m| !m.starts_with("blocked")), "{:?}", first.messages());
    // Each call sees only its own request's progress.
    let is_big = |m: &String| m.starts_with("reading ") && m.contains("of 2.0k chars");
    assert!(first.messages().iter().any(is_big), "{:?}", first.messages());
    assert!(!second.messages().iter().any(is_big), "{:?}", second.messages());

    // B waited behind A's read, with an estimate from the initial model;
    // `progress` (elapsed seconds) increases while it is blocked.
    let holder = format!("write by mcp:{}", tenant_name(&a));
    let waits: Vec<String> = second
        .messages()
        .into_iter()
        .filter(|m| m.starts_with("blocked on g: "))
        .collect();
    assert!(waits.iter().all(|m| m.contains(&holder)), "{waits:?}");
    assert!(!waits.is_empty(), "a wait: {:?}", second.messages());
    assert!(waits.iter().all(|m| m.contains(" · 1 ahead")), "{waits:?}");
    assert!(waits[0].ends_with(" left"), "initial wait estimate: {waits:?}");
    let progress: Vec<f64> = second.progress.iter().map(|p| p["progress"].as_f64().unwrap()).collect();
    assert!(progress.len() >= 2, "{progress:?}");
    assert!(progress.windows(2).all(|pair| pair[0] < pair[1]), "{progress:?}");
    assert!(second.progress.iter().all(|p| p["total"].as_f64() >= p["progress"].as_f64()));
}

#[test]
fn unloading_waits_for_the_other_servers_running_request() {
    let store = Store::new();
    let mut a = Mcp::spawn(store.path(), &[]);
    let mut b = Mcp::spawn(store.path(), &[]);
    assert!(!a.call("context_read", read_args("g", "abcabca")).is_error);
    assert!(!b.call("context_search", json!({"graph": "g", "query": "bca"})).is_error);

    let running = b.start("context_read", read_args("g", &words(2000)));
    store.wait_until("B's read runs", |store| {
        !store.status()["graphs"][0]["running"].is_null()
    });
    let close = a.start("context_close_graph", json!({"graph": "g", "unload": true}));
    // The close is still waiting while B's read runs.
    assert!(!a.answers_within(close.id, Duration::from_millis(500)));
    assert!(!store.status()["graphs"][0]["running"].is_null());
    let read = b.finish(running);
    assert!(!read.is_error, "{:?}", read.texts);
    let close = a.finish(close);
    assert!(!close.is_error, "{:?}", close.texts);
    assert!(close.messages().iter().any(|message| message.starts_with("blocked on g")), "{:?}", close.progress);
    assert!(store.status()["graphs"].as_array().unwrap().is_empty());
    let open = a.start("context_open_graph", json!({"graph": "g"}));
    let open = a.finish(open);
    assert!(!open.is_error, "{:?}", open.texts);
    assert!(open.messages().iter().any(|message| message.starts_with("loading graph g")), "{:?}", open.progress);
    // B's read was saved before the unload: using the graph loads it again.
    let again = a.call("context_search", json!({"graph": "g", "query": "alpha"}));
    assert!(!again.is_error, "{:?}", again.texts);
}

/// Through the daemon a read's progress is the daemon's `progress` events:
/// strictly increasing elapsed seconds, `total` never below them, and the
/// result has no `id` (moved from the CLI's MCP proxy suite).
#[test]
fn read_progress_through_the_daemon_is_increasing() {
    let store = Store::new();
    let mut mcp = Mcp::spawn(store.path(), &[]);
    // The daemon runs and the graph exists: no start wait in the read.
    assert!(!mcp.call("context_create_graph", json!({"graph": "g", "texts": []})).is_error);
    let text = words(2000);
    let pending = mcp.start("context_read", json!({"graph": "g", "texts": [text]}));
    let read = mcp.finish(pending);
    assert!(!read.is_error, "{:?}", read.texts);
    assert!(read.value.get("id").is_none(), "{}", read.value);
    assert!(read.progress.len() >= 2, "{:?}", read.progress);
    let progress: Vec<f64> = read.progress.iter().map(|p| p["progress"].as_f64().unwrap()).collect();
    assert!(read.progress.iter().all(|p| p["total"].as_f64() >= p["progress"].as_f64()), "{:?}", read.progress);
    assert!(progress.windows(2).all(|pair| pair[0] < pair[1]), "{progress:?}");
    assert!(read.messages().iter().all(|m| !m.starts_with("blocked")), "{:?}", read.messages());
}

/// Every graph tool forwards its waits, not only the reading ones: a
/// search behind another server's running write (an overwriting create,
/// which queries cannot run beside) reports the wait to its progress
/// token before its result.
#[test]
fn a_search_behind_a_running_write_reports_the_wait() {
    let store = Store::new();
    let mut a = Mcp::spawn(store.path(), &["--allow-delete"]);
    let mut b = Mcp::spawn(store.path(), &[]);
    assert!(!a.call("context_create_graph", json!({"graph": "g", "texts": []})).is_error);
    let write = a.start(
        "context_create_graph",
        json!({"graph": "g", "texts": [words(2000)], "overwrite": true}),
    );
    store.wait_until("A's write runs", |store| {
        !store.status()["graphs"][0]["running"].is_null()
    });
    let search = b.start("context_search", json!({"graph": "g", "query": "alpha"}));
    let search = b.finish(search);
    let write = a.finish(write);
    assert!(!write.is_error, "{:?}", write.texts);
    assert!(!search.is_error, "{:?}", search.texts);
    assert!(
        search.messages().iter().any(|m| m.starts_with("blocked on g: ")),
        "{:?}",
        search.progress
    );
}
