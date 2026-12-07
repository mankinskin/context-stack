//! `context-cli daemon …`, `lease`, `release` and `close`: the store's
//! daemon through [`context_api::connect`] in mode `connect` (`daemon
//! start`: `start`; `daemon status` never starts one), whatever `--daemon`
//! and `--server` say.

#[cfg(feature = "server")]
mod run;
mod status;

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
    ErrorResponse,
    LeaseMode,
    Lifetime,
    Route,
    TenantKind,
    connect::daemon_running,
    util::time::approx,
};

#[cfg(feature = "server")]
use self::run::run_daemon;
use self::status::status;
pub(crate) use self::status::status_text;
use crate::{
    args::{
        Cli,
        CloseArgs,
        DaemonCommand,
        DaemonStartArgs,
        GraphNameArgs,
        LeaseArgs,
        OutputFormat,
        TokenCommand,
    },
    backend,
    error::{
        EXIT_OK,
        exit_code,
    },
    progress,
    run::report_error,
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
