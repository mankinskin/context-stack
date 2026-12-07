//! Progress, queueing and unloading.

use super::*;

#[test]
fn read_progress_reaches_its_reader_and_a_queued_read_reports_the_wait() {
    let store = Store::new();
    let mut a = Mcp::spawn(store.path(), &[]);
    let mut b = Mcp::spawn(store.path(), &[]);
    assert!(!a.call("context_create_graph", json!({"graph": "g", "texts": []})).is_error);
    let first = a.start("context_read", read_args("g", &words(5000)));
    store.wait_until("A's read runs", |store| {
        !store.status()["graphs"][0]["running"].is_null()
    });
    let second = b.start("context_read", read_args("g", "xyzzy"));
    let second = b.finish(second);
    let first = a.finish(first);
    assert!(!first.is_error, "{:?}", first.texts);
    assert!(!second.is_error, "{:?}", second.texts);

    // A's own progress: its read only (5000 chars and the saving unit).
    assert!(!first.progress.is_empty());
    assert!(
        first.progress.iter().all(|p| p["total"] == 5001.0),
        "{:?}",
        first.progress
    );
    assert!(first.messages().iter().all(|m| !m.starts_with("waiting for")));

    // B waited behind A's read: with an estimate once A's rate is known,
    // and without one before.
    let holder = format!("write by mcp:{}", tenant_name(&a));
    let waits: Vec<String> = second
        .messages()
        .into_iter()
        .filter(|m| m.starts_with("waiting for g: "))
        .collect();
    assert!(waits.iter().all(|m| m.contains(&holder)), "{waits:?}");
    assert!(
        waits
            .iter()
            .any(|m| m.ends_with(", 1 ahead") && !m.contains(" left)")),
        "a wait without an estimate: {:?}",
        second.messages()
    );
    assert!(
        waits.iter().any(|m| m.contains(" left), 1 ahead")),
        "a wait with an estimate: {:?}",
        second.messages()
    );
    assert!(second.progress.iter().all(|p| p["total"] != 5001.0));
}

#[test]
fn unloading_waits_for_the_other_servers_running_request() {
    let store = Store::new();
    let mut a = Mcp::spawn(store.path(), &[]);
    let mut b = Mcp::spawn(store.path(), &[]);
    assert!(!a.call("context_read", read_args("g", "abcabca")).is_error);
    assert!(!b.call("context_search", json!({"graph": "g", "query": "bca"})).is_error);

    let running = b.start("context_read", read_args("g", &words(5000)));
    store.wait_until("B's read runs", |store| {
        !store.status()["graphs"][0]["running"].is_null()
    });
    let close = a.start("context_close_graph", json!({"graph": "g", "unload": true}));
    // The close is still waiting while B's read runs.
    assert!(!a.answers_within(Duration::from_millis(500)));
    assert!(!store.status()["graphs"][0]["running"].is_null());
    let read = b.finish(running);
    assert!(!read.is_error, "{:?}", read.texts);
    let close = a.finish(close);
    assert!(!close.is_error, "{:?}", close.texts);
    assert!(store.status()["graphs"].as_array().unwrap().is_empty());
    // B's read was saved before the unload: using the graph loads it again.
    let again = a.call("context_search", json!({"graph": "g", "query": "alpha"}));
    assert!(!again.is_error, "{:?}", again.texts);
}
