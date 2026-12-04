//! `context-http` — runs the HTTP and WebSocket server of the context API,
//! or with `daemon run` the store daemon on its Unix socket.
//!
//! The server prints `{"listening":"http://ADDR","pid":PID}` on stdout once
//! bound; logs go to stderr (`RUST_LOG`). The daemon logs to
//! `<store>/.daemon.log` (stderr with `--foreground`).

use clap::{
    Parser,
    Subcommand,
};
use context_http::ServeArgs;
use tracing_subscriber::EnvFilter;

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

fn filter() -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    match cli.command {
        #[cfg(unix)]
        Some(Command::Daemon(DaemonCommand::Run(args))) => run_daemon(args).await,
        None => {
            tracing_subscriber::fmt()
                .with_env_filter(filter())
                .with_writer(std::io::stderr)
                .init();
            let config = cli.serve.into_config();
            if let Err(err) = context_http::serve(config, shutdown_signal()).await {
                eprintln!("context-http: {err}");
                std::process::exit(1);
            }
        },
    }
}

#[cfg(unix)]
async fn run_daemon(args: context_http::DaemonArgs) {
    if args.foreground {
        tracing_subscriber::fmt()
            .with_env_filter(filter())
            .with_writer(std::io::stderr)
            .init();
    } else {
        match context_http::open_log(&args.store) {
            Ok(log) => tracing_subscriber::fmt()
                .with_env_filter(filter())
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(log))
                .init(),
            Err(err) => {
                eprintln!("context-http: cannot open the daemon log in {}: {err}", args.store.display());
                std::process::exit(1);
            },
        }
    }
    if let Err(err) = context_http::run_daemon(args.into_config(), shutdown_signal()).await {
        tracing::error!("{err}");
        std::process::exit(match err {
            context_http::Error::AlreadyRunning(..) => context_api::daemon::EXIT_ALREADY_RUNNING,
            _ => 1,
        });
    }
}

/// Ctrl-C or SIGTERM.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(
            tokio::signal::unix::SignalKind::terminate(),
        ) {
            Ok(mut signal) => {
                signal.recv().await;
            },
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutting down");
}
