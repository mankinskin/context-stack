//! `context-http serve` child processes and the daemon host binary.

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
        Command,
        Stdio,
    },
    sync::OnceLock,
    time::{
        Duration,
        Instant,
    },
};

use crate::connect::HOST_BINARY;

/// The token `default` of an [`HttpServer`] unless its arguments give one.
pub const TOKEN: &str = "test-token";

/// `context-http` next to `bin` (a tool's binary in the target directory):
/// the daemon host the tool starts. Fresh, see [`built_host`].
pub fn host_binary(bin: &Path) -> PathBuf {
    let host = built_host();
    assert_eq!(host.parent(), bin.parent(), "{HOST_BINARY} is built next to {}", bin.display());
    host
}

/// `context-http`, built once per test process the way `cargo test` builds
/// it (`test --no-run`: the same features, so a fresh binary is not
/// relinked under daemons that run it), so tests never run a stale host.
pub fn built_host() -> PathBuf {
    static HOST: OnceLock<PathBuf> = OnceLock::new();
    HOST.get_or_init(build_host).clone()
}

fn build_host() -> PathBuf {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let output = Command::new(cargo)
        .args(["test", "-p", HOST_BINARY, "--no-run", "--message-format", "json"])
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    assert!(output.status.success(), "building {HOST_BINARY}");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|message| message["target"]["name"] == HOST_BINARY && message["target"]["kind"][0] == "bin")
        .filter(|message| message["profile"]["test"] == false)
        .find_map(|message| message["executable"].as_str().map(PathBuf::from))
        .expect("cargo reports the executable")
}

/// A `context-http serve` child process on an ephemeral port; stopped
/// gracefully (SIGINT: graphs are saved) when dropped.
pub struct HttpServer {
    pub url: String,
    pub pid: u32,
    token: String,
    child: Option<Child>,
}

impl HttpServer {
    /// `HOST serve --store STORE --http 127.0.0.1:0 ARGS...`; waits for the
    /// listening line. The token `default` is [`TOKEN`] unless `ARGS` has
    /// `--token`.
    pub fn start(
        host: &Path,
        store: &Path,
        args: &[&str],
    ) -> Self {
        let given = args.iter().position(|arg| *arg == "--token");
        let token = given.map_or(TOKEN, |at| args[at + 1]).to_string();
        let own_token: &[&str] = if given.is_some() {
            &[]
        } else {
            &["--token", TOKEN]
        };
        let mut child = Command::new(host)
            .env_remove("CONTEXT_SERVER")
            .env_remove("CONTEXT_STORE")
            .env_remove("CONTEXT_TOKEN")
            .env("RUST_LOG", "warn")
            .args(["serve", "--store"])
            .arg(store)
            .args(["--http", "127.0.0.1:0"])
            .args(own_token)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn context-http serve");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let listening: serde_json::Value = match serde_json::from_str(&line) {
            Ok(listening) => listening,
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("no listening line ({err}): {line:?}");
            },
        };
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
        // SAFETY: sends a signal to our own child process.
        unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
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

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}
