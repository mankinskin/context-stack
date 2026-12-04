//! Command-line grammar (plan 02 §2.2).

pub mod graph;
pub mod input;
pub mod search;
pub mod show;

use std::{
    ffi::OsString,
    path::PathBuf,
    time::Duration,
};

use clap::{
    Args,
    Parser,
    Subcommand,
    ValueEnum,
    builder::{
        PossibleValuesParser,
        TypedValueParser,
    },
};
use context_api::{
    DaemonMode,
    connect::parse_duration,
};

pub use self::{
    graph::*,
    input::InputArgs,
    search::SearchArgs,
    show::ShowArgs,
};

/// Read text into context graphs, search them and draw them.
#[derive(Debug, Parser)]
#[command(name = "context-cli", version, about, propagate_version = true)]
pub struct Cli {
    /// Graph store directory.
    #[arg(
        long,
        global = true,
        env = "CONTEXT_STORE",
        value_name = "DIR",
        default_value = ".context-engine"
    )]
    pub store: PathBuf,

    /// Run against the server at URL (client mode).
    #[arg(long, global = true, env = "CONTEXT_SERVER", value_name = "URL")]
    pub server: Option<String>,

    /// Bearer token of the server.
    #[arg(
        long,
        global = true,
        env = "CONTEXT_TOKEN",
        hide_env_values = true,
        value_name = "TOKEN"
    )]
    pub token: Option<String>,

    /// Use the store's daemon: off (in process), auto (the daemon if it
    /// runs, else in process), connect (the daemon, which must run), start
    /// (the daemon, started if needed). The default is `auto`, except for
    /// `mcp`, which uses `start`. `--daemon` on the command line wins
    /// over CONTEXT_SERVER; `--server` and `--daemon` exclude each other.
    #[arg(
        long,
        global = true,
        env = "CONTEXT_DAEMON",
        value_name = "MODE",
        default_value = "auto",
        value_parser = PossibleValuesParser::new(DaemonMode::NAMES)
            .map(|mode| mode.parse::<DaemonMode>().expect("a listed mode"))
    )]
    pub daemon: DaemonMode,

    /// Wait up to DURATION for a busy graph (a file lock in process, the
    /// writer queue or an exclusive lease on the daemon) instead of
    /// failing at once, e.g. 30s, 2m.
    #[arg(long, global = true, value_name = "DURATION", value_parser = parse_duration)]
    pub wait: Option<Duration>,

    /// How long to wait for the daemon to start or answer.
    #[arg(
        long,
        global = true,
        env = "CONTEXT_DAEMON_TIMEOUT",
        value_name = "DURATION",
        default_value = "10s",
        value_parser = parse_duration
    )]
    pub daemon_timeout: Duration,

    /// `--daemon` was given on the command line (set after parsing).
    #[arg(skip)]
    pub daemon_explicit: bool,

    /// Output format (`json` = the Response envelope).
    #[arg(long, value_enum, value_name = "FORMAT")]
    pub format: Option<OutputFormat>,

    /// No progress or warnings on stderr.
    #[arg(short, long, global = true)]
    pub quiet: bool,

    #[command(subcommand)]
    pub command: TopCommand,
}

/// The commands of the binary: the graph commands (also the shell's line
/// grammar) and the long-running modes.
#[derive(Debug, Subcommand)]
pub enum TopCommand {
    #[command(flatten)]
    Graph(CliCommand),
    /// Interactive shell (in process, on the store's daemon, or on a server with --server); reads commands line by line when stdin is not a terminal.
    Shell(ShellArgs),
    /// Run the HTTP and WebSocket server.
    #[cfg(feature = "server")]
    Serve(context_http::ServeArgs),
    /// The store's daemon: start, stop, status, run, listeners, tokens.
    #[cfg(unix)]
    Daemon(DaemonArgs),
    /// Take a lease on a graph in the daemon (loads it).
    #[cfg(unix)]
    Lease(LeaseArgs),
    /// Give up this client's lease on a graph.
    #[cfg(unix)]
    Release(GraphNameArgs),
    /// Save and unload a graph in the daemon, releasing its file lock.
    #[cfg(unix)]
    Close(CloseArgs),
    /// Run the MCP server on stdio (in process, or a proxy with --server).
    #[cfg(feature = "mcp")]
    Mcp(McpArgs),
}

#[cfg(unix)]
#[derive(Debug, Args)]
pub struct DaemonArgs {
    #[command(subcommand)]
    pub command: DaemonCommand,
}

