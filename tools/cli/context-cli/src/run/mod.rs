mod inputs;
mod outputs;
mod prepare;
#[cfg(test)]
mod tests;

use std::io::IsTerminal;

use clap::{
    ArgMatches,
    parser::ValueSource,
};
use context_api::{
    Connection,
    Lifetime,
    Outcome,
    Request,
    Response,
    TenantKind,
};

pub(crate) use self::{
    outputs::finish,
    prepare::prepare,
};
use crate::{
    args::{
        Cli,
        CliCommand,
        OutputFormat,
    },
    backend,
    error::exit_code,
    output,
    progress::{
        self,
        ProgressDisplay,
    },
};

/// Whether the argument `id` was given on the command line (global
/// arguments may sit after a subcommand).
pub(crate) fn on_command_line(
    matches: &ArgMatches,
    id: &str,
) -> bool {
    let here = matches
        .try_get_raw(id)
        .ok()
        .flatten()
        .is_some_and(|_| matches.value_source(id) == Some(ValueSource::CommandLine));
    here || matches
        .subcommand()
        .is_some_and(|(_, sub)| on_command_line(sub, id))
}

/// The feedback of a command on stderr: the progress line of a large read
/// (on a terminal) and the line of a request that is blocked.
pub(crate) fn start_display(
    input_bytes: usize,
    quiet: bool,
) -> Option<ProgressDisplay> {
    let reading = progress::enabled(quiet, input_bytes, std::io::stderr().is_terminal());
    progress::display(quiet, reading)
}

/// Run `request` on the connection with an optional progress and wait
/// display. Warnings about missing progress are printed unless `quiet`.
pub(crate) fn execute(
    connection: &Connection,
    request: Request,
    display: Option<&ProgressDisplay>,
    quiet: bool,
) -> Response {
    let mut warnings = Vec::new();
    if let Some(display) = display {
        display.connected();
    }
    let response = backend::execute_remote(connection.remote(), request, display, &mut warnings);
    if !quiet {
        for warning in warnings {
            eprintln!("warning: no read progress: {warning}");
        }
    }
    response
}

/// Print the connection's notes (another daemon version) unless `quiet`.
pub(crate) fn print_notes(
    connection: &Connection,
    quiet: bool,
) {
    let notes = connection.take_notes();
    if quiet {
        return;
    }
    for note in notes {
        eprintln!("note: {note}");
    }
}

pub(crate) fn run(
    cli: &Cli,
    command: &CliCommand,
    sub: Option<&ArgMatches>,
) -> u8 {
    let format = cli.output_format();
    let stdin_tty = std::io::stdin().is_terminal();
    let prepared = match prepare(
        command,
        format,
        sub,
        &mut std::io::stdin().lock(),
        stdin_tty,
    ) {
        Ok(prepared) => prepared,
        Err(err) => return report_error(&err.response, err.exit, format),
    };
    let display = start_display(prepared.input_bytes, cli.quiet);
    let mut options = backend::connect_options(cli, Lifetime::OneShot, TenantKind::Cli);
    // The daemon sends a request's progress only to its tenant's channel; a
    // server is not asked to register a tenant per command.
    let on_server = options.server.as_deref().is_some_and(|url| !url.is_empty());
    if display.is_some() && prepared.command.is_mutation() && !on_server {
        options.lifetime = Lifetime::LongLived;
    }
    options.events = display.as_ref().map(ProgressDisplay::sink);
    let connection = match context_api::connect(options) {
        Ok(connection) => connection,
        Err(error) => {
            drop(display);
            return report_error(&error, exit_code(error.kind), format);
        },
    };
    let response = execute(&connection, Request::new(prepared.command), display.as_ref(), cli.quiet);
    if let Some(display) = display {
        display.finish();
    }
    let _ = connection.close();
    print_notes(&connection, cli.quiet);
    finish(command.name(), response, &prepared.post, format)
}

pub(crate) fn report_error(
    error: &context_api::ErrorResponse,
    exit: u8,
    format: OutputFormat,
) -> u8 {
    if format == OutputFormat::Json {
        output::print_json(&Response {
            id: None,
            outcome: Outcome::Error(error.clone()),
        });
    }
    output::print_error(error);
    exit
}
