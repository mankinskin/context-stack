//! `context-cli serve`: the context-http server.

use context_http::ServeArgs;

use crate::runtime;

/// Serve until Ctrl-C or SIGTERM; dirty graphs are saved on shutdown.
pub fn run(args: ServeArgs) -> u8 {
    runtime::init_logging("info");
    runtime::block_on(context_http::serve(args.into_config(), context_http::shutdown_signal()))
}
