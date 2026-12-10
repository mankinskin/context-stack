//! `context-cli`: standalone command-line tool on the context API.
//!
//! Every command builds a [`Request`] and runs it on the backend of a
//! [`Connection`] (`context_api::connect`: the store's daemon or a server,
//! chosen by `--daemon`/`--server`); output is the `Response`
//! JSON (`--format json`) or a text rendering of the result.

mod args;
mod backend;
#[cfg(unix)]
mod daemon;
mod error;
mod input;
mod output;
mod progress;
mod run;
mod shell;
#[cfg(unix)]
mod tokens;

use std::process::ExitCode;

use clap::{
    CommandFactory,
    FromArgMatches,
};

use crate::{
    args::{
        Cli,
        TopCommand,
    },
    error::CliError,
};

fn main() -> ExitCode {
    let config = context_telemetry::load(
        context_telemetry::Profile::Client,
        &context_telemetry::Locations::default(),
        context_telemetry::Overrides {
            console_default: Some("off".to_owned()),
            ..Default::default()
        },
    );
    let _telemetry = match context_telemetry::init(config) {
        Ok(telemetry) => telemetry,
        Err(err) => {
            eprintln!("context-cli: {err}");
            return ExitCode::FAILURE;
        },
    };
    let matches = Cli::command()
        .try_get_matches()
        .unwrap_or_else(|err| shell::exit_on_parse_error(err));
    let mut cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    cli.daemon_explicit = run::on_command_line(&matches, "daemon");
    if cli.daemon_explicit && run::on_command_line(&matches, "server") {
        let err = CliError::usage("--server and --daemon exclude each other")
            .with_hint("--server URL runs commands on that server; --daemon MODE chooses how the store's daemon is used");
        return ExitCode::from(run::report_error(&err.response, err.exit, cli.output_format()));
    }
    let sub = matches.subcommand().map(|(_, m)| m);
    let code = match &cli.command {
        TopCommand::Graph(command) => run::run(&cli, command, sub),
        TopCommand::Shell(args) => shell::run(&cli, args),
        #[cfg(unix)]
        TopCommand::Daemon(args) => daemon::run(&cli, &args.command),
        #[cfg(unix)]
        TopCommand::Lease(args) => daemon::lease(&cli, args),
        #[cfg(unix)]
        TopCommand::Release(args) => daemon::release(&cli, args),
        #[cfg(unix)]
        TopCommand::Close(args) => daemon::close(&cli, args),
    };
    ExitCode::from(code)
}
