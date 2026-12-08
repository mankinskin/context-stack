//! How commands reach their graphs: the [`ConnectOptions`] of the CLI for
//! [`context_api::connect`] (the store daemon or a server, plan
//! `20261201_PLAN_CONTEXT_DAEMON.md` §5.9), and the execution of reads on a
//! remote backend (one request per read, large ones with a framed body;
//! progress and wait events).

mod remote;
#[cfg(all(test, unix))]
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

/// Reads whose texts together are above this size are sent as one framed
/// body to the read route.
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
/// are read by the CLI and sent as text.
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
    options.wait = cli.wait;
    options.start_timeout = cli.daemon_timeout;
    #[cfg(debug_assertions)]
    {
        // The expected socket owner.
        options.expect_uid = hook("CONTEXT_TEST_SOCKET_UID").and_then(|uid| uid.parse().ok());
    }
    options
}
