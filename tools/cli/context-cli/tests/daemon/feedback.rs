//! Wait lines.

use super::*;

#[test]
fn a_queued_read_prints_a_finite_initial_wait_estimate() {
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
    // Queued behind the first read: the model provides a finite estimate
    // before reader progress is available.
    let output = cli(store.path()).args(["read", "g", "-t", "xyzzy"]).output().unwrap();
    assert!(first.wait().unwrap().success());
    let stderr = stderr(&output);
    assert!(output.status.success(), "{stderr}");
    let waits: Vec<&str> = stderr.lines().filter(|line| line.starts_with("waiting for g: write by")).collect();
    assert!(!waits.is_empty(), "a wait line: {stderr}");
    assert!(waits[0].contains(" left), 1 ahead"), "initial wait estimate: {stderr}");
    assert!(
        waits.iter().all(|line| line.contains(" left), 1 ahead")),
        "all displayed waits have estimates: {stderr}"
    );
}
