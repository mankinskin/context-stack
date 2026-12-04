//! `context-cli daemon …`, `lease`, `release` and `close`: the store's
//! daemon through [`context_api::connect`] in mode `connect` (`daemon
//! start`: `start`; `daemon status` never starts one), whatever `--daemon`
//! and `--server` say.

use std::time::{
    Duration,
    Instant,
};

use context_api::{
    Connection,
    Control,
    ControlOutcome,
    ControlReply,
    ControlResponse,
    DaemonMode,
    DaemonSave,
    DaemonStatus,
    ErrorResponse,
    LeaseMode,
    Lifetime,
    Route,
    TenantKind,
    connect::daemon_running,
    daemon::socket_path,
};

use crate::{
    args::{
        Cli,
        CloseArgs,
        DaemonCommand,
        DaemonStartArgs,
        GraphNameArgs,
        LeaseArgs,
        OutArgs,
        OutputFormat,
        TokenCommand,
    },
    backend,
    error::{
        EXIT_OK,
        exit_code,
    },
    progress::{
        self,
        approx,
        holder_text,
    },
    report_error,
    tokens,
};

/// How long `daemon stop` waits for the daemon to exit (it saves first).
const STOP_WAIT: Duration = Duration::from_secs(120);

pub fn run(
    cli: &Cli,
    command: &DaemonCommand,
) -> u8 {
    match command {
        DaemonCommand::Start(args) => start(cli, args),
        DaemonCommand::Stop { force } => stop(cli, *force),
        DaemonCommand::Status(out) => status(cli, out),
        #[cfg(feature = "server")]
        DaemonCommand::Run { args } => run_daemon(cli, args),
        DaemonCommand::Listen { addr, cors } => control(
            cli,
            cli.format,
            Control::Listen {
                addr: addr.clone(),
                cors: cors.clone(),
            },
            false,
        ),
        DaemonCommand::Unlisten { addr } =>
            control(cli, cli.format, Control::Unlisten { addr: addr.clone() }, false),
        DaemonCommand::Token(command) => token(cli, command),
    }
}

fn format(
    cli: &Cli,
    own: Option<OutputFormat>,
) -> OutputFormat {
    own.or(cli.format).unwrap_or(OutputFormat::Text)
}

/// A connection to the store's daemon in `mode`; the error is reported.
fn connect(
    cli: &Cli,
    mode: DaemonMode,
    format: OutputFormat,
    configure: impl FnOnce(&mut context_api::ConnectOptions),
) -> Result<Connection, u8> {
    let mut options = backend::connect_options(cli, Lifetime::OneShot, TenantKind::Cli);
    options.server = None;
    options.daemon = mode;
    let display = progress::display(cli.quiet, None, false);
    options.events = display.as_ref().map(progress::ProgressDisplay::sink);
    configure(&mut options);
    let connected = context_api::connect(options);
    drop(display);
    let connection = connected.map_err(|error| report_error(&error, exit_code(error.kind), format))?;
    if !cli.quiet {
        for note in connection.take_notes() {
            eprintln!("note: {note}");
        }
    }
    Ok(connection)
}

/// Print a control reply: the `ControlResponse` JSON, or `text`.
fn print_reply(
    format: OutputFormat,
    reply: ControlReply,
    text: impl FnOnce(&ControlReply) -> String,
) -> u8 {
    match format {
        OutputFormat::Json => println!(
            "{}",
            serde_json::to_string(&ControlResponse {
                id: None,
                outcome: ControlOutcome::Ok(reply),
            })
            .expect("replies serialize")
        ),
        OutputFormat::Text => {
            let text = text(&reply);
            if !text.is_empty() {
                println!("{text}");
            }
        },
    }
    EXIT_OK
}

fn failed(
    error: ErrorResponse,
    format: OutputFormat,
) -> u8 {
    report_error(&error, exit_code(error.kind), format)
}

