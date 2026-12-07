//! `context-cli shell`: an interactive command loop (plan 04 §4.4).
//!
//! A line is a graph command of the CLI without the program name, parsed by
//! the same clap definitions ([`ShellLine`]). With a default graph (`shell
//! GRAPH` or `use GRAPH`), a command that misses a required argument is
//! retried with the default graph inserted as its first argument, so
//! `search "fox"` means `search GRAPH "fox"`. Shell settings start with
//! `:`. On a terminal the shell uses rustyline (history, completion, events
//! printed above the prompt); otherwise it reads commands line by line
//! without prompt or history (scripts).
//!
//! Words are split with POSIX quoting and escapes ([`split`](words::split)), but `#`
//! starts a comment only at the start of a line, so vertex references like
//! `#36` need no quotes.

mod commands;
mod events;
mod helper;
#[cfg(test)]
mod tests;
mod words;

use std::{
    io::{
        BufRead,
        IsTerminal,
    },
    path::PathBuf,
    sync::{
        Arc,
        Mutex,
        atomic::AtomicBool,
    },
};

use clap::{
    CommandFactory,
    FromArgMatches,
    error::ErrorKind as ClapErrorKind,
};
use context_api::{
    ConnectOptions,
    Connection,
    Lifetime,
    TenantKind,
    client::EventWatcher,
    util::sync::lock,
};
use rustyline::{
    Config,
    Editor,
    ExternalPrinter as _,
    error::ReadlineError,
    history::FileHistory,
};

use self::{
    events::{
        OwnChanges,
        Shared,
    },
    helper::ShellHelper,
    words::line_words,
};
pub(crate) use self::words::exit_on_parse_error;
use crate::{
    args::{
        Cli,
        CliCommand,
        OutputFormat,
        ShellArgs,
        ShellLine,
    },
    backend,
    error::{
        CliError,
        EXIT_IO,
        EXIT_OK,
    },
    progress::Relay,
};

enum Mode {
    Open {
        connection: Connection,
        watcher: Option<EventWatcher>,
    },
    /// Between releasing one connection and setting up the next.
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Quit,
}

struct Shell {
    /// How the current connection was made; settings change a copy.
    options: ConnectOptions,
    /// Forwards waits outside requests to the running command's display.
    relay: Relay,
    quiet: bool,
    format: OutputFormat,
    graph: Option<String>,
    mode: Mode,
    shared: Arc<Shared>,
    /// Exit code of the last failed command (scripts).
    last_error: u8,
    /// The load-time hint was printed.
    hinted: bool,
}

pub fn run(
    cli: &Cli,
    args: &ShellArgs,
) -> u8 {
    let interactive = std::io::stdin().is_terminal();
    let relay = Relay::default();
    let mut options = backend::connect_options(cli, Lifetime::LongLived, TenantKind::Shell);
    options.local.idle_evict = args.graph_idle;
    options.events = Some(relay.sink());
    let shared = Arc::new(Shared {
        printer: Mutex::new(Box::new(|message| println!("{message}"))),
        events: AtomicBool::new(false),
        own: Mutex::new(OwnChanges::default()),
    });
    let mut shell = Shell {
        options: options.clone(),
        relay,
        quiet: cli.quiet,
        format: cli.format.unwrap_or(OutputFormat::Text),
        graph: args.graph.clone(),
        mode: Mode::Closed,
        shared,
        last_error: EXIT_OK,
        hinted: false,
    };
    if let Err(err) = shell.switch(options) {
        return err.exit;
    }
    if interactive {
        shell.interactive();
    } else {
        shell.script(std::io::stdin().lock());
    }
    let closed = shell.close();
    if closed != EXIT_OK {
        closed
    } else {
        shell.last_error
    }
}

/// `$XDG_STATE_HOME/context-cli/history` (default `~/.local/state`).
fn history_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|dir| !dir.is_empty())
                .map(|home| PathBuf::from(home).join(".local/state"))
        })?;
    Some(state.join("context-cli").join("history"))
}

