//! `context-mcp` as a client of the store daemon (daemon plan task D5, §8):
//! the real binary on stdio, driven by a raw JSON-RPC client, against a
//! `context-http` daemon that it starts next to itself.

#![cfg(unix)]

use std::{
    collections::VecDeque,
    fs,
    io::{
        BufRead,
        BufReader,
        Write,
    },
    os::unix::fs::PermissionsExt,
    path::{
        Path,
        PathBuf,
    },
    process::{
        Child,
        ChildStdin,
        Stdio,
    },
    sync::{
        Once,
        mpsc::{
            Receiver,
            channel,
        },
    },
    time::{
        Duration,
        Instant,
    },
};

use context_api::{
    ConnectOptions,
    Control,
    DaemonMode,
    TenantKind,
    connect::daemon_running,
    daemon::{
        LOCK_FILE,
        LOG_FILE,
        SOCKET_FILE,
    },
};
use serde_json::{
    Value,
    json,
};

const BIN: &str = env!("CARGO_BIN_EXE_context-mcp");

fn bin_dir() -> PathBuf {
    Path::new(BIN).parent().unwrap().to_path_buf()
}

/// The daemon host the MCP binary starts is `context-http` next to it.
fn ensure_host() {
    static BUILT: Once = Once::new();
    BUILT.call_once(|| {
        if bin_dir().join("context-http").exists() {
            return;
        }
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let status = std::process::Command::new(cargo)
            .args(["build", "-p", "context-http"])
            .status()
            .unwrap();
        assert!(status.success(), "building context-http");
    });
}

/// A private store directory (the daemon refuses one others can write to).
struct Store {
    dir: tempfile::TempDir,
}