#[cfg(unix)]
#[derive(Debug, Subcommand)]
pub enum DaemonCommand {
    /// Start the store's daemon unless it runs (it exits when idle).
    Start(DaemonStartArgs),
    /// Stop the daemon; refused while other clients hold leases or run
    /// requests, unless --force.
    Stop {
        /// Stop anyway, dropping the other clients' leases.
        #[arg(long)]
        force: bool,
    },
    /// The daemon's clients, leases, loaded graphs and queues (`running:
    /// false` when none runs; never starts one).
    Status(OutArgs),
    /// Run the daemon in this process (what `start` spawns): `daemon run
    /// [--foreground] [--idle-exit 15m] …`.
    #[cfg(feature = "server")]
    #[command(disable_help_flag = true)]
    Run {
        /// The flags of `context-http daemon run` (`--help` lists them).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "FLAGS")]
        args: Vec<OsString>,
    },
    /// Open a public TCP listener in the daemon (per-client tokens).
    Listen {
        /// Address to listen on, e.g. 127.0.0.1:8787.
        addr: String,
        /// Allowed CORS origins.
        #[arg(long, value_delimiter = ',', value_name = "ORIGINS")]
        cors: Vec<String>,
    },
    /// Close a public listener.
    Unlisten { addr: String },
    /// Per-client tokens of the daemon's public listeners (kept only in the
    /// daemon's memory, as hashes).
    #[command(subcommand)]
    Token(TokenCommand),
}

/// Store-level settings of a daemon that `daemon start` starts (passed to
/// `daemon run`; a running daemon keeps its own).
#[cfg(unix)]
#[derive(Debug, Args)]
pub struct DaemonStartArgs {
    /// on-read | interval=30s | manual.
    #[arg(long, value_name = "POLICY")]
    pub save: Option<String>,
    /// Implicit leases end after this long without a request.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub lease_idle: Option<Duration>,
    /// An exclusive lease ends after this long without a request.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub exclusive_idle: Option<Duration>,
    /// A graph without leases is unloaded after this long unused.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub graph_idle: Option<Duration>,
    /// The daemon exits after this long without loaded graphs.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub idle_exit: Option<Duration>,
    /// Writes one client may have queued.
    #[arg(long, value_name = "N")]
    pub max_queued: Option<usize>,
    /// Live tenants one token may have (default 64).
    #[arg(long, value_name = "N")]
    pub max_tenants_per_token: Option<u32>,
}

#[cfg(unix)]
impl DaemonStartArgs {
    /// The flags of `daemon run`.
    pub fn to_args(&self) -> Vec<OsString> {
        let millis = |duration: &Duration| format!("{}ms", duration.as_millis());
        let mut args = Vec::new();
        let mut push = |flag: &str, value: Option<String>| {
            if let Some(value) = value {
                args.push(OsString::from(flag));
                args.push(OsString::from(value));
            }
        };
        push("--save", self.save.clone());
        push("--lease-idle", self.lease_idle.as_ref().map(millis));
        push("--exclusive-idle", self.exclusive_idle.as_ref().map(millis));
        push("--graph-idle", self.graph_idle.as_ref().map(millis));
        push("--idle-exit", self.idle_exit.as_ref().map(millis));
        push("--max-queued", self.max_queued.map(|n| n.to_string()));
        push("--max-tenants-per-token", self.max_tenants_per_token.map(|n| n.to_string()));
        args
    }
}

#[cfg(unix)]
#[derive(Debug, Args)]
pub struct LeaseArgs {
    pub graph: String,
    /// An exclusive lease (others get `Busy`, or wait with --wait).
    #[arg(long)]
    pub exclusive: bool,
    /// End the lease after DURATION.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub ttl: Option<Duration>,
    #[command(flatten)]
    pub out: OutArgs,
}

#[cfg(unix)]
#[derive(Debug, Args)]
pub struct GraphNameArgs {
    pub graph: String,
    #[command(flatten)]
    pub out: OutArgs,
}

#[cfg(unix)]
#[derive(Debug, Args)]
pub struct CloseArgs {
    pub graph: String,
    /// Unload without saving unsaved changes.
    #[arg(long)]
    pub no_save: bool,
    /// Take over an exclusive lease that is past its idle time.
    #[arg(long)]
    pub force: bool,
    #[command(flatten)]
    pub out: OutArgs,
}

