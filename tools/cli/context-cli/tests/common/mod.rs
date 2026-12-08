//! Helpers of the CLI integration tests: a temporary store and the binary.
//! Commands start the store's daemon (`--daemon start` is the default); a
//! [`Store`] stops it when dropped, so no test leaves a daemon running.

#![allow(dead_code)]

use std::{
    io::{
        BufRead,
        BufReader,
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

use context_api::{
    ApiError,
    Command,
    CommandResult,
    ErrorKind,
    Outcome,
    Request,
    Response,
};
use context_daemon::{
    Session,
    store::{
        GraphStore,
        OpenMode,
    },
};
use context_trace::positioned::interchange::PositionedGraphData;
use serde_json::Value;

/// A temporary store; its daemon, if one runs, is stopped when dropped.
pub struct Store {
    pub dir: tempfile::TempDir,
}

impl Drop for Store {
    fn drop(&mut self) {
        stop_daemon(self.path());
    }
}

/// `context-cli --store <store>` with a clean environment.
pub fn cli(store: &Path) -> assert_cmd::Command {
    let mut cmd = assert_cmd::Command::new(env!("CARGO_BIN_EXE_context-cli"));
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

/// `daemon status --format json` of `store`.
pub fn daemon_status(store: &Path) -> Value {
    let output = cli(store).args(["daemon", "status", "--format", "json"]).output().unwrap();
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "{err}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

/// The pid of the daemon of `store`, if one runs.
pub fn daemon_pid(store: &Path) -> Option<u32> {
    daemon_status(store)["status"]["daemon"]["pid"].as_u64().map(|pid| pid as u32)
}

/// Stop the daemon of `store` (if one runs) and wait until it exited; one
/// that does not exit within 10 s is killed.
pub fn stop_daemon(store: &Path) {
    if !store.exists() {
        return;
    }
    let pid = context_api::connect::daemon_running(store)
        .unwrap_or(false)
        .then(|| daemon_pid(store))
        .flatten();
    let _ = cli(store).args(["-q", "daemon", "stop", "--force"]).timeout(Duration::from_secs(60)).output();
    if let Some(pid) = pid {
        let deadline = Instant::now() + Duration::from_secs(10);
        while context_api::testing::alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        if context_api::testing::alive(pid) {
            let _ = std::process::Command::new("kill").args(["-9", &pid.to_string()]).status();
        }
    }
}

impl Store {
    /// A private directory (mode 0700): the daemon refuses a store that
    /// others can write to.
    pub fn new() -> Self {
        Self {
            dir: context_api::testing::private_tempdir(),
        }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// `<store>/<name>.ctx`.
    pub fn graph_path(
        &self,
        name: &str,
    ) -> PathBuf {
        self.path().join(format!("{name}.ctx"))
    }

    /// `context-cli --store <store>` with a clean environment.
    pub fn cmd(&self) -> assert_cmd::Command {
        cli(self.path())
    }

    /// Run with `--format json`; stdout must be exactly one `Response`.
    pub fn json(
        &self,
        args: &[&str],
    ) -> Response {
        let output = self
            .cmd()
            .arg("--format")
            .arg("json")
            .args(args)
            .output()
            .unwrap();
        parse_response(&output.stdout)
    }

    /// The result of a successful `--format json` run.
    pub fn ok(
        &self,
        args: &[&str],
    ) -> CommandResult {
        let response = self.json(args);
        response
            .into_result()
            .unwrap_or_else(|err| panic!("{args:?} failed: {err}"))
    }

    /// The saved graph as content-keyed data (the store's daemon, which
    /// holds its graphs locked, stops first and saves them).
    pub fn graph_data(
        &self,
        name: &str,
    ) -> PositionedGraphData {
        stop_daemon(self.path());
        graph_data(&GraphStore::new(self.path()), name)
    }
}

pub fn graph_data(
    store: &GraphStore,
    name: &str,
) -> PositionedGraphData {
    let open = retry_locked(|| store.open(name, OpenMode::Shared)).unwrap();
    open.graph.read().to_interchange()
}

/// Retry while the graph is locked. Children spawned by concurrent tests
/// inherit this process's lock file descriptors between fork and exec, so
/// an in-process lock can stay held for a moment after it was released.
pub fn retry_locked<T>(
    mut f: impl FnMut() -> Result<T, ApiError>
) -> Result<T, ApiError> {
    for _ in 0..100 {
        match f() {
            Err(ApiError::Locked { .. }) =>
                std::thread::sleep(Duration::from_millis(20)),
            other => return other,
        }
    }
    f()
}

/// [`retry_locked`] for a session request.
pub fn execute(
    session: &Session,
    command: Command,
) -> Response {
    for _ in 0..100 {
        let response = session.execute(Request::new(command.clone()));
        match &response.outcome {
            Outcome::Error(err) if err.kind == ErrorKind::Locked =>
                std::thread::sleep(Duration::from_millis(20)),
            _ => return response,
        }
    }
    session.execute(Request::new(command))
}

pub fn parse_response(stdout: &[u8]) -> Response {
    let text = std::str::from_utf8(stdout).unwrap();
    assert_eq!(
        text.trim_end().lines().count(),
        1,
        "compact JSON expected: {text}"
    );
    serde_json::from_str(text)
        .unwrap_or_else(|e| panic!("not a Response ({e}): {text}"))
}

/// The token `default` of [`ServerProcess`] unless it is given.
pub const TOKEN: &str = "test-token";

/// A `context-cli serve` child process on an ephemeral port.
pub struct ServerProcess {
    pub url: String,
    pub pid: u32,
    token: String,
    child: Option<Child>,
}

impl ServerProcess {
    /// `context-cli --store STORE serve --http 127.0.0.1:0 ARGS...`; waits
    /// for the listening line. The token `default` is [`TOKEN`] unless
    /// `ARGS` has `--token`.
    pub fn start(
        store: &Path,
        args: &[&str],
    ) -> Self {
        let token = args
            .iter()
            .position(|arg| *arg == "--token")
            .map_or(TOKEN, |at| args[at + 1])
            .to_string();
        let own_token: &[&str] = if args.contains(&"--token") {
            &[]
        } else {
            &["--token", TOKEN]
        };
        // The daemon refuses a store directory that others can write to;
        // `serve` runs the store's daemon, so the one that commands
        // started (`--daemon start`) stops first.
        if store.exists() {
            context_api::testing::make_private(store);
            stop_daemon(store);
        }
        let mut child =
            std::process::Command::new(env!("CARGO_BIN_EXE_context-cli"))
                .env_remove("CONTEXT_SERVER")
                .env_remove("CONTEXT_STORE")
                .env_remove("CONTEXT_TOKEN")
                .env("RUST_LOG", "warn")
                .arg("--store")
                .arg(store)
                .args(["serve", "--http", "127.0.0.1:0"])
                .args(own_token)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("spawn context-cli serve");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let listening: serde_json::Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("no listening line ({e}): {line:?}"));
        Self {
            url: listening["listening"].as_str().unwrap().to_string(),
            pid: listening["pid"].as_u64().unwrap() as u32,
            token,
            child: Some(child),
        }
    }

    /// The value of the token `default`.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Graceful shutdown (SIGINT): saves graphs and releases their locks.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let _ = std::process::Command::new("kill")
            .args(["-INT", &self.pid.to_string()])
            .status();
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Replace store paths by `<STORE>` and timestamps by `<TIME>`.
pub fn normalize(
    text: &str,
    stores: &[&Path],
) -> String {
    let mut text = text.to_string();
    for store in stores {
        text = text.replace(&store.display().to_string(), "<STORE>");
    }
    let time = regex::Regex::new(
        r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:\d{2})",
    )
    .unwrap();
    time.replace_all(&text, "<TIME>").into_owned()
}
