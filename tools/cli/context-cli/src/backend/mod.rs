//! How commands reach their graphs: the [`ConnectOptions`] of the CLI for
//! [`context_api::connect`] (in process, the store daemon or a server, plan
//! `20261201_PLAN_CONTEXT_DAEMON.md` §5.9), and the execution of reads on a
//! remote backend (streamed large texts, progress and wait events).

mod remote;
#[cfg(all(test, feature = "server"))]
mod tests;

use context_api::{
    ConnectOptions,
    Lifetime,
    TenantKind,
};

pub(crate) use self::remote::{
    execute_remote,
    read_inputs,
};
use crate::args::Cli;

/// Texts above this size are sent through the streamed read route.
pub const STREAM_THRESHOLD: usize = 1 << 20;

/// The command name in hints.
pub const PROGRAM: &str = "context-cli";

/// Test hooks of debug builds (environment variables).
#[cfg(debug_assertions)]
fn hook(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// The connection options of the CLI: `--daemon`, `--server` (unless
/// `--daemon` is on the command line), `--wait`, `--daemon-timeout`. Files
/// are read by the CLI and sent as text; graph paths are allowed anywhere.
pub fn connect_options(
    cli: &Cli,
    lifetime: Lifetime,
    kind: TenantKind,
) -> ConnectOptions {
    let mut options = ConnectOptions::new(&cli.store, PROGRAM, kind);
    options.daemon = cli.daemon;
    options.server = cli
        .server
        .clone()
        .filter(|url| !url.is_empty() && !cli.daemon_explicit);
    options.token = cli.token.clone().filter(|token| !token.is_empty());
    options.lifetime = lifetime;
    options.local.allow_fs = None;
    options.local.allow_graph_paths = true;
    options.wait = cli.wait;
    options.start_timeout = cli.daemon_timeout;
    options.self_hosts = cfg!(feature = "server");
    #[cfg(debug_assertions)]
    {
        // The binary does not count as a daemon host (tests of the host
        // lookup), the load-time hint threshold, and the expected socket
        // owner.
        if hook("CONTEXT_TEST_NOT_A_DAEMON_HOST").is_some() {
            options.self_hosts = false;
        }
        if let Some(ms) = hook("CONTEXT_TEST_LOAD_HINT_MS").and_then(|ms| ms.parse().ok()) {
            options.load_hint_after = std::time::Duration::from_millis(ms);
        }
        options.expect_uid = hook("CONTEXT_TEST_SOCKET_UID").and_then(|uid| uid.parse().ok());
    }
    options
}