#[cfg(unix)]
#[derive(Debug, Subcommand)]
pub enum TokenCommand {
    /// Create a token; its value is printed once on stdout.
    Issue {
        /// Name of the client.
        name: String,
        /// What the token allows: query (queries, status, leases), write
        /// (read, create, import, close) and delete.
        #[arg(long, value_enum, value_delimiter = ',', default_value = "query")]
        permissions: Vec<TokenPermissionArg>,
        /// Use this value instead of a generated one.
        #[arg(long, value_name = "VALUE", hide_env_values = true)]
        value: Option<String>,
    },
    /// End the tenants of a token and refuse it from then on.
    Revoke { name: String },
    /// The names and permissions of the tokens (never their values).
    List,
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TokenPermissionArg {
    Query,
    Write,
    Delete,
}

#[derive(Debug, Args)]
pub struct ShellArgs {
    /// Default graph of commands without a graph argument (`use` changes it).
    pub graph: Option<String>,
    /// In process: unload graphs that no command used for DURATION (they
    /// stay loaded by default).
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub graph_idle: Option<Duration>,
}

#[cfg(feature = "mcp")]
#[derive(Debug, Args)]
pub struct McpArgs {
    /// Allow `files` inputs below DIR (this process reads them, in every
    /// mode).
    #[arg(long, value_name = "DIR")]
    pub allow_fs: Option<PathBuf>,
    /// Maximum size of one tool result, e.g. 32768, 64KiB, 1MiB.
    #[arg(long, value_name = "BYTES", value_parser = context_mcp::parse_size, default_value_t = context_mcp::DEFAULT_MAX_OUTPUT)]
    pub max_output: usize,
    /// Register `context_delete_graph` and allow overwriting graphs.
    #[arg(long)]
    pub allow_delete: bool,
    /// Hard vertex cap of `context_render`.
    #[arg(long, value_name = "N", default_value_t = context_mcp::DEFAULT_RENDER_CAP)]
    pub render_cap: usize,
}

/// One line of the shell: a graph command without the program name.
#[derive(Debug, Parser)]
#[command(
    name = "context",
    no_binary_name = true,
    disable_version_flag = true,
    override_usage = "<COMMAND> [ARGS]   (shell: use <GRAPH>, :help, :quit)"
)]
pub struct ShellLine {
    #[command(subcommand)]
    pub command: CliCommand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Text,
    Json,
}

/// `--format text|json` of commands without an own `--format`.
#[derive(Debug, Clone, Copy, Default, Args)]
pub struct OutArgs {
    /// Output format (`json` = the Response envelope).
    #[arg(long = "format", value_enum, value_name = "FORMAT")]
    pub format: Option<OutputFormat>,
}

#[derive(Debug, Subcommand)]
pub enum CliCommand {
    /// Create an empty graph.
    New(NewArgs),
    /// Create a graph from INPUT (new + read + save).
    Create(CreateArgs),
    /// Read INPUT into a graph and save it.
    Read(ReadArgs),
    /// Search a graph for a string.
    Search(SearchArgs),
    /// Draw a graph or a subgraph (ascii, dot, mermaid, json).
    Show(ShowArgs),
    /// Show a vertex (`#index` or text): composition and parents.
    Vertex(VertexArgs),
    /// List the inputs read into a graph.
    Inputs(InputsArgs),
    /// Summary of a graph.
    Info(GraphArgs),
    /// Validate a graph's structure.
    Validate(GraphArgs),
    /// Export a graph (v3 interchange JSON or native .ctx bytes).
    Export(ExportArgs),
    /// Import a graph from a v3 interchange or native .ctx file.
    Import(ImportArgs),
    /// List the graphs in the store.
    List(OutArgs),
    /// Delete a graph.
    Delete(GraphArgs),
}

impl Cli {
    /// The output format: the command's `--format` wins over the one given
    /// before the command.
    pub fn output_format(&self) -> OutputFormat {
        let own = match &self.command {
            TopCommand::Graph(command) => command.own_format(),
            #[cfg(unix)]
            TopCommand::Lease(args) => args.out.format,
            #[cfg(unix)]
            TopCommand::Release(args) => args.out.format,
            #[cfg(unix)]
            TopCommand::Close(args) => args.out.format,
            #[cfg(unix)]
            TopCommand::Daemon(DaemonArgs {
                command: DaemonCommand::Status(out),
            }) => out.format,
            _ => None,
        };
        own.or(self.format).unwrap_or(OutputFormat::Text)
    }
}

impl CliCommand {
    /// The command's own `--format`.
    pub fn own_format(&self) -> Option<OutputFormat> {
        match self {
            CliCommand::New(a) => a.out.format,
            CliCommand::Create(a) => a.out.format,
            CliCommand::Read(a) => a.out.format,
            CliCommand::Search(a) => a.out.format,
            CliCommand::Vertex(a) => a.out.format,
            CliCommand::Inputs(a) => a.out.format,
            CliCommand::Info(a)
            | CliCommand::Validate(a)
            | CliCommand::Delete(a) => a.out.format,
            CliCommand::Import(a) => a.out.format,
            CliCommand::List(a) => a.format,
            CliCommand::Show(_) | CliCommand::Export(_) => None,
        }
    }

    /// The command name, selecting the text renderer.
    pub fn name(&self) -> &'static str {
        match self {
            CliCommand::New(_) => "new",
            CliCommand::Create(_) => "create",
            CliCommand::Read(_) => "read",
            CliCommand::Search(_) => "search",
            CliCommand::Show(_) => "show",
            CliCommand::Vertex(_) => "vertex",
            CliCommand::Inputs(_) => "inputs",
            CliCommand::Info(_) => "info",
            CliCommand::Validate(_) => "validate",
            CliCommand::Export(_) => "export",
            CliCommand::Import(_) => "import",
            CliCommand::List(_) => "list",
            CliCommand::Delete(_) => "delete",
        }
    }
}
