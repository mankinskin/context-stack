//! The daemon drops its graph lock before it answers `delete`, `new` with
//! `overwrite` and `close`. This test binary spawns no child process, so no
//! inherited lock fd can make the lock look held, and nothing here retries.

#![cfg(unix)]

mod common;

use std::{
    os::unix::fs::DirBuilderExt,
    path::Path,
};

use common::*;
use context_http::ServerConfig;
use fs2::FileExt;
use reqwest::StatusCode;
use serde_json::json;

async fn server() -> TestServer {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    std::fs::DirBuilder::new().mode(0o700).create(&store).unwrap();
    let mut config = ServerConfig::new(store);
    config.addr = "127.0.0.1:0".parse().unwrap();
    config.token = Some(TOKEN.into());
    TestServer::start_in(dir, config).await
}

/// The lock file of graph `name` is free right now.
fn assert_unlocked(
    store: &Path,
    name: &str,
) {
    let lock_path = store.join(format!("{name}.ctx.lock"));
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(&lock_path)
        .unwrap();
    lock.try_lock_exclusive()
        .unwrap_or_else(|err| panic!("{name}: the daemon answered while it still held the lock: {err}"));
}

async fn run(
    server: &TestServer,
    request: serde_json::Value,
) {
    let (status, reply) = server.execute(request.clone()).await;
    assert_eq!(status, StatusCode::OK, "{request}: {reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_releases_the_lock_before_answering() {
    let server = server().await;
    run(&server, json!({ "command": "new", "graph": "g" })).await;
    run(&server, json!({ "command": "delete", "graph": "g" })).await;
    assert_unlocked(&server.store(), "g");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overwrite_leaves_no_lock_of_the_replaced_graph() {
    let server = server().await;
    run(&server, json!({ "command": "new", "graph": "g" })).await;
    run(&server, json!({ "command": "new", "graph": "g", "overwrite": true })).await;
    // the daemon holds the lock of the new graph; an fd of the replaced one
    // that outlived the answer would keep it held after the close
    run(&server, json!({ "command": "close", "graph": "g" })).await;
    assert_unlocked(&server.store(), "g");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_releases_the_lock_before_answering() {
    let server = server().await;
    run(&server, json!({ "command": "new", "graph": "g" })).await;
    run(&server, json!({ "command": "close", "graph": "g" })).await;
    assert_unlocked(&server.store(), "g");
}
