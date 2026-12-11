//! stdout of the stdio server carries protocol output only, whatever the
//! telemetry environment says.

use std::{
    io::Write,
    process::{
        Command,
        Stdio,
    },
};

#[test]
fn context_profile_test_does_not_put_logs_on_stdout() {
    let store = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_context-mcp"))
        .args(["--store"])
        .arg(store.path())
        .env("CONTEXT_PROFILE", "test")
        .env("CONTEXT_LOG", "trace")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"ping"}}"#).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.trim().is_empty(), "the server answered the ping");
    for line in stdout.lines() {
        let json: serde_json::Value = serde_json::from_str(line).unwrap_or_else(|_| panic!("not protocol output: {line}"));
        assert_eq!(json["jsonrpc"], "2.0", "{line}");
    }
}
