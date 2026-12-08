//! Wait lines.

use super::*;

#[test]
fn a_queued_read_prints_wait_lines_with_and_without_an_estimate() {
    let store = Store::new();
    cli(store.path()).args(["--daemon", "start", "-q", "new", "g"]).assert().success();
    let text = store.path().join("long.txt");
    fs::write(&text, words(5000)).unwrap();
    let mut first = std::process::Command::new(BIN)
        .env_remove("CONTEXT_DAEMON")
        .arg("--store")
        .arg(store.path())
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
    // Queued behind the first read: no rate is known before the first
    // read has run for a while, then its estimate appears.
    let output = cli(store.path()).args(["read", "g", "-t", "xyzzy"]).output().unwrap();
    assert!(first.wait().unwrap().success());
    let stderr = stderr(&output);
    assert!(output.status.success(), "{stderr}");
    let waits: Vec<&str> = stderr.lines().filter(|line| line.starts_with("waiting for g: write by")).collect();
    assert!(
        waits.iter().any(|line| line.ends_with(", 1 ahead") && !line.contains(" left)")),
        "a wait without an estimate: {stderr}"
    );
    assert!(
        waits.iter().any(|line| line.contains(" left), 1 ahead")),
        "a wait with an estimate: {stderr}"
    );
}
