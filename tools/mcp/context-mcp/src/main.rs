//! `context-mcp` — MCP server for context-engine graphs over stdio.
//!
//! stdout is reserved for MCP JSON-RPC; all logs go to stderr.

use std::{
    path::PathBuf,
    time::Duration,
};

use clap::{
    Parser,
    builder::{
        PossibleValuesParser,
        TypedValueParser,
    },
};
use context_api::{
    DaemonMode,
    connect::parse_duration,
};
use context_mcp::{
    DEFAULT_MAX_OUTPUT,
    DEFAULT_RENDER_CAP,
    McpConfig,
    parse_size,
};

#[derive(Debug, Parser)]
#[command(
    name = "context-mcp",
    version,
    about = "MCP server for context-engine graphs (stdio), a client of the store daemon"
)]
struct Args {
    /// Directory of the graph store.
    #[arg(long, env = "CONTEXT_STORE", default_value = ".context-engine")]
    store: PathBuf,
    /// Use the store's daemon: `start` (the default) connects on the first
    /// graph tool call and starts it if none runs, `connect` needs a running
    /// one.
    #[arg(
        long,
        env = "CONTEXT_DAEMON",
        value_name = "MODE",
        default_value = "start",
        value_parser = PossibleValuesParser::new(DaemonMode::NAMES)
            .map(|mode| mode.parse::<DaemonMode>().expect("a listed mode"))
    )]
    daemon: DaemonMode,
    /// How long the first call waits for a daemon to start or answer.
    #[arg(
        long,
        env = "CONTEXT_DAEMON_TIMEOUT",
        value_name = "DURATION",
        default_value = "10s",
        value_parser = parse_duration
    )]
    daemon_timeout: Duration,
    /// Read `files` inputs below this directory (this server reads them and
    /// sends their text).
    #[arg(long, value_name = "DIR")]
    allow_fs: Option<PathBuf>,
    /// Maximum size of one tool result, e.g. 32768, 64KiB, 1MiB.
    #[arg(long, value_name = "BYTES", value_parser = parse_size, default_value_t = DEFAULT_MAX_OUTPUT)]
    max_output: usize,
    /// Register `context_delete_graph` and allow overwriting graphs.
    #[arg(long)]
    allow_delete: bool,
    /// Hard vertex cap of `context_render`.
    #[arg(long, value_name = "N", default_value_t = DEFAULT_RENDER_CAP)]
    render_cap: usize,
}

#[tokio::main]
async fn main() {
    let config = context_telemetry::load(
        context_telemetry::Profile::Client,
        &context_telemetry::Locations::default(),
        context_telemetry::Overrides {
            console_default: Some("context_mcp=info,warn".to_owned()),
            ..Default::default()
        },
    );
    let _telemetry = context_telemetry::init(config).unwrap_or_else(|err| {
        eprintln!("context-mcp: {err}");
        std::process::exit(1);
    });

    let args = Args::parse();
    let config = McpConfig {
        store_dir: args.store,
        daemon: args.daemon,
        start_timeout: args.daemon_timeout,
        tenant_name: None,
        allow_fs: args.allow_fs,
        max_output: args.max_output,
        allow_delete: args.allow_delete,
        render_cap: Some(args.render_cap),
    };
    if let Err(err) = context_mcp::run_stdio(config).await {
        eprintln!("context-mcp: {err}");
        std::process::exit(1);
    }
}