/// Run one control on the daemon (registered first if `register`).
fn control(
    cli: &Cli,
    own: Option<OutputFormat>,
    control: Control,
    register: bool,
) -> u8 {
    let format = format(cli, own);
    let connection = match connect(cli, DaemonMode::Connect, format, |_| {}) {
        Ok(connection) => connection,
        Err(code) => return code,
    };
    if register && let Err(error) = connection.register() {
        return failed(error, format);
    }
    match connection.control(control) {
        Ok(reply) => print_reply(format, reply, describe),
        Err(error) => failed(error, format),
    }
}

fn lease_mode(mode: LeaseMode) -> &'static str {
    match mode {
        LeaseMode::Shared => "shared",
        LeaseMode::Exclusive => "exclusive",
    }
}

/// The text of a reply.
fn describe(reply: &ControlReply) -> String {
    match reply {
        ControlReply::Lease {
            graph,
            mode,
            ttl_ms,
            capped,
            ..
        } => {
            let mode = lease_mode(*mode);
            let until = match ttl_ms {
                Some(ttl) => format!("for {}", approx(Duration::from_millis(*ttl)).trim_start_matches('~')),
                None => "until released".into(),
            };
            let capped = if *capped {
                " (this command keeps no event channel open, so the daemon limits the lease)"
            } else {
                ""
            };
            format!("leased {graph}: {mode}, {until}{capped}")
        },
        ControlReply::Released { graph } => format!("released {graph}"),
        ControlReply::Closed { graph, saved } => match saved {
            Some(saved) => format!("closed {graph} (saved generation {})", saved.generation),
            None => format!("closed {graph}"),
        },
        ControlReply::Listening { addr } => format!("listening on {addr}"),
        ControlReply::Unlistened { addr } => format!("stopped listening on {addr}"),
        ControlReply::ShuttingDown => "the daemon is shutting down".into(),
        other => format!("{other:?}"),
    }
}

pub fn lease(
    cli: &Cli,
    args: &LeaseArgs,
) -> u8 {
    control(
        cli,
        args.out.format,
        Control::Lease {
            graph: args.graph.clone(),
            mode: if args.exclusive {
                LeaseMode::Exclusive
            } else {
                LeaseMode::Shared
            },
            wait_ms: cli.wait.map(millis),
            ttl_ms: args.ttl.map(millis),
        },
        true,
    )
}

/// Leases belong to the client that took them: a `release` of another
/// process releases nothing it did not lease (the daemon ends a one-shot
/// command's lease after `lease-idle`).
pub fn release(
    cli: &Cli,
    args: &GraphNameArgs,
) -> u8 {
    control(cli, args.out.format, Control::Release { graph: args.graph.clone() }, true)
}