impl Shell {
    fn interactive(&mut self) {
        let config = Config::builder().auto_add_history(true).build();
        let mut editor: Editor<ShellHelper, FileHistory> =
            match Editor::with_config(config) {
                Ok(editor) => editor,
                Err(err) => {
                    eprintln!("error: cannot start the line editor: {err}");
                    self.last_error = EXIT_IO;
                    return;
                },
            };
        editor.set_helper(Some(ShellHelper::new()));
        let history = history_path();
        if let Some(path) = &history {
            let _ = editor.load_history(path);
        }
        if let Ok(mut printer) = editor.create_external_printer() {
            *lock(&self.shared.printer) = Box::new(move |message: String| {
                let _ = printer.print(format!("{message}\n"));
            });
        }
        loop {
            let prompt =
                format!("{}> ", self.graph.as_deref().unwrap_or("context"));
            match editor.readline(&prompt) {
                Ok(line) =>
                    if self.line(&line) == Flow::Quit {
                        break;
                    },
                Err(ReadlineError::Interrupted) => {},
                Err(ReadlineError::Eof) => break,
                Err(err) => {
                    eprintln!("error: {err}");
                    break;
                },
            }
        }
        if let Some(path) = &history {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = editor.save_history(path);
        }
    }

    fn script(
        &mut self,
        input: impl BufRead,
    ) {
        for line in input.lines() {
            let Ok(line) = line else {
                eprintln!("error: stdin is not valid UTF-8");
                self.last_error = EXIT_IO;
                return;
            };
            if self.line(&line) == Flow::Quit {
                return;
            }
        }
    }

    /// Release the connection; an in-process session saves its graphs.
    fn close(&mut self) -> u8 {
        match std::mem::replace(&mut self.mode, Mode::Closed) {
            Mode::Open { connection, watcher } => {
                drop(watcher);
                match connection.close() {
                    Ok(()) => EXIT_OK,
                    Err(err) => {
                        eprintln!("error: saving on exit failed: {}", err.message);
                        EXIT_IO
                    },
                }
            },
            Mode::Closed => EXIT_OK,
        }
    }

    fn fail(
        &mut self,
        err: CliError,
    ) {
        crate::run::report_error(&err.response, err.exit, self.format);
        self.last_error = err.exit;
    }

    /// Run one line.
    fn line(
        &mut self,
        line: &str,
    ) -> Flow {
        let words = match line_words(line) {
            Ok(words) if words.is_empty() => return Flow::Continue,
            Ok(words) => words,
            Err(err) => {
                self.fail(CliError::usage(format!(
                    "cannot split the line: {err}"
                )));
                return Flow::Continue;
            },
        };
        match words[0].as_str() {
            "exit" | "quit" => Flow::Quit,
            "use" => {
                match words.as_slice() {
                    [_, graph] => {
                        self.graph = Some(graph.clone());
                        self.rewatch();
                    },
                    _ => self.fail(CliError::usage("usage: use <GRAPH>")),
                }
                Flow::Continue
            },
            word if word.starts_with(':') => self.setting(&words),
            _ => {
                self.command(&words);
                Flow::Continue
            },
        }
    }

    /// Parse with the CLI grammar; on a missing argument retry with the
    /// default graph inserted as the first argument.
    fn parse(
        &self,
        words: &[String],
    ) -> Result<(CliCommand, clap::ArgMatches), clap::Error> {
        let attempt = |words: &[String]| {
            let matches = ShellLine::command().try_get_matches_from(words)?;
            let line = ShellLine::from_arg_matches(&matches)?;
            let sub = matches
                .subcommand()
                .map(|(_, sub)| sub.clone())
                .unwrap_or_default();
            Ok::<_, clap::Error>((line.command, sub))
        };
        match (attempt(words), &self.graph) {
            (Err(err), Some(graph))
                if err.kind() == ClapErrorKind::MissingRequiredArgument =>
            {
                let mut with_graph = words.to_vec();
                with_graph.insert(1, graph.clone());
                attempt(&with_graph)
            },
            (result, _) => result,
        }
    }
}