impl Store {
    fn new() -> Self {
        ensure_host();
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))
            .unwrap();
        Self { dir }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn running(&self) -> bool {
        daemon_running(self.path()).unwrap_or(false)
    }

    /// `status` of the daemon, through an anonymous connection.
    fn status(&self) -> Value {
        let mut options =
            ConnectOptions::new(self.path(), "context-mcp", TenantKind::Cli);
        options.daemon = DaemonMode::Connect;
        let connection = context_api::connect(options).unwrap();
        let reply = connection
            .remote()
            .unwrap()
            .control(Control::Status {})
            .unwrap();
        serde_json::to_value(reply).unwrap()["status"].clone()
    }

    fn pid(&self) -> u64 {
        self.status()["daemon"]["pid"].as_u64().unwrap()
    }

    fn log(&self) -> String {
        fs::read_to_string(self.path().join(LOG_FILE)).unwrap_or_default()
    }

    fn files(&self) -> Vec<&'static str> {
        [LOCK_FILE, SOCKET_FILE, LOG_FILE]
            .into_iter()
            .filter(|file| self.path().join(file).exists())
            .collect()
    }

    fn wait_until(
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
        if let Ok(connection) = context_api::connect(options)
            && let Some(remote) = connection.remote()
        {
            let _ = remote.control(Control::Shutdown { force: true });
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
struct Call {
    /// The first content block, parsed.
    value: Value,
    is_error: bool,
    texts: Vec<String>,
    progress: Vec<Value>,
}

impl Call {
    fn messages(&self) -> Vec<String> {
        self.progress
            .iter()
            .filter_map(|p| p["message"].as_str().map(String::from))
            .collect()
    }
}

struct Pending {
    id: u64,
    token: String,
}

/// A `context-mcp` process on stdio. Every stdout line must be JSON-RPC.
struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Result<Value, String>>,
    /// Messages received while looking for others.
    backlog: VecDeque<Value>,
    next: u64,
}

impl Mcp {
    fn spawn(
        store: &Path,
        args: &[&str],
    ) -> Self {
        Self::spawn_bin(Path::new(BIN), store, args, true)
    }

    fn spawn_bin(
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

    fn write(
        &mut self,
        message: Value,
    ) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    /// Whether a message arrives within `limit`.
    fn answers_within(
        &mut self,
        limit: Duration,
    ) -> bool {
        match self.lines.recv_timeout(limit) {
            Ok(message) => {
                self.backlog.push_back(message.unwrap());
                true
            },
            Err(_) => false,
        }
    }

    fn read(&mut self) -> Value {
        if let Some(message) = self.backlog.pop_front() {
            return message;
        }
        self.lines
            .recv_timeout(Duration::from_secs(60))
            .expect("the MCP server answers")
            .unwrap_or_else(|err| panic!("{err}"))
    }

    fn initialize(&mut self) {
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

    fn start(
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

    fn finish(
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

    fn call(
        &mut self,
        tool: &str,
        arguments: Value,
    ) -> Call {
        let pending = self.start(tool, arguments);
        self.finish(pending)
    }

    /// The stdio ends: the server shuts down and exits.
    fn end(mut self) {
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

/// A text of `len` chars that takes a while to read.
fn words(len: usize) -> String {
    let words = [
        "alpha", "beta", "gamma", "delta", "eps", "zeta", "eta", "theta",
        "iota", "kappa",
    ];
    let mut seed: u64 = 7;
    let mut text = String::new();
    while text.len() < len {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        text.push_str(words[(seed >> 33) as usize % words.len()]);
        text.push(' ');
    }
    text.truncate(len);
    text
}

fn read_args(
    graph: &str,
    text: &str,
) -> Value {
    json!({"graph": graph, "texts": [text], "create": true})
}

fn tenant_name(mcp: &Mcp) -> String {
    format!("pid-{}", mcp.child.id())
}

fn kind(call: &Call) -> &str {
    call.value["error"]["kind"].as_str().unwrap_or_default()
}

#[test]
fn nothing_starts_until_the_first_graph_call_which_starts_the_daemon() {
    let store = Store::new();
    let mut mcp = Mcp::spawn(store.path(), &[]);
    assert!(store.files().is_empty(), "{:?}", store.files());

    // Tools that need no graph start nothing; `status` reports a cold store.
    let help = mcp.call("context_help", json!({}));
    assert!(!help.is_error);
    let cold = mcp.call("context_daemon", json!({"action": "status"}));
    assert!(!cold.is_error, "{:?}", cold.texts);
    assert_eq!(cold.value["ok"]["daemon"]["running"], false);
    assert_eq!(cold.value["ok"]["daemon"]["mode"], "start");
    assert!(store.files().is_empty(), "{:?}", store.files());

    // The first graph call starts the daemon and reports progress; every
    // stdout line was JSON-RPC (the reader would have failed otherwise).
    let read = mcp.call("context_read", read_args("g", &words(300)));
    assert!(!read.is_error, "{:?}", read.texts);
    assert!(!read.progress.is_empty(), "no progress");
    assert!(store.running());
    assert_eq!(store.log().matches("daemon listening").count(), 1);
    let warm = mcp.call("context_daemon", json!({"action": "status"}));
    assert_eq!(warm.value["ok"]["daemon"]["running"], true);
    assert_eq!(warm.value["ok"]["daemon"]["connected"], true);
    let pid = store.pid();

    // The daemon outlives the MCP process.
    mcp.end();
    assert!(store.running());
    assert_eq!(store.pid(), pid);
}

#[test]
fn a_killed_daemon_is_started_again_and_the_client_registers_again() {
    let store = Store::new();
    let mut mcp = Mcp::spawn(store.path(), &[]);
    assert!(!mcp.call("context_read", read_args("g", "abcabca")).is_error);
    let first = store.pid();

    let status = std::process::Command::new("kill")
        .args(["-9", &first.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    store.wait_until("the daemon is gone", |store| !store.running());

    let search = mcp.call("context_search", json!({"graph": "g", "query": "bca"}));
    assert!(!search.is_error, "{:?}", search.texts);
    assert!(store.running());
    assert_ne!(store.pid(), first);
    let tenants = store.status()["tenants"].clone();
    assert!(
        tenants
            .as_array()
            .unwrap()
            .iter()
            .any(|tenant| tenant["name"] == tenant_name(&mcp).as_str()),
        "{tenants}"
    );
}

#[test]
fn simultaneous_first_calls_start_one_daemon() {
    let store = Store::new();
    let mut servers: Vec<Mcp> =
        (0..2).map(|_| Mcp::spawn(store.path(), &[])).collect();
    let pending: Vec<Pending> = servers
        .iter_mut()
        .enumerate()
        .map(|(i, mcp)| {
            mcp.start("context_read", read_args(&format!("g{i}"), "abcabca"))
        })
        .collect();
    for (mcp, pending) in servers.iter_mut().zip(pending) {
        let call = mcp.finish(pending);
        assert!(!call.is_error, "{:?}", call.texts);
    }
    assert_eq!(store.log().matches("daemon listening").count(), 1);
    assert_eq!(store.status()["tenants"].as_array().unwrap().len(), 2);
}

#[test]
fn there_is_no_daemon_subcommand_and_no_dependency_on_context_http() {
    let output = std::process::Command::new(BIN)
        .args(["daemon", "run"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let tree = std::process::Command::new(cargo)
        .args(["tree", "-p", "context-mcp", "-e", "normal", "--offline"])
        .output()
        .unwrap();
    let tree = String::from_utf8_lossy(&tree.stdout);
    assert!(tree.contains("context-api"), "{tree}");
    assert!(!tree.contains("context-http"), "{tree}");
}

#[test]
fn servers_share_one_daemon_and_a_read_is_visible_to_the_other() {
    let store = Store::new();
    let mut a = Mcp::spawn(store.path(), &[]);
    let mut b = Mcp::spawn(store.path(), &[]);
    assert!(!a.call("context_read", read_args("g", "hello world")).is_error);
    let search = b.call("context_search", json!({"graph": "g", "query": "wor"}));
    assert!(!search.is_error, "{:?}", search.texts);
    assert!(search.texts[0].contains("in_host"), "{:?}", search.texts);
    let status = store.status();
    assert_eq!(status["tenants"].as_array().unwrap().len(), 2);
    let graphs = status["graphs"].as_array().unwrap();
    assert_eq!(graphs.len(), 1);
    assert_eq!(graphs[0]["loaded"], true);
    assert_eq!(graphs[0]["leases"].as_array().unwrap().len(), 2);
}

#[test]
fn read_progress_reaches_its_reader_and_a_queued_read_reports_the_wait() {
    let store = Store::new();
    let mut a = Mcp::spawn(store.path(), &[]);
    let mut b = Mcp::spawn(store.path(), &[]);
    assert!(!a.call("context_create_graph", json!({"graph": "g", "texts": []})).is_error);
    let first = a.start("context_read", read_args("g", &words(5000)));
    store.wait_until("A's read runs", |store| {
        !store.status()["graphs"][0]["running"].is_null()
    });
    let second = b.start("context_read", read_args("g", "xyzzy"));
    let second = b.finish(second);
    let first = a.finish(first);
    assert!(!first.is_error, "{:?}", first.texts);
    assert!(!second.is_error, "{:?}", second.texts);

    // A's own progress: its read only (5000 chars and the saving unit).
    assert!(!first.progress.is_empty());
    assert!(
        first.progress.iter().all(|p| p["total"] == 5001.0),
        "{:?}",
        first.progress
    );
    assert!(first.messages().iter().all(|m| !m.starts_with("waiting for")));

    // B waited behind A's read: with an estimate once A's rate is known,
    // and without one before.
    let holder = format!("write by mcp:{}", tenant_name(&a));
    let waits: Vec<String> = second
        .messages()
        .into_iter()
        .filter(|m| m.starts_with("waiting for g: "))
        .collect();
    assert!(waits.iter().all(|m| m.contains(&holder)), "{waits:?}");
    assert!(
        waits
            .iter()
            .any(|m| m.ends_with(", 1 ahead") && !m.contains(" left)")),
        "a wait without an estimate: {:?}",
        second.messages()
    );
    assert!(
        waits.iter().any(|m| m.contains(" left), 1 ahead")),
        "a wait with an estimate: {:?}",
        second.messages()
    );
    assert!(second.progress.iter().all(|p| p["total"] != 5001.0));
}

#[test]
fn unloading_waits_for_the_other_servers_running_request() {
    let store = Store::new();
    let mut a = Mcp::spawn(store.path(), &[]);
    let mut b = Mcp::spawn(store.path(), &[]);
    assert!(!a.call("context_read", read_args("g", "abcabca")).is_error);
    assert!(!b.call("context_search", json!({"graph": "g", "query": "bca"})).is_error);

    let running = b.start("context_read", read_args("g", &words(5000)));
    store.wait_until("B's read runs", |store| {
        !store.status()["graphs"][0]["running"].is_null()
    });
    let close = a.start("context_close_graph", json!({"graph": "g", "unload": true}));
    // The close is still waiting while B's read runs.
    assert!(!a.answers_within(Duration::from_millis(500)));
    assert!(!store.status()["graphs"][0]["running"].is_null());
    let read = b.finish(running);
    assert!(!read.is_error, "{:?}", read.texts);
    let close = a.finish(close);
    assert!(!close.is_error, "{:?}", close.texts);
    assert!(store.status()["graphs"].as_array().unwrap().is_empty());
    // B's read was saved before the unload: using the graph loads it again.
    let again = a.call("context_search", json!({"graph": "g", "query": "alpha"}));
    assert!(!again.is_error, "{:?}", again.texts);
}

#[test]
fn files_are_read_by_the_server_under_its_own_allow_fs() {
    let store = Store::new();
    let root = tempfile::tempdir().unwrap();
    let allowed = root.path().join("allowed");
    fs::create_dir(&allowed).unwrap();
    fs::write(allowed.join("in.txt"), "inside the root").unwrap();
    fs::write(root.path().join("out.txt"), "outside the root").unwrap();
    let allow = allowed.to_str().unwrap();

    // A daemon exists before; it reads no files for anyone.
    let mut open = Mcp::spawn(store.path(), &[]);
    assert!(!open.call("context_read", read_args("other", "abcabca")).is_error);
    let mut mcp = Mcp::spawn(store.path(), &["--allow-fs", allow]);
    let outside = mcp.call(
        "context_read",
        json!({"graph": "g", "files": [root.path().join("out.txt")], "create": true}),
    );
    assert!(outside.is_error);
    assert_eq!(kind(&outside), "forbidden", "{:?}", outside.texts);
    let traversal = mcp.call(
        "context_read",
        json!({"graph": "g", "files": ["../out.txt"], "create": true}),
    );
    assert!(traversal.is_error);
    assert_eq!(kind(&traversal), "forbidden", "{:?}", traversal.texts);

    let inside = mcp.call(
        "context_read",
        json!({"graph": "g", "files": ["in.txt"], "create": true}),
    );
    assert!(!inside.is_error, "{:?}", inside.texts);
    let found = mcp.call("context_search", json!({"graph": "g", "query": "inside"}));
    assert!(found.texts[0].contains("in_host"), "{:?}", found.texts);
    let hidden = mcp.call("context_search", json!({"graph": "g", "query": "outside"}));
    assert!(!hidden.texts[0].contains("in_host"), "{:?}", hidden.texts);

    // Without --allow-fs no file is read at all.
    let none = open.call(
        "context_read",
        json!({"graph": "g", "files": [allowed.join("in.txt")]}),
    );
    assert!(none.is_error);
    assert_eq!(kind(&none), "forbidden", "{:?}", none.texts);
}

#[test]
fn a_daemon_that_cannot_start_is_an_error_result_and_the_server_keeps_serving() {
    let store = Store::new();
    // A copy of the binary with no `context-http` next to it, and no PATH.
    let lone = tempfile::tempdir_in(bin_dir().parent().unwrap()).unwrap();
    let copy = lone.path().join("context-mcp");
    if fs::hard_link(BIN, &copy).is_err() {
        fs::copy(BIN, &copy).unwrap();
    }
    let mut mcp = Mcp::spawn_bin(&copy, store.path(), &[], false);
    for _ in 0..2 {
        let call = mcp.call("context_read", read_args("g", "abcabca"));
        assert!(call.is_error);
        assert_eq!(kind(&call), "daemon_unavailable", "{:?}", call.texts);
        let hints = call.value["error"]["hints"].to_string();
        assert!(hints.contains("context-http"), "{hints}");
        assert!(hints.contains("--daemon"), "{hints}");
        // `hint` copies `hints[0]` on the wire; the model gets it once.
        assert!(call.value["error"].get("hint").is_none(), "{:?}", call.texts);
    }
    // Still serving; nothing was loaded or created in this process.
    assert!(!mcp.call("context_help", json!({})).is_error);
    assert!(!store.path().join("g.ctx").exists());
    assert!(!store.running());
}

#[test]
fn connect_without_a_daemon_is_an_error_and_starts_nothing() {
    let store = Store::new();
    let mut mcp = Mcp::spawn(store.path(), &["--daemon", "connect"]);
    let call = mcp.call("context_search", json!({"graph": "g", "query": "a"}));
    assert!(call.is_error);
    assert_eq!(kind(&call), "daemon_unavailable", "{:?}", call.texts);
    assert!(!store.running());
    assert!(store.files().is_empty(), "{:?}", store.files());
    assert!(!mcp.call("context_help", json!({})).is_error);
}

#[test]
fn start_after_a_stop_starts_a_daemon_in_auto_and_connect_mode() {
    for mode in ["auto", "connect"] {
        let store = Store::new();
        // Another server starts the daemon; this one attaches to it in `mode`.
        let mut starter = Mcp::spawn(store.path(), &[]);
        assert!(!starter.call("context_read", read_args("g", "abcabca")).is_error);
        let mut mcp = Mcp::spawn(store.path(), &["--daemon", mode]);
        let attached = mcp.call("context_search", json!({"graph": "g", "query": "bca"}));
        assert!(!attached.is_error, "{mode}: {:?}", attached.texts);
        let status = mcp.call("context_daemon", json!({"action": "status"}));
        assert_eq!(status.value["ok"]["daemon"]["connected"], true, "{mode}");
        let first = store.pid();
        starter.end();

        let stopped = mcp.call("context_daemon", json!({"action": "stop"}));
        assert!(!stopped.is_error, "{mode}: {:?}", stopped.texts);
        assert!(!store.running(), "{mode}");

        let again = mcp.call("context_daemon", json!({"action": "start"}));
        assert!(!again.is_error, "{mode}: {:?}", again.texts);
        assert!(store.running(), "{mode}");
        assert_ne!(store.pid(), first, "{mode}");
        let status = mcp.call("context_daemon", json!({"action": "status"}));
        assert_eq!(status.value["ok"]["daemon"]["running"], true, "{mode}");
        assert_eq!(status.value["ok"]["daemon"]["connected"], true, "{mode}");
        let search = mcp.call("context_search", json!({"graph": "g", "query": "bca"}));
        assert!(!search.is_error, "{mode}: {:?}", search.texts);
    }
}

#[test]
fn a_stopped_daemon_is_not_connected_until_the_next_call() {
    let store = Store::new();
    let mut mcp = Mcp::spawn(store.path(), &[]);
    assert!(!mcp.call("context_read", read_args("g", "abcabca")).is_error);
    let report = |mcp: &mut Mcp| mcp.call("context_daemon", json!({"action": "status"})).value["ok"]["daemon"].clone();
    assert_eq!(report(&mut mcp)["connected"], true);

    let stopped = mcp.call("context_daemon", json!({"action": "stop"}));
    assert_eq!(stopped.value["ok"]["daemon"]["running"], false, "{:?}", stopped.texts);
    assert_eq!(stopped.value["ok"]["daemon"]["connected"], false, "{:?}", stopped.texts);
    let status = report(&mut mcp);
    assert_eq!((&status["running"], &status["connected"]), (&json!(false), &json!(false)));

    assert!(!mcp.call("context_search", json!({"graph": "g", "query": "bca"})).is_error);
    let status = report(&mut mcp);
    assert_eq!((&status["running"], &status["connected"]), (&json!(true), &json!(true)));
}

#[test]
fn ending_stdio_releases_the_servers_leases() {
    let store = Store::new();
    let mut a = Mcp::spawn(store.path(), &[]);
    let mut b = Mcp::spawn(store.path(), &[]);
    assert!(!a.call("context_read", read_args("g", "abcabca")).is_error);
    let open = a.call("context_open_graph", json!({"graph": "g"}));
    assert!(!open.is_error, "{:?}", open.texts);
    assert!(!b.call("context_search", json!({"graph": "g", "query": "bca"})).is_error);
    let name = tenant_name(&a);
    let holds = |store: &Store| {
        store.status()["graphs"][0]["leases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|lease| lease["name"] == name.as_str())
    };
    assert!(holds(&store));

    a.end();
    store.wait_until("A's lease is released", |store| !holds(store));
    assert!(!b.call("context_search", json!({"graph": "g", "query": "bca"})).is_error);
}

#[test]
fn ending_stdio_ends_the_servers_tenant_at_once() {
    let store = Store::new();
    let mut a = Mcp::spawn(store.path(), &[]);
    let mut b = Mcp::spawn(store.path(), &[]);
    assert!(!a.call("context_read", read_args("g", "abcabca")).is_error);
    assert!(!b.call("context_search", json!({"graph": "g", "query": "bca"})).is_error);
    let (a_name, b_name) = (tenant_name(&a), tenant_name(&b));
    let listed = |store: &Store, name: &str| {
        store.status()["tenants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tenant| tenant["name"] == name)
    };
    assert!(listed(&store, &a_name) && listed(&store, &b_name));

    a.end();
    store.wait_until("A's tenant is gone", |store| !listed(store, &a_name));
    assert!(listed(&store, &b_name));
}
