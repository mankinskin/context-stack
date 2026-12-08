//! Helpers of the CLI integration tests: a temporary store and the binary.
//! Commands start the store's daemon (`--daemon start` is the default) with
//! `context-http` next to the CLI (built if missing); a [`Store`] stops it
//! when dropped, so no test leaves a daemon running.

#![allow(dead_code)]

use std::{
    path::{
        Path,
        PathBuf,
    },
    sync::OnceLock,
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
    testing::{
        HttpServer,
        host_binary,
    },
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

/// The CLI binary.
pub const BIN: &str = env!("CARGO_BIN_EXE_context-cli");

/// The daemon host the CLI starts: `context-http` next to it.
pub fn host() -> &'static Path {
    static HOST: OnceLock<PathBuf> = OnceLock::new();
    HOST.get_or_init(|| host_binary(Path::new(BIN)))
}

/// `context-cli --store <store>` with a clean environment.
pub fn cli(store: &Path) -> assert_cmd::Command {
    host();
    let mut cmd = assert_cmd::Command::new(env!("CARGO_BIN_EXE_context-cli"));
    for var in [
        "CONTEXT_SERVER",
        "CONTEXT_STORE",
        "CONTEXT_TOKEN",
        "CONTEXT_DAEMON",
        "CONTEXT_DAEMON_TIMEOUT",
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
        host();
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

/// A `context-http serve` child process on an ephemeral port.
pub struct ServerProcess(HttpServer);

impl std::ops::Deref for ServerProcess {
    type Target = HttpServer;

    fn deref(&self) -> &HttpServer {
        &self.0
    }
}

impl ServerProcess {
    /// `context-http serve --store STORE --http 127.0.0.1:0 ARGS...`;
    /// waits for the listening line. The token `default` is
    /// [`context_api::testing::TOKEN`] unless `ARGS` has `--token`.
    pub fn start(
        store: &Path,
        args: &[&str],
    ) -> Self {
        // The daemon refuses a store directory that others can write to;
        // `serve` runs the store's daemon, so the one that commands
        // started (`--daemon start`) stops first.
        if store.exists() {
            context_api::testing::make_private(store);
            stop_daemon(store);
        }
        Self(HttpServer::start(host(), store, args))
    }

    /// Graceful shutdown (SIGINT): saves graphs and releases their locks.
    pub fn stop(self) {
        self.0.stop();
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
