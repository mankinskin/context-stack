//! The shell splits `#` inside a line as an ordinary character; the
//! one-shot CLI hints to quote a vertex reference bash took for a comment.

mod common;

use common::Store;
use predicates::prelude::*;

/// The vertex indices of the JSON responses on `stdout`.
fn vertex_indices(stdout: &[u8]) -> Vec<u64> {
    String::from_utf8_lossy(stdout)
        .lines()
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line)
                .unwrap_or_else(|err| panic!("{line}: {err}"));
            value["ok"]["vertex"]["token"]["index"]
                .as_u64()
                .unwrap_or_else(|| panic!("not a vertex: {line}"))
        })
        .collect()
}

#[test]
fn shell_vertex_reference_with_hash() {
    let store = Store::new();
    store.cmd().args(["create", "g", "abc"]).assert().success();
    let output = store
        .cmd()
        .args(["--format", "json", "shell"])
        .write_stdin(
            "vertex g #3\n# comment\n  # comment\nuse g\nvertex g #3\n\
             vertex #3\n",
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(vertex_indices(&output.stdout), [3, 3, 3]);
}

#[test]
fn one_shot_missing_vertex_hints_quoting() {
    let store = Store::new();
    store.cmd().args(["create", "g", "abc"]).assert().success();
    store
        .cmd()
        .args(["vertex", "g"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("<VERTEX>"))
        .stderr(predicate::str::contains(
            "hint: in bash, quote vertex references: '#36'",
        ));
    store
        .cmd()
        .args(["inputs"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("hint:").not());
}
