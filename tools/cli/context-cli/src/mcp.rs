//! `context-cli mcp`: the MCP server on stdio, in process or as a proxy of
//! a running server (`--server`).

use context_api::{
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
/// otherwise the tools run in process. The daemon modes of MCP are task D5
/// of the daemon plan.
pub fn run(
    cli: &Cli,
    args: &McpArgs,
) -> u8 {
    runtime::init_logging("context_mcp=info");
    let config = McpConfig {
        store_dir: cli.store.clone(),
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
