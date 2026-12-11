//! The configuration of a store daemon and its command line flags.

use std::{
    path::PathBuf,
    time::Duration,
};

use context_api::{
    connect::parse_duration,
    daemon::BinaryIdentity,
};
use context_daemon::HostTiming;

use crate::{
    args::{
        parse_save,
        parse_size,
        SaveArg,
    },
    ServerConfig,
    DEFAULT_KEEPALIVE,
    DEFAULT_MAX_BODY,
    DEFAULT_MAX_READ_TOTAL,
    DEFAULT_RENDER_CAP,
};

/// Default `--idle-exit`.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(15 * 60);
/// Default `--max-queued`.
pub const DEFAULT_MAX_QUEUED: usize = 4;
/// Default `--max-tenants-per-token`.
pub const DEFAULT_MAX_TENANTS_PER_TOKEN: u32 = 64;

/// Configuration of a store daemon.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    /// Directory of `<name>.ctx` graphs; created if missing.
    pub store_dir: PathBuf,
    pub save: SaveArg,
    /// `lease-idle`, `exclusive-idle`, `graph-idle` and the host's wait
    /// intervals.
    pub timing: HostTiming,
    /// Exit after this long without loaded graphs and running requests.
    pub idle_exit: Duration,
    /// WebSocket ping interval (15 s; shortened by tests).
    pub keepalive: Duration,
    /// Writes one tenant may have queued; the next one gets `Busy`.
    pub max_queued_per_tenant: usize,
    /// Live tenants one token may have (the socket is not limited).
    pub max_tenants_per_token: u32,
    /// Request body limit in bytes.
    pub max_body: usize,
    /// Limit of all inputs of one framed read together, in bytes.
    pub max_read_total: usize,
    /// Hard vertex cap of render/export.
    pub render_cap: Option<usize>,
    /// Frontend served by public listeners for paths outside `/v1`.
    pub static_dir: Option<PathBuf>,
    /// `$XDG_RUNTIME_DIR`: the socket directory when `<store>/.daemon.sock`
    /// is too long for a socket address.
    pub runtime_dir: Option<PathBuf>,
    /// Test hook: treat every connection as coming from this uid instead
    /// of the peer's (`SO_PEERCRED`).
    #[doc(hidden)]
    pub forge_peer_uid: Option<u32>,
    /// Test hook: report this protocol version (`hello`, `/v1/health`,
    /// `status`) and accept only it in `hello`, so clients meet a daemon of
    /// another protocol while the protocol stays at 1.
    #[doc(hidden)]
    pub report_protocol: Option<u32>,
    /// Test hook: watch this file for replacement instead of the daemon's
    /// executable.
    #[doc(hidden)]
    pub binary: Option<BinaryIdentity>,
    /// Test hook: the base of the `context-engine-<uid>` fallback socket
    /// directory (default `/tmp`).
    #[doc(hidden)]
    pub fallback_dir: Option<PathBuf>,
}

impl DaemonConfig {
    /// Defaults, with the runtime directory from `$XDG_RUNTIME_DIR`.
    pub fn new(store_dir: impl Into<PathBuf>) -> Self {
        Self {
            store_dir: store_dir.into(),
            save: SaveArg::OnRead,
            timing: HostTiming::default(),
            idle_exit: DEFAULT_IDLE_EXIT,
            keepalive: DEFAULT_KEEPALIVE,
            max_queued_per_tenant: DEFAULT_MAX_QUEUED,
            max_tenants_per_token: DEFAULT_MAX_TENANTS_PER_TOKEN,
            max_body: DEFAULT_MAX_BODY,
            max_read_total: DEFAULT_MAX_READ_TOTAL,
            render_cap: Some(DEFAULT_RENDER_CAP),
            static_dir: None,
            runtime_dir: std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
            forge_peer_uid: None,
            report_protocol: None,
            binary: None,
            fallback_dir: None,
        }
    }

    /// The daemon of `serve`: its limits, save policy and frontend.
    pub(crate) fn from_server(server: &ServerConfig) -> Self {
        let mut config = Self::new(&server.store_dir);
        config.save = server.save.unwrap_or(SaveArg::OnRead);
        config.max_body = server.max_body;
        config.max_read_total = server.max_read_total;
        config.render_cap = server.render_cap;
        config.keepalive = server.keepalive;
        config.max_tenants_per_token = server.max_tenants_per_token.unwrap_or(DEFAULT_MAX_TENANTS_PER_TOKEN);
        config.static_dir = server.static_dir.clone();
        if let Some((runtime, tmp)) = &server.socket_dirs {
            config.runtime_dir = runtime.clone();
            config.fallback_dir = Some(tmp.clone());
        }
        config
    }