pub fn close(
    cli: &Cli,
    args: &CloseArgs,
) -> u8 {
    control(
        cli,
        args.out.format,
        Control::Close {
            graph: args.graph.clone(),
            save: !args.no_save,
            wait_ms: cli.wait.map(millis),
            force: args.force,
        },
        false,
    )
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn token(
    cli: &Cli,
    command: &TokenCommand,
) -> u8 {
    let format = format(cli, None);
    let connection = match connect(cli, DaemonMode::Connect, format, |_| {}) {
        Ok(connection) => connection,
        Err(code) => return code,
    };
    match connection.control(tokens::control(command)) {
        Ok(reply) if format == OutputFormat::Text && tokens::print_reply(&reply) => EXIT_OK,
        Ok(reply) => print_reply(format, reply, describe),
        Err(error) => failed(error, format),
    }
}

fn start(
    cli: &Cli,
    args: &DaemonStartArgs,
) -> u8 {
    let format = format(cli, None);
    let was_running = daemon_running(&cli.store).unwrap_or(false);
    let connection = match connect(cli, DaemonMode::Start, format, |options| {
        options.daemon_args = args.to_args();
    }) {
        Ok(connection) => connection,
        Err(code) => return code,
    };
    let Route::Daemon { socket, daemon } = connection.route() else {
        unreachable!("mode start connects to the daemon")
    };
    match format {
        OutputFormat::Json => println!(
            "{}",
            serde_json::json!({
                "running": true,
                "started": !was_running,
                "pid": daemon.pid,
                "version": daemon.version,
                "protocol": daemon.protocol,
                "socket": socket,
            })
        ),
        OutputFormat::Text => {
            println!(
                "daemon {} (pid {}, version {}, socket {})",
                if was_running { "already running" } else { "started" },
                daemon.pid,
                daemon.version,
                socket.display()
            );
            if was_running && !args.to_args().is_empty() && !cli.quiet {
                eprintln!("note: the running daemon keeps its settings; stop it first to change them");
            }
        },
    }
    EXIT_OK
}

fn stop(
    cli: &Cli,
    force: bool,
) -> u8 {
    let format = format(cli, None);
    if !daemon_running(&cli.store).unwrap_or(false) {
        if format == OutputFormat::Json {
            println!("{}", serde_json::json!({ "running": false }));
        } else {
            println!("no daemon runs for store {}", cli.store.display());
        }
        return EXIT_OK;
    }
    let connection = match connect(cli, DaemonMode::Connect, format, |options| {
        options.accept_other_protocol = true;
    }) {
        Ok(connection) => connection,
        Err(code) => return code,
    };
    if let Err(error) = connection.control(Control::Shutdown { force }) {
        return failed(error, format);
    }
    let deadline = Instant::now() + STOP_WAIT;
    while daemon_running(&cli.store).unwrap_or(false) {
        if Instant::now() >= deadline {
            let error = context_api::ErrorResponse::from(&context_api::ApiError::Internal(format!(
                "the daemon did not exit within {} s; see {}",
                STOP_WAIT.as_secs(),
                context_api::daemon::daemon_candidates(&cli.store)
                    .ok()
                    .and_then(context_api::daemon::newest_log)
                    .unwrap_or_else(|| cli.store.join(context_api::daemon::LOG_FILE))
                    .display()
            )));
            return failed(error, format);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if format == OutputFormat::Json {
        println!("{}", serde_json::json!({ "running": false, "stopped": true }));
    } else {
        println!("daemon stopped");
    }
    EXIT_OK
}

fn status(
    cli: &Cli,
    out: &OutArgs,
) -> u8 {
    let format = format(cli, out.format);
    if !daemon_running(&cli.store).unwrap_or(false) {
        let socket = socket_path(&cli.store).ok();
        match format {
            OutputFormat::Json => println!(
                "{}",
                serde_json::json!({
                    "running": false,
                    "store": cli.store,
                    "socket": socket,
                })
            ),
            OutputFormat::Text => {
                println!("running: false");
                println!("store: {}", cli.store.display());
                if let Some(socket) = socket {
                    println!("socket: {}", socket.display());
                }
            },
        }
        return EXIT_OK;
    }
    let connection = match connect(cli, DaemonMode::Connect, format, |options| {
        options.accept_other_protocol = true;
    }) {
        Ok(connection) => connection,
        Err(code) => return code,
    };
    match connection.control(Control::Status {}) {
        Ok(ControlReply::Status { status }) => {
            match format {
                OutputFormat::Json => println!(
                    "{}",
                    serde_json::json!({ "running": true, "status": status })
                ),
                OutputFormat::Text => println!("{}", status_text(&status)),
            }
            EXIT_OK
        },
        Ok(other) => print_reply(format, other, describe),
        Err(error) => failed(error, format),
    }
}

/// `5m 02s` for status lines.
fn duration(ms: u64) -> String {
    approx(Duration::from_millis(ms)).trim_start_matches('~').to_string()
}

/// The text of `daemon status` (and the shell's `:status` on the daemon).
pub fn status_text(status: &DaemonStatus) -> String {
    let daemon = &status.daemon;
    let mut lines = vec![
        "running: true".to_string(),
        format!(
            "daemon: pid {}, version {} (protocol {}), up {}",
            daemon.pid,
            daemon.version,
            daemon.protocol,
            duration(status.uptime_ms)
        ),
        format!("socket: {}", status.socket),
        format!(
            "settings: save {}, graph-idle {}, idle-exit {}",
            match status.settings.save {
                DaemonSave::OnRead => "on-read",
                DaemonSave::Interval => "interval",
                DaemonSave::Manual => "manual",
            },
            duration(status.settings.graph_idle_ms),
            duration(status.settings.idle_exit_ms)
        ),
    ];
    if daemon.binary_replaced {
        lines.push("binary: replaced since the daemon started; restart it with `daemon stop`".to_string());
    }
    if !status.listeners.is_empty() {
        let addrs: Vec<&str> = status.listeners.iter().map(|listener| listener.addr.as_str()).collect();
        lines.push(format!("listeners: {}", addrs.join(", ")));
    }
    lines.push(format!("tenants: {}", status.tenants.len()));
    for tenant in &status.tenants {
        lines.push(format!(
            "  {} ({}), pid {}, {}, idle {}",
            holder_text(&context_api::WaitHolder {
                tenant: Some(tenant.name.clone()),
                kind: Some(tenant.kind),
                ..Default::default()
            }),
            tenant.public_id,
            tenant.pid,
            if tenant.channel_open {
                "channel open"
            } else {
                "no channel"
            },
            duration(tenant.idle_ms)
        ));
    }
    lines.push(format!("graphs: {}", status.graphs.len()));
    for graph in &status.graphs {
        let vertices = graph
            .vertex_count
            .map(|count| format!(", {count} vertices"))
            .unwrap_or_default();
        lines.push(format!(
            "  {}: {}, {} bytes{vertices}, idle {}",
            graph.graph,
            if graph.loaded { "loaded" } else { "not loaded" },
            graph.file_size,
            duration(graph.idle_ms)
        ));
        for lease in &graph.leases {
            lines.push(format!(
                "    lease {} by {} ({}){}",
                lease_mode(lease.mode),
                lease.name,
                lease.public_id,
                if lease.pinned { ", pinned" } else { "" }
            ));
        }
        if let Some(running) = &graph.running {
            lines.push(format!("    running: {}", holder_text(running)));
        }
        for entry in &graph.queue {
            let eta = entry
                .eta_ms
                .map(|ms| format!(" ({} left)", approx(Duration::from_millis(ms))))
                .unwrap_or_default();
            lines.push(format!(
                "    queued {}: {}{eta}",
                entry.position,
                holder_text(&entry.waiter)
            ));
        }
    }
    if let Some(error) = &status.exit_error {
        lines.push(format!("exit failed: {}", error.message));
    }
    lines.join("\n")
}

/// `daemon run`: the daemon in this process, with the flags of
/// `context-http daemon run`; it logs to `<store>/.daemon.log` unless
/// `--foreground`.
#[cfg(feature = "server")]
fn run_daemon(
    cli: &Cli,
    args: &[std::ffi::OsString],
) -> u8 {
    use clap::Parser;

    #[derive(Parser)]
    #[command(name = "context-cli daemon run")]
    struct RunCli {
        #[command(flatten)]
        args: context_http::DaemonArgs,
    }

    let mut argv: Vec<std::ffi::OsString> =
        vec!["context-cli daemon run".into(), "--store".into(), cli.store.clone().into()];
    argv.extend(args.iter().cloned());
    let run = RunCli::try_parse_from(argv).unwrap_or_else(|err| err.exit());
    let filter = || {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"))
    };
    if run.args.foreground {
        crate::runtime::init_logging("info");
    } else {
        match context_http::open_log(&run.args.store) {
            Ok(log) => {
                let _ = tracing_subscriber::fmt()
                    .with_env_filter(filter())
                    .with_ansi(false)
                    .with_writer(std::sync::Mutex::new(log))
                    .try_init();
            },
            Err(err) => {
                eprintln!(
                    "error: cannot open the daemon log in {}: {err}",
                    run.args.store.display()
                );
                return crate::error::EXIT_IO;
            },
        }
    }
    crate::runtime::block_on(context_http::run_daemon(
        run.args.into_config(),
        crate::serve::shutdown_signal(),
    ))
}
