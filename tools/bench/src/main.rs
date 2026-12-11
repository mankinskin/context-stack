//! Unified release benchmark CLI for the context stack (`context-bench`).

mod daemon;
mod oracle;
mod reader;

use clap::{
    Parser,
    Subcommand,
};
use context_bench::common;

#[derive(Debug, Parser)]
#[command(
    name = "context-bench",
    about = "Release benchmarks for the context stack (zero test-api overhead)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Reader-only algorithm benchmarks (`input`, `compare`, `probe`).
    Read {
        #[command(subcommand)]
        command: reader::ReadCommand,
    },
    /// Daemon request-level benchmarks (`chunking`).
    Daemon {
        #[command(subcommand)]
        command: daemon::DaemonCommand,
    },
    /// Incremental reader vs n-gram oracle speedup comparison.
    Oracle(oracle::OracleArgs),
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        Command::Read { command } => reader::run(command),
        Command::Daemon { command } => daemon::run(command),
        Command::Oracle(args) => oracle::run(args),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_all_subcommands() {
        let cli = Cli::try_parse_from([
            "context-bench",
            "read",
            "compare",
            "--chars",
            "4000",
            "--chunks",
            "500,1000,2000",
            "--runs",
            "2",
            "--steps",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Read {
                command: reader::ReadCommand::Compare(_)
            }
        ));

        let cli = Cli::try_parse_from([
            "context-bench",
            "daemon",
            "chunking",
            "--save",
            "defer",
            "--no-d3",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Daemon {
                command: daemon::DaemonCommand::Chunking(_)
            }
        ));

        let cli = Cli::try_parse_from([
            "context-bench",
            "oracle",
            "--budget",
            "5",
            "--filter",
            "periodic",
        ])
        .unwrap();
        assert!(matches!(cli.command, Command::Oracle(_)));
    }
}
