//! `context-http` — runs the HTTP and WebSocket server of the context API
//! (`serve`, also without a subcommand), or with `daemon run` the store
//! daemon on its Unix socket.
//!
//! The server prints `{"listening":"http://ADDR","pid":PID}` on stdout once
//! bound; logs go to stderr. The daemon logs to `<store>/.daemon.log`
//! (stderr with `--foreground`) and, in debug builds, writes the maximal
//! trace to `<store>/.daemon.trace/`. Configuration: `CONTEXT_LOG`,
//! `CONTEXT_TRACE`, `CONTEXT_CAPTURE`, `CONTEXT_PROFILE` and
//! `<store>/.daemon.telemetry.toml` (`RUST_LOG` is the fallback filter).

use std::path::Path;

use clap::{
    Parser,
    Subcommand,
};
use context_http::ServeArgs;
use context_telemetry::{
    Overrides,
    Profile,
    Telemetry,
};

#[derive(Parser)]
#[command(
    name = "context-http",
    version,
    about = "HTTP and WebSocket server of the context API",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Subcommand)]
enum Command {
    /// Run the HTTP and WebSocket server (the default without a
    /// subcommand).
    Serve(ServeArgs),
    /// The store daemon.
    #[cfg(unix)]
    #[command(subcommand)]
    Daemon(DaemonCommand),
}

#[cfg(unix)]
#[derive(Subcommand)]
enum DaemonCommand {
    /// Run the daemon of a store on its Unix socket (in the foreground of
    /// this process; it exits when idle).
    Run(context_http::DaemonArgs),
}

/// The one call that installs the process dispatcher.
fn init_telemetry(
    store: &Path,
    foreground: bool,
    serving: bool,
) -> Telemetry {
    let locations = context_http::daemon_locations(store).unwrap_or_else(|err| {
        eprintln!("context-http: cannot prepare the daemon files in {}: {err}", store.display());
        std::process::exit(1);
    });
    // Only the process that hosts the daemon writes the daemon's trace and
    // measurements: a `serve` that attaches to a running daemon writes none.
    let attached = serving && context_http::daemon_running(store);
    let flags = Overrides {
        foreground,
        file_prefix: serving.then(|| "serve-".to_owned()),
        trace: attached.then_some(false),
        measure: attached.then_some(false),
        ..Overrides::default()
    };
    let config = context_telemetry::load(Profile::for_build(), &locations, flags);
    context_telemetry::init(config).unwrap_or_else(|err| {
        eprintln!("context-http: {err}");
        std::process::exit(1);
    })
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    match cli.command {
        #[cfg(unix)]
        Some(Command::Daemon(DaemonCommand::Run(args))) => run_daemon(args).await,
        Some(Command::Serve(args)) => serve(args).await,
        None => serve(cli.serve).await,
    }
}

async fn serve(args: ServeArgs) {
    let _telemetry = init_telemetry(&args.store, true, true);
    if let Err(err) = context_http::serve(args.into_config(), shutdown()).await {
        eprintln!("context-http: {err}");
        std::process::exit(1);
    }
}

#[cfg(unix)]
async fn run_daemon(args: context_http::DaemonArgs) {
    let _telemetry = init_telemetry(&args.store, args.foreground, false);
    if let Err(err) = context_http::run_daemon(args.into_config(), shutdown()).await {
        tracing::error!("{err}");
        std::process::exit(match err {
            context_http::Error::AlreadyRunning(..) => context_api::daemon::EXIT_ALREADY_RUNNING,
            _ => 1,
        });
    }
}

/// Waits for the shutdown signal and logs it.
async fn shutdown() {
    context_http::shutdown_signal().await;
    tracing::info!("shutting down");
}
