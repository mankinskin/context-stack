//! Output envelopes, exit codes and unreachable servers.

use super::*;

#[test]
fn json_output_is_the_response_envelope() {
    let store = Store::new();
    let response = store.json(&["create", "g", "abab"]);
    assert!(response.is_ok());
    // Errors are envelopes too; the format may also follow the command.
    let output = store
        .cmd()
        .args(["info", "nope", "--format", "json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let err = common::parse_response(&output.stdout)
        .into_result()
        .unwrap_err();
    assert_eq!(err.kind, context_api::ErrorKind::NotFound);
    // CLI-side errors as well (exit 3 for invalid UTF-8).
    let bad = store.path().join("bad.txt");
    fs::write(&bad, [0xffu8]).unwrap();
    let output = store
        .cmd()
        .args(["--format", "json", "read", "g", "-f", bad.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let err = common::parse_response(&output.stdout)
        .into_result()
        .unwrap_err();
    assert_eq!(err.kind, context_api::ErrorKind::Io);
}

#[test]
fn corrupt_graph_exits_3() {
    let store = Store::new();
    fs::write(store.graph_path("g"), b"CTXGgarbage").unwrap();
    store
        .cmd()
        .args(["inputs", "g"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("corrupt"));
}

#[test]
fn usage_errors_exit_2() {
    let store = Store::new();
    store.cmd().assert().code(2);
    store.cmd().args(["bogus"]).assert().code(2);
    store.cmd().args(["new"]).assert().code(2);
    store.cmd().args(["search", "g"]).assert().code(2);
    store
        .cmd()
        .args(["info", "g", "--unknown"])
        .assert()
        .code(2);
    store
        .cmd()
        .args(["show", "g", "--format", "png"])
        .assert()
        .code(2);
    store
        .cmd()
        .args(["create", "g", "--split", "words", "x"])
        .assert()
        .code(2);
    store
        .cmd()
        .args(["create", "g", "--glob", "*.md", "x"])
        .assert()
        .code(2);
    store
        .cmd()
        .args(["export", "g", "--format", "native"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("-o FILE"));
    store
        .cmd()
        .args(["create", "g", "-", "-"])
        .write_stdin("x")
        .assert()
        .code(2);
}

/// The CLI is a pure client (redesign D2): the server, the MCP server and
/// the daemon itself are other binaries.
#[test]
fn serve_mcp_and_daemon_run_are_unknown_subcommands() {
    let store = Store::new();
    for args in [&["serve"][..], &["mcp"], &["daemon", "run"]] {
        store
            .cmd()
            .args(args)
            .assert()
            .code(2)
            .stderr(predicate::str::contains(format!("unrecognized subcommand '{}'", args[args.len() - 1])));
    }
    assert!(!context_api::connect::daemon_running(store.path()).unwrap());
}

#[test]
fn unreachable_server_and_daemon_override() {
    let store = Store::new();
    // A port that was just free: connections are refused.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}");
    store
        .cmd()
        .args(["--server", &url, "list"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains(format!(
            "cannot reach server {url}"
        )));
    store
        .cmd()
        .env("CONTEXT_SERVER", &url)
        .args(["--daemon", "start", "list"])
        .assert()
        .success();
}
