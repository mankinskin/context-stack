//! A CLI on `--server` shows the progress of its own request without being
//! a registered tenant.

mod common;

use std::{
    fs,
    process::Stdio,
    time::{
        Duration,
        Instant,
    },
};

use common::{
    ServerProcess,
    Store,
    daemon_status as status,
};
use context_api::testing::words;

#[test]
fn a_queued_read_on_a_server_prints_its_blocked_line() {
    let store = Store::new();
    store.cmd().args(["new", "g"]).assert().success();
    let server = ServerProcess::start(store.path(), &["g"]);
    let text = store.path().join("long.txt");
    fs::write(&text, words(2000)).unwrap();
    let on_server = |cmd: &mut std::process::Command| {
        cmd.env_remove("CONTEXT_SERVER")
            .env_remove("CONTEXT_TOKEN")
            .env_remove("CONTEXT_DAEMON")
            .arg("--store")
            .arg(store.path())
            .args(["--server", &server.url, "--token", server.token()]);
    };
    let mut first = std::process::Command::new(env!("CARGO_BIN_EXE_context-cli"));
    on_server(&mut first);
    let mut first = first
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
    // Queued behind the first read: its own progress shows the wait.
    let mut second = std::process::Command::new(env!("CARGO_BIN_EXE_context-cli"));
    on_server(&mut second);
    let output = second.args(["read", "g", "-t", "xyzzy"]).output().unwrap();
    assert!(first.wait().unwrap().success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.lines().any(|line| line.starts_with("blocked on g: write by")),
        "no wait line from the server: {stderr}"
    );
    server.stop();
}
