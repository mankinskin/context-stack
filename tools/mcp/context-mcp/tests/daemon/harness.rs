//! The store directory, the `context-mcp` process and the JSON-RPC client.

use super::*;

pub(crate) const BIN: &str = env!("CARGO_BIN_EXE_context-mcp");

pub(crate) fn bin_dir() -> PathBuf {
    Path::new(BIN).parent().unwrap().to_path_buf()
}

/// The daemon host the MCP binary starts is `context-http` next to it.
pub(crate) fn ensure_host() {
    static BUILT: Once = Once::new();
    BUILT.call_once(|| {
        host_binary(Path::new(BIN));
    });
}

/// A private store directory (the daemon refuses one others can write to).
pub(crate) struct Store {
    pub(crate) dir: tempfile::TempDir,
}

impl Store {
    pub(crate) fn new() -> Self {
        ensure_host();
        Self {
            dir: private_tempdir(),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        self.dir.path()
    }

    pub(crate) fn running(&self) -> bool {
        daemon_running(self.path()).unwrap_or(false)
    }

    /// `status` of the daemon, through an anonymous connection.
    pub(crate) fn status(&self) -> Value {
        let mut options =
            ConnectOptions::new(self.path(), "context-mcp", TenantKind::Cli);
        options.daemon = DaemonMode::Connect;
        let connection = context_api::connect(options).unwrap();
        let reply = connection
            .remote()
            .control(Control::Status {})
            .unwrap();
        serde_json::to_value(reply).unwrap()["status"].clone()
    }

    pub(crate) fn pid(&self) -> u64 {
        self.status()["daemon"]["pid"].as_u64().unwrap()
    }

    pub(crate) fn log(&self) -> String {
        fs::read_to_string(self.path().join(LOG_FILE)).unwrap_or_default()
    }

    pub(crate) fn files(&self) -> Vec<&'static str> {
        [LOCK_FILE, SOCKET_FILE, LOG_FILE]
            .into_iter()
            .filter(|file| self.path().join(file).exists())
            .collect()
    }

    pub(crate) fn wait_until(
        &self,
        what: &str,
        mut condition: impl FnMut(&Self) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !condition(self) {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if !self.running() {
            return;
        }
        let pid = self.pid();
        let mut options =
            ConnectOptions::new(self.path(), "context-mcp", TenantKind::Cli);
        options.daemon = DaemonMode::Connect;
        if let Ok(connection) = context_api::connect(options) {
            let _ = connection.control(Control::Shutdown { force: true });
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while Path::new(&format!("/proc/{pid}")).exists()
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// What a tool call returned.
pub(crate) struct Call {
    /// The first content block, parsed.
    pub(crate) value: Value,
    pub(crate) is_error: bool,
    pub(crate) texts: Vec<String>,
    pub(crate) progress: Vec<Value>,
}

impl Call {
    pub(crate) fn messages(&self) -> Vec<String> {
        self.progress
            .iter()
            .filter_map(|p| p["message"].as_str().map(String::from))
            .collect()
    }
}

pub(crate) struct Pending {
    pub(crate) id: u64,
    pub(crate) token: String,
}

/// A `context-mcp` process on stdio. Every stdout line must be JSON-RPC.
pub(crate) struct Mcp {
    pub(crate) child: Child,
    pub(crate) stdin: Option<ChildStdin>,
    pub(crate) lines: Receiver<Result<Value, String>>,
    /// Messages received while looking for others.
    pub(crate) backlog: VecDeque<Value>,
    pub(crate) next: u64,
}

impl Mcp {
    pub(crate) fn spawn(
        store: &Path,
        args: &[&str],
    ) -> Self {
        Self::spawn_bin(Path::new(BIN), store, args, true)
    }

    pub(crate) fn spawn_bin(
        bin: &Path,
        store: &Path,
        args: &[&str],
        path: bool,
    ) -> Self {
        let mut command = std::process::Command::new(bin);
        for var in [
            "CONTEXT_SERVER",
            "CONTEXT_STORE",
            "CONTEXT_TOKEN",
            "CONTEXT_DAEMON",
            "CONTEXT_DAEMON_TIMEOUT",
        ] {
            command.env_remove(var);
        }
        if !path {
            command.env("PATH", "/nonexistent");
        }
        let mut child = command
            .arg("--store")
            .arg(store)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (send, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let parsed = serde_json::from_str(&line)
                    .map_err(|err| format!("stdout is not JSON ({err}): {line}"));
                if send.send(parsed).is_err() {
                    break;
                }
            }
        });
        let mut mcp = Self {
            child,
            stdin,
            lines,
            backlog: VecDeque::new(),
            next: 1,
        };
        mcp.initialize();
        mcp
    }

    pub(crate) fn write(
        &mut self,
        message: Value,
    ) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    /// Whether a message arrives within `limit`.
    pub(crate) fn answers_within(
        &mut self,
        id: u64,
        limit: Duration,
    ) -> bool {
        let deadline = Instant::now() + limit;
        while let Ok(message) = self.lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            let message = message.unwrap();
            let answer = message["id"].as_u64() == Some(id);
            self.backlog.push_back(message);
            if answer {
                return true;
            }
        }
        false
    }

    pub(crate) fn read(&mut self) -> Value {
        if let Some(message) = self.backlog.pop_front() {
            return message;
        }
        self.lines
            .recv_timeout(Duration::from_secs(60))
            .expect("the MCP server answers")
            .unwrap_or_else(|err| panic!("{err}"))
    }

    pub(crate) fn initialize(&mut self) {
        let id = self.next;
        self.next += 1;
        self.write(json!({
            "jsonrpc": "2.0", "id": id, "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "0"},
            },
        }));
        let reply = self.read();
        assert_eq!(reply["id"], id, "{reply}");
        self.write(
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        );
    }

    pub(crate) fn start(
        &mut self,
        tool: &str,
        arguments: Value,
    ) -> Pending {
        let id = self.next;
        self.next += 1;
        let token = format!("p{id}");
        self.write(json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": arguments,
                "_meta": {"progressToken": token},
            },
        }));
        Pending { id, token }
    }

    pub(crate) fn finish(
        &mut self,
        pending: Pending,
    ) -> Call {
        let mut progress = Vec::new();
        loop {
            let message = self.read();
            if message["method"] == "notifications/progress" {
                if message["params"]["progressToken"] == pending.token {
                    progress.push(message["params"].clone());
                }
                continue;
            }
            if message["id"] != pending.id {
                continue;
            }
            let result = &message["result"];
            assert!(result.is_object(), "protocol error: {message}");
            let texts: Vec<String> = result["content"]
                .as_array()
                .unwrap()
                .iter()
                .map(|block| block["text"].as_str().unwrap().to_string())
                .collect();
            // Progress notifications precede the result on the wire.
            return Call {
                value: serde_json::from_str(&texts[0]).unwrap_or(Value::Null),
                is_error: result["isError"] == true,
                texts,
                progress,
            };
        }
    }

    pub(crate) fn call(
        &mut self,
        tool: &str,
        arguments: Value,
    ) -> Call {
        let pending = self.start(tool, arguments);
        self.finish(pending)
    }

    /// The stdio ends: the server shuts down and exits.
    pub(crate) fn end(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "the MCP server did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) fn read_args(
    graph: &str,
    text: &str,
) -> Value {
    json!({"graph": graph, "texts": [text], "create": true})
}

pub(crate) fn tenant_name(mcp: &Mcp) -> String {
    format!("pid-{}", mcp.child.id())
}

pub(crate) fn kind(call: &Call) -> &str {
    call.value["error"]["kind"].as_str().unwrap_or_default()
}
