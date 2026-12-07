//! Daemon processes of the tools' binaries.

use std::{
    fs,
    path::Path,
    process::{
        Child,
        Command,
        ExitStatus,
        Stdio,
    },
    time::{
        Duration,
        Instant,
    },
};

use crate::{
    client::RemoteBackend,
    daemon::SOCKET_FILE,
};

/// `bin daemon run --store STORE ARGS` with the environment variables
/// `env_removed` removed, stdin and stdout null and the given `stderr`.
pub fn spawn_daemon(
    bin: &Path,
    store: &Path,
    args: &[&str],
    env_removed: &[&str],
    stderr: Stdio,
) -> Child {
    let mut command = Command::new(bin);
    command.args(["daemon", "run", "--store"]).arg(store).args(args);
    for name in env_removed {
        command.env_remove(name);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .expect("daemon process starts")
}

/// Wait until the daemon of `store` answers on its socket in the store
/// (panics after `within`).
pub fn wait_answering(
    store: &Path,
    within: Duration,
) {
    let socket = store.join(SOCKET_FILE);
    let deadline = Instant::now() + within;
    while RemoteBackend::unix(&socket)
        .health_within(Duration::from_secs(1))
        .is_err()
    {
        assert!(Instant::now() < deadline, "the daemon did not answer");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Wait until `child` exits (`None` after `within`).
pub fn wait_exit(
    child: &mut Child,
    within: Duration,
) -> Option<ExitStatus> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Send SIGTERM to `child`.
pub fn terminate(child: &Child) {
    // SAFETY: sends a signal to our own child process.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
}

/// The process `pid` runs (a zombie does not).
pub fn alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
        && !fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|stat| stat.contains(") Z "))
}

/// Build `package` with cargo if the binary `name` is not next to `bin`
/// (the daemon host that a tool starts next to itself).
pub fn ensure_binary(
    bin: &Path,
    package: &str,
    name: &str,
) {
    if bin.parent().unwrap().join(name).exists() {
        return;
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new(cargo)
        .args(["build", "-p", package])
        .status()
        .unwrap();
    assert!(status.success(), "building {package}");
}
