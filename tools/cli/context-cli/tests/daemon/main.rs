//! The connection path of the CLI (daemon plan task D4, §8): `--daemon
//! connect|start`, starting the store's daemon, the daemon host lookup,
//! version and protocol checks, the socket owner check, the spawned
//! daemon's environment and wait lines.

#![cfg(all(unix, feature = "server"))]

#[path = "../common/mod.rs"]
mod common;

mod compat;
mod connect;
mod environment;
mod feedback;

use std::{
    fs,
    io::Read,
    os::unix::{
        fs::MetadataExt,
        net::UnixListener,
    },
    path::{
        Path,
        PathBuf,
    },
    process::{
        Child,
        Stdio,
    },
    time::{
        Duration,
        Instant,
    },
};

use common::{
    Store,
    daemon_pid,
    daemon_status as status,
    stop_daemon,
};
use context_api::{
    Command,
    ConnectOptions,
    Control,
    DaemonMode,
    Lifetime,
    Request,
    TenantKind,
    client::RemoteBackend,
    connect::daemon_running,
    daemon::{
        LOCK_FILE,
        LOG_FILE,
        SOCKET_FILE,
    },
    testing::{
        chmod,
        make_private,
        private_tempdir_in,
        spawn_daemon,
        wait_answering,
        wait_exit,
        words,
    },
};
use fs2::FileExt;
use predicates::prelude::*;

const BIN: &str = env!("CARGO_BIN_EXE_context-cli");

/// `<bin> --store <store>` with a clean environment.
fn cli_at(
    bin: &Path,
    store: &Path,
) -> assert_cmd::Command {
    let mut cmd = assert_cmd::Command::new(bin);
    for var in [
        "CONTEXT_SERVER",
        "CONTEXT_STORE",
        "CONTEXT_TOKEN",
        "CONTEXT_DAEMON",
        "CONTEXT_DAEMON_TIMEOUT",
        "CONTEXT_TEST_NOT_A_DAEMON_HOST",
        "CONTEXT_TEST_SOCKET_UID",
    ] {
        cmd.env_remove(var);
    }
    cmd.arg("--store").arg(store);
    cmd
}

fn cli(store: &Path) -> assert_cmd::Command {
    cli_at(Path::new(BIN), store)
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Stops the store's daemon (if any) when dropped (for stores that are not
/// a [`Store`], which stops its daemon itself).
struct Stopper(PathBuf);

impl Drop for Stopper {
    fn drop(&mut self) {
        stop_daemon(&self.0);
    }
}

/// The arguments of a process.
fn cmdline(pid: u32) -> Vec<String> {
    fs::read(format!("/proc/{pid}/cmdline"))
        .unwrap()
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect()
}

/// A daemon run by the test itself, killed when dropped.
struct TestDaemon(Child);

impl Drop for TestDaemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A daemon run by the test itself (`daemon run ARGS`), ready when this
/// returns.
fn run_daemon(
    store: &Path,
    args: &[&str],
) -> TestDaemon {
    run_daemon_at(Path::new(BIN), store, args)
}

/// [`run_daemon`] with the binary at `bin`.
fn run_daemon_at(
    bin: &Path,
    store: &Path,
    args: &[&str],
) -> TestDaemon {
    let child = spawn_daemon(bin, store, args, &["CONTEXT_STORE"], Stdio::null());
    wait_answering(store, Duration::from_secs(20));
    TestDaemon(child)
}

/// Wait until the daemon exits.
fn exited(daemon: &mut TestDaemon) -> bool {
    wait_exit(&mut daemon.0, Duration::from_secs(20)).is_some()
}

/// A cold store with the graph `g`: created through a daemon, which is then
/// stopped; its files are removed.
fn create(store: &Path) {
    cli(store).args(["-q", "create", "g", "abcabca", "bcab"]).assert().success();
    stop_daemon(store);
    for file in [LOCK_FILE, SOCKET_FILE, LOG_FILE, context_api::daemon::START_LOCK_FILE] {
        let _ = fs::remove_file(store.join(file));
    }
}
