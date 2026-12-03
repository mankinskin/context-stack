//! `context-cli mcp`: the MCP server on stdio, a client of the store daemon
//! (`--daemon`, default `start`), or a proxy of an explicit server
//! (`--server`).

use context_api::{
    DaemonMode,
    Lifetime,
    TenantKind,
};
use context_mcp::{
    ContextServer,
    McpConfig,
};

use crate::{
    args::{
        Cli,
        McpArgs,
    },
    backend,
    runtime,
};

/// `--server` (unless `--daemon` is on the command line) makes a proxy;
/// otherwise the server connects to the store daemon lazily, by `--daemon`
/// (default `start`, not the `auto` of the other commands: agent chats share
/// one loaded graph), exactly as the `context-mcp` binary does.
pub fn run(
    cli: &Cli,
    args: &McpArgs,
) -> u8 {
    runtime::init_logging("context_mcp=info");
    let explicit = cli.daemon_explicit || std::env::var_os("CONTEXT_DAEMON").is_some();
    let config = McpConfig {
        store_dir: cli.store.clone(),
        daemon: if explicit { cli.daemon } else { DaemonMode::Start },
        start_timeout: cli.daemon_timeout,
        tenant_name: None,
        allow_fs: args.allow_fs.clone(),
        max_output: args.max_output,
        allow_delete: args.allow_delete,
        render_cap: Some(args.render_cap),
    };
    let options = backend::connect_options(cli, Lifetime::LongLived, TenantKind::Mcp);
    let server = if options.server.is_some() {
        let connection = match context_api::connect(options) {
            Ok(connection) => connection,
            Err(err) => {
                eprintln!("error: {err}");
                return crate::error::EXIT_COMMAND;
            },
        };
        let remote = connection.remote().expect("a server connection");
        if let Err(err) = remote.health() {
            eprintln!("warning: {}", err.message);
        }
        eprintln!(
            "context-cli mcp: proxy mode, forwarding to {}",
            remote.url()
        );
        ContextServer::with_backend(connection.backend(), config)
    } else {
        ContextServer::new(config)
    };
    runtime::block_on(context_mcp::serve_stdio(server))
}
