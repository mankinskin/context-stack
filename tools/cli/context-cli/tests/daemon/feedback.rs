//! Wait lines and the load-time hint.

use super::*;

#[test]
fn a_queued_read_prints_wait_lines_with_and_without_an_estimate() {
    let store = Store::new();
    let _stop = Stopper(store.path().into());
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

/// `--wait` in process: the file lock of another process is waited for,
/// shown as a wait line naming its pid without an estimate.
#[test]
fn wait_in_process_shows_the_file_lock_holder() {
    use context_api::store::{
        GraphStore,
        OpenMode,
    };
    let store = Store::new();
    create(store.path());
    let held = GraphStore::new(store.path()).open("g", OpenMode::Exclusive).unwrap();
    let child = std::process::Command::new(BIN)
        .env_remove("CONTEXT_DAEMON")
        .arg("--store")
        .arg(store.path())
        .args(["--daemon", "off", "--wait", "20s", "read", "g", "-t", "xyz"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(700));
    drop(held);
    let output = child.wait_with_output().unwrap();
    let stderr = stderr(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!("waiting for g: file lock held by pid {}\n", std::process::id())),
        "{stderr}"
    );
}

#[test]
fn a_slow_in_process_load_prints_the_hint_once() {
    let store = Store::new();
    create(store.path());
    for mode in [&["--daemon", "off"][..], &[]] {
        let output = cli(store.path()).env(HINT_HOOK, "0").args(mode).args(["search", "g", "bca"]).output().unwrap();
        let stderr = stderr(&output);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(stderr.matches("hint: graph g loaded in").count(), 1, "{stderr}");
        assert!(stderr.contains("s; `--daemon start` keeps it loaded"), "{stderr}");
    }
    // Under a second (the real threshold): nothing.
    cli(store.path())
        .args(["search", "g", "bca"])
        .assert()
        .success()
        .stderr(predicate::str::contains("hint:").not());
}