    pub(super) fn server_config(&self) -> ServerConfig {
        let mut config = ServerConfig::new(&self.store_dir);
        config.save = Some(self.save);
        config.static_dir = self.static_dir.clone();
        config.max_body = self.max_body;
        config.max_read_total = self.max_read_total;
        config.render_cap = self.render_cap;
        config.keepalive = self.keepalive;
        config
    }
}

/// Flags of `daemon run`.
#[derive(Debug, Clone, clap::Args)]
pub struct DaemonArgs {
    /// Graph store directory.
    #[arg(
        long,
        value_name = "DIR",
        env = "CONTEXT_STORE",
        default_value = ".context-engine"
    )]
    pub store: PathBuf,

    /// on-read | interval=30s | manual. Graphs are also saved before they
    /// are unloaded and when the daemon exits.
    #[arg(long, value_name = "POLICY", default_value = "on-read", value_parser = parse_save)]
    pub save: SaveArg,

    /// Implicit leases, and tenants without an event channel, end after
    /// this long without a request.
    #[arg(long, value_name = "DURATION", default_value = "10m", value_parser = parse_duration)]
    pub lease_idle: Duration,

    /// An exclusive lease ends after this long without a request from its
    /// holder.
    #[arg(long, value_name = "DURATION", default_value = "5m", value_parser = parse_duration)]
    pub exclusive_idle: Duration,

    /// A graph without leases is saved and unloaded after this long unused.
    #[arg(long, value_name = "DURATION", default_value = "10m", value_parser = parse_duration)]
    pub graph_idle: Duration,

    /// Exit after this long without loaded graphs and running requests.
    #[arg(long, value_name = "DURATION", default_value = "15m", value_parser = parse_duration)]
    pub idle_exit: Duration,

    /// Writes one tenant may have queued.
    #[arg(long, value_name = "N", default_value_t = DEFAULT_MAX_QUEUED)]
    pub max_queued: usize,

    /// Live tenants one token may have; over it, `hello` and `/v1/mcp`
    /// `initialize` fail with 429.
    #[arg(
        long,
        value_name = "N",
        default_value_t = DEFAULT_MAX_TENANTS_PER_TOKEN,
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub max_tenants_per_token: u32,

    /// Request body limit, e.g. 64MiB, 512KB, 1048576.
    #[arg(long, value_name = "SIZE", default_value = "64MiB", value_parser = parse_size)]
    pub max_body: usize,

    /// Limit of all inputs of one framed read together, e.g. 1GiB.
    #[arg(long, value_name = "SIZE", default_value = "1GiB", value_parser = parse_size)]
    pub max_read_total: usize,

    /// Hard vertex cap of render/export, not liftable by `force`.
    #[arg(long, value_name = "N", default_value_t = DEFAULT_RENDER_CAP)]
    pub render_cap: usize,

    /// Log to stderr instead of `<store>/.daemon.log`.
    #[arg(long)]
    pub foreground: bool,

    /// WebSocket keep-alive interval (tests shorten it).
    #[arg(long, value_name = "DURATION", default_value = "15s", value_parser = parse_duration, hide = true)]
    pub keepalive: Duration,

    /// Test hook: report this protocol version (see
    /// `DaemonConfig::report_protocol`).
    #[arg(long, value_name = "N", hide = true)]
    pub report_protocol: Option<u32>,
}

impl DaemonArgs {
    pub fn into_config(self) -> DaemonConfig {
        let mut config = DaemonConfig::new(self.store);
        config.save = self.save;
        config.timing.lease_idle = self.lease_idle;
        config.timing.exclusive_idle = self.exclusive_idle;
        config.timing.graph_idle = self.graph_idle;
        config.idle_exit = self.idle_exit;
        config.max_queued_per_tenant = self.max_queued;
        config.max_tenants_per_token = self.max_tenants_per_token;
        config.max_body = self.max_body;
        config.max_read_total = self.max_read_total;
        config.render_cap = Some(self.render_cap);
        config.keepalive = self.keepalive;
        config.report_protocol = self.report_protocol;
        config
    }
}
