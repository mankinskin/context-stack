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
//! Words are split with POSIX quoting and escapes ([`split`]), but `#`
//! starts a comment only at the start of a line, so vertex references like
//! `#36` need no quotes.

use std::{
    collections::{
        HashMap,
        HashSet,
    },
    io::{
        BufRead,
        IsTerminal,
    },
    path::PathBuf,
    sync::{
        Arc,
        Mutex,
        MutexGuard,
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
};

use clap::{
    CommandFactory,
    FromArgMatches,
    error::ErrorKind as ClapErrorKind,
};
use context_api::{
    CommandResult,
    ConnectOptions,
    Connection,
    Control,
    ControlReply,
    DaemonMode,
    Event,
    LeaseMode,
    Lifetime,
    Outcome,
    Request,
    Response,
    Route,
    TenantKind,
    Topic,
    client::EventWatcher,
};
use rustyline::{
    Config,
    Editor,
    ExternalPrinter as _,
    completion::Completer,
    error::ReadlineError,
    highlight::Highlighter,
    hint::Hinter,
    history::FileHistory,
    validate::Validator,
};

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
        exit_code,
    },
    progress::{
        self,
        ProgressDisplay,
        Relay,
    },
};

const SHELL_COMMANDS: &[&str] = &[
    ":format", ":server", ":daemon", ":local", ":events", ":status", ":lease",
    ":release", ":close", ":help", ":quit", "use", "exit", "quit",
];

const HELP: &str = "\
Commands are the context-cli graph commands without the program name
(`help` lists them, `help search` shows one). With a default graph, the
graph argument may be omitted:  search \"fox\" --view parents

  use <GRAPH>               set the default graph
  :format text|json         output format
  :server <URL>             run commands on a server (token: --token / CONTEXT_TOKEN)
  :daemon off|auto|connect|start
                            how the store's daemon is used (as --daemon)
  :local                    run commands in process (:daemon off)
  :events on|off            print graph_changed / saved events of other clients
  :status                   show the settings (and the daemon's status)
  :lease <GRAPH> [shared|exclusive]
                            take a lease on a graph in the daemon
  :release <GRAPH>          give it up
  :close <GRAPH>            save and unload a graph in the daemon
  :help                     this text
  :quit, exit, Ctrl-D       leave the shell";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// State shared with event callbacks (other threads).
struct Shared {
    /// Prints a message line (above the prompt on a terminal).
    printer: Mutex<Box<dyn FnMut(String) + Send>>,
    /// Print change events of other clients.
    events: AtomicBool,
    own: Mutex<OwnChanges>,
}

/// What this shell changed, to tell its own events from other clients'.
#[derive(Default)]
struct OwnChanges {
    /// Graph of the running mutating command: its events are ours.
    busy: Option<String>,
    inputs: HashSet<(String, u32)>,
    generations: HashSet<(String, u64)>,
}

impl Shared {
    fn print(
        &self,
        message: String,
    ) {
        (lock(&self.printer))(message);
    }

    /// Handle an event of the remote subscription.
    fn on_event(
        &self,
        event: Event,
    ) {
        let own = lock(&self.own);
        match &event {
            // Not subscribed: progress is observed per request.
            Event::ReadProgress { .. } => return,
            Event::GraphChanged {
                graph,
                generation,
                new_inputs,
                ..
            } => {
                let ours = own.busy.as_deref() == Some(graph.as_str())
                    || own.generations.contains(&(graph.clone(), *generation))
                    || new_inputs.iter().any(|input| {
                        own.inputs.contains(&(graph.clone(), *input))
                    });
                if ours {
                    return;
                }
            },
            Event::Saved { graph, generation } => {
                if own.busy.as_deref() == Some(graph.as_str())
                    || own.generations.contains(&(graph.clone(), *generation))
                {
                    return;
                }
            },
            Event::Lagged { .. } => {},
            // Wait rendering comes with the daemon connection.
            Event::Wait { .. }
            | Event::WaitEnd { .. }
            | Event::GraphBusy { .. }
            | Event::Unknown => return,
        }
        drop(own);
        if self.events.load(Ordering::SeqCst) {
            self.print(event_line(&event));
        }
    }
}

/// One line describing an event.
fn event_line(event: &Event) -> String {
    match event {
        Event::GraphChanged {
            graph,
            generation,
            vertex_count,
            new_inputs,
        } => format!(
            "[event] graph_changed {graph}: generation {generation}, {vertex_count} vertices, new inputs {new_inputs:?}"
        ),
        Event::Saved { graph, generation } =>
            format!("[event] saved {graph}: generation {generation}"),
        Event::Lagged { skipped } =>
            format!("[event] lagged: {skipped} events skipped"),
        Event::ReadProgress {
            graph,
            input,
            chars,
            total,
            ..
        } => format!(
            "[event] read_progress {graph}: input {input}, {chars}/{total} chars"
        ),
        Event::Wait { graph, .. } => format!("[event] wait {graph}"),
        Event::WaitEnd { graph, .. } => format!("[event] wait_end {graph}"),
        Event::GraphBusy { graph, .. } => format!("[event] graph_busy {graph}"),
        Event::Unknown => "[event] unknown".into(),
    }
}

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
        crate::report_error(&err.response, err.exit, self.format);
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

    fn command(
        &mut self,
        words: &[String],
    ) {
        let (command, sub) = match self.parse(words) {
            Ok(parsed) => parsed,
            Err(err) => {
                let _ = err.print();
                if err.use_stderr() {
                    self.last_error = crate::error::EXIT_USAGE;
                }
                return;
            },
        };
        let format = command.own_format().unwrap_or(self.format);
        // stdin carries the shell's commands, never inputs.
        let prepared = match crate::prepare(
            &command,
            format,
            Some(&sub),
            &mut std::io::empty(),
            true,
        ) {
            Ok(prepared) => prepared,
            Err(err) => {
                crate::report_error(&err.response, err.exit, format);
                self.last_error = err.exit;
                return;
            },
        };
        // Change events of the graph a running mutation uses are ours.
        lock(&self.shared.own).busy = prepared
            .command
            .is_mutation()
            .then(|| prepared.command.graph().map(str::to_string))
            .flatten();
        let display = crate::start_display(&prepared.command, prepared.input_bytes, self.quiet);
        self.relay.set(display.as_ref().map(ProgressDisplay::sink));
        let request = Request::new(prepared.command);
        let response = match &self.mode {
            Mode::Open { connection, .. } =>
                crate::execute(connection, request, display.as_ref(), self.quiet),
            Mode::Closed => Response::from_result(
                None,
                Err(context_api::ApiError::Internal("no backend".into())),
            ),
        };
        self.relay.set(None);
        if let Some(display) = display {
            display.finish();
        }
        self.notes();
        self.record_own(&response);
        let code =
            crate::finish(command.name(), response, &prepared.post, format);
        if code != EXIT_OK {
            self.last_error = code;
        }
    }

    /// Remember the inputs and generations this shell produced.
    fn record_own(
        &self,
        response: &Response,
    ) {
        let mut own = lock(&self.shared.own);
        own.busy = None;
        if let Outcome::Ok(CommandResult::Read(report)) = &response.outcome {
            for input in &report.inputs {
                own.inputs.insert((report.graph.clone(), input.id));
            }
            if let Some(saved) = &report.saved {
                own.generations
                    .insert((report.graph.clone(), saved.generation));
            }
        }
    }

    /// Shell settings (`:name args`).
    fn setting(
        &mut self,
        words: &[String],
    ) -> Flow {
        let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
        match (words[0].as_str(), args.as_slice()) {
            (":quit" | ":q" | ":exit", []) => return Flow::Quit,
            (":help" | ":h", []) => println!("{HELP}"),
            (":format", ["text"]) => self.format = OutputFormat::Text,
            (":format", ["json"]) => self.format = OutputFormat::Json,
            (":server", [url]) => {
                let mut options = self.options.clone();
                options.server = Some(url.to_string());
                if self.switch(options).is_ok() {
                    self.status();
                }
            },
            (":daemon", [mode]) => match mode.parse::<DaemonMode>() {
                Ok(mode) => self.daemon(mode),
                Err(err) => self.fail(CliError::usage(err)),
            },
            (":local", []) => self.daemon(DaemonMode::Off),
            (":events", [on @ ("on" | "off")]) => {
                self.shared.events.store(*on == "on", Ordering::SeqCst);
                if *on == "on" {
                    match (&self.mode, &self.graph) {
                        (Mode::Open { connection, .. }, _) if connection.is_in_process() => eprintln!(
                            "note: events of other clients exist only on the daemon or a server (:daemon start, :server URL)"
                        ),
                        (Mode::Open { connection, .. }, None)
                            if matches!(connection.route(), Route::Server { .. }) =>
                            eprintln!("note: events are shown for the default graph; set one with `use <GRAPH>`"),
                        _ => {},
                    }
                }
            },
            (":status", []) => self.status(),
            (":lease", [graph]) => self.control(lease(graph, LeaseMode::Shared, &self.options)),
            (":lease", [graph, "shared"]) =>
                self.control(lease(graph, LeaseMode::Shared, &self.options)),
            (":lease", [graph, "exclusive"]) =>
                self.control(lease(graph, LeaseMode::Exclusive, &self.options)),
            (":release", [graph]) => self.control(Control::Release {
                graph: graph.to_string(),
            }),
            (":close", [graph]) => self.control(Control::Close {
                graph: graph.to_string(),
                save: true,
                wait_ms: self.options.wait.map(|wait| wait.as_millis() as u64),
                force: false,
            }),
            (name, _) => self.fail(
                CliError::usage(format!("unknown or incomplete shell command '{}'", words.join(" ")))
                    .with_hint(if SHELL_COMMANDS.contains(&name) {
                        "see :help for the arguments"
                    } else {
                        "shell commands: :format, :server, :daemon, :local, :events, :status, :lease, :release, :close, :help, :quit"
                    }),
            ),
        }
        Flow::Continue
    }

    /// Use the store's daemon in `mode` from now on.
    fn daemon(
        &mut self,
        mode: DaemonMode,
    ) {
        let mut options = self.options.clone();
        options.server = None;
        options.daemon = mode;
        if self.switch(options).is_ok() {
            self.status();
        }
    }

    /// Run a control of the daemon and print its reply.
    fn control(
        &mut self,
        control: Control,
    ) {
        let reply = match &self.mode {
            Mode::Open { connection, .. } => connection.control(control),
            Mode::Closed => Err(context_api::ErrorResponse::from(&context_api::ApiError::Internal(
                "no backend".into(),
            ))),
        };
        match reply {
            Ok(reply) => {
                let text = match &reply {
                    ControlReply::Lease { graph, mode, ttl_ms, .. } => format!(
                        "leased {graph}: {}{}",
                        match mode {
                            LeaseMode::Shared => "shared",
                            LeaseMode::Exclusive => "exclusive",
                        },
                        ttl_ms
                            .map(|ttl| format!(", ends in {}", progress::approx(std::time::Duration::from_millis(ttl))))
                            .unwrap_or_default()
                    ),
                    ControlReply::Released { graph } => format!("released {graph}"),
                    ControlReply::Closed { graph, .. } => format!("closed {graph}"),
                    other => format!("{other:?}"),
                };
                match self.format {
                    OutputFormat::Text => println!("{text}"),
                    OutputFormat::Json => println!(
                        "{}",
                        serde_json::to_string(&context_api::ControlResponse {
                            id: None,
                            outcome: context_api::ControlOutcome::Ok(reply),
                        })
                        .expect("replies serialize")
                    ),
                }
            },
            Err(error) => self.fail(CliError {
                exit: exit_code(error.kind),
                response: error,
            }),
        }
    }

    fn status(&self) {
        let Shell { options, .. } = self;
        let mode = match &self.mode {
            Mode::Open { connection, .. } => match connection.route() {
                Route::InProcess => format!(
                    "in process (store {}, --daemon {})",
                    options.store.display(),
                    options.daemon
                ),
                Route::Daemon { socket, daemon } =>
                    format!("daemon pid {} (socket {})", daemon.pid, socket.display()),
                Route::Server { url } => format!("server {url}"),
            },
            Mode::Closed => "closed".into(),
        };
        eprintln!(
            "{mode}; graph {}; format {}; events {}",
            self.graph.as_deref().unwrap_or("-"),
            match self.format {
                OutputFormat::Text => "text",
                OutputFormat::Json => "json",
            },
            if self.shared.events.load(Ordering::SeqCst) {
                "on"
            } else {
                "off"
            },
        );
        #[cfg(unix)]
        if let Mode::Open { connection, .. } = &self.mode
            && matches!(connection.route(), Route::Daemon { .. })
            && let Ok(ControlReply::Status { status }) = connection.control(Control::Status {})
        {
            eprintln!("{}", crate::daemon::status_text(&status));
        }
    }

    /// Print the connection's notes and the load-time hint (once).
    fn notes(&mut self) {
        if let Mode::Open { connection, .. } = &self.mode {
            crate::print_notes(connection, self.quiet, &mut self.hinted);
        }
    }

    /// Connect with `options` and switch to the new connection; the old
    /// one stays if that fails. A server must answer first.
    fn switch(
        &mut self,
        options: ConnectOptions,
    ) -> Result<(), CliError> {
        let display = progress::display(self.quiet, None, false);
        self.relay.set(display.as_ref().map(ProgressDisplay::sink));
        let connected = context_api::connect(options.clone()).and_then(|connection| {
            if matches!(connection.route(), Route::Server { .. })
                && let Some(remote) = connection.remote()
            {
                remote.health()?;
            }
            Ok(connection)
        });
        self.relay.set(None);
        drop(display);
        let connection = match connected {
            Ok(connection) => connection,
            Err(error) => {
                let err = CliError {
                    exit: exit_code(error.kind),
                    response: error,
                };
                self.fail(err.clone());
                return Err(err);
            },
        };
        let closed = self.close();
        if closed != EXIT_OK {
            self.last_error = closed;
        }
        self.options = options;
        self.mode = Mode::Open {
            connection,
            watcher: None,
        };
        self.notes();
        self.rewatch();
        Ok(())
    }

    /// (Re)open the event channel on the daemon (subscribed to the default
    /// graph, if any), or the subscription of the default graph on a
    /// server.
    fn rewatch(&mut self) {
        let Mode::Open { connection, watcher } = &mut self.mode else {
            return;
        };
        *watcher = None;
        let on_daemon = matches!(connection.route(), Route::Daemon { .. });
        if connection.is_in_process() || (self.graph.is_none() && !on_daemon) {
            return;
        }
        let shared = self.shared.clone();
        let topics = [Topic::GraphChanged, Topic::Saved];
        match connection.watch(self.graph.as_deref(), &topics, move |event| shared.on_event(event)) {
            Ok(new) => *watcher = Some(new),
            Err(err) if !self.quiet =>
                eprintln!("warning: no event subscription: {}", err.message),
            Err(_) => {},
        }
    }
}

/// A `lease` control of the shell.
fn lease(
    graph: &str,
    mode: LeaseMode,
    options: &ConnectOptions,
) -> Control {
    Control::Lease {
        graph: graph.to_string(),
        mode,
        wait_ms: options.wait.map(|wait| wait.as_millis() as u64),
        ttl_ms: None,
    }
}

/// The words of a shell line; none for a blank line or a comment (`#` at
/// the start of the line).
fn line_words(line: &str) -> Result<Vec<String>, String> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok(Vec::new());
    }
    split(line)
}

/// Split a line into words: POSIX single quotes, double quotes (in which
/// `\` escapes `$`, `` ` ``, `"` and `\`) and backslash escapes outside
/// quotes. Unlike a POSIX shell, `#` inside a line is an ordinary character.
pub(crate) fn split(line: &str) -> Result<Vec<String>, String> {
    enum State {
        Between,
        Word,
        Single,
        Double,
    }
    let mut words = Vec::new();
    let mut word = String::new();
    let mut state = State::Between;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        state = match state {
            State::Between | State::Word => match c {
                c if c.is_whitespace() => {
                    if let State::Word = state {
                        words.push(std::mem::take(&mut word));
                    }
                    State::Between
                },
                '\\' => {
                    match chars.next() {
                        Some('\n') => {},
                        Some(escaped) => word.push(escaped),
                        None => return Err("unfinished escape at the end".into()),
                    }
                    State::Word
                },
                '\'' => State::Single,
                '"' => State::Double,
                c => {
                    word.push(c);
                    State::Word
                },
            },
            State::Single => match c {
                '\'' => State::Word,
                c => {
                    word.push(c);
                    State::Single
                },
            },
            State::Double => match c {
                '"' => State::Word,
                '\\' => {
                    match chars.next() {
                        Some('\n') => {},
                        Some(escaped @ ('$' | '`' | '"' | '\\')) =>
                            word.push(escaped),
                        Some(other) => {
                            word.push('\\');
                            word.push(other);
                        },
                        None => return Err("unclosed double quote".into()),
                    }
                    State::Double
                },
                c => {
                    word.push(c);
                    State::Double
                },
            },
        };
    }
    match state {
        State::Between => {},
        State::Word => words.push(word),
        State::Single => return Err("unclosed single quote".into()),
        State::Double => return Err("unclosed double quote".into()),
    }
    Ok(words)
}

/// Exit on a command line parse error; a missing `<VERTEX>` hints that
/// bash took an unquoted `#36` for a comment.
pub(crate) fn exit_on_parse_error(err: clap::Error) -> ! {
    use clap::error::{
        ContextKind,
        ContextValue,
    };
    let missing_vertex = err.kind() == ClapErrorKind::MissingRequiredArgument
        && matches!(
            err.get(ContextKind::InvalidArg),
            Some(ContextValue::Strings(args))
                if args.iter().any(|arg| arg == "<VERTEX>")
        );
    let _ = err.print();
    if missing_vertex {
        eprintln!("{VERTEX_HINT}");
    }
    std::process::exit(err.exit_code())
}

pub(crate) const VERTEX_HINT: &str =
    "hint: in bash, quote vertex references: '#36'";

/// Completion of command names, shell commands and `--flags`.
struct ShellHelper {
    commands: Vec<String>,
    flags: HashMap<String, Vec<String>>,
}

impl ShellHelper {
    fn new() -> Self {
        let line = ShellLine::command();
        let mut commands: Vec<String> =
            SHELL_COMMANDS.iter().map(|c| c.to_string()).collect();
        let mut flags = HashMap::new();
        for sub in line.get_subcommands() {
            commands.push(sub.get_name().to_string());
            flags.insert(
                sub.get_name().to_string(),
                sub.get_arguments()
                    .filter_map(|arg| arg.get_long())
                    .map(|long| format!("--{long}"))
                    .collect(),
            );
        }
        commands.push("help".into());
        commands.sort();
        Self { commands, flags }
    }
}

impl Completer for ShellHelper {
    type Candidate = String;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &rustyline::Context<'_>,
    ) -> rustyline::Result<(usize, Vec<String>)> {
        let before = &line[..pos];
        let start = before
            .rfind(char::is_whitespace)
            .map_or(0, |index| index + 1);
        let word = &before[start..];
        let candidates: Vec<String> =
            match before[..start].split_whitespace().next() {
                None => self.commands.clone(),
                Some(":format") => vec!["text".into(), "json".into()],
                Some(":events") => vec!["on".into(), "off".into()],
                Some(":daemon") => DaemonMode::NAMES.iter().map(|mode| mode.to_string()).collect(),
                Some(command) if word.starts_with('-') =>
                    self.flags.get(command).cloned().unwrap_or_default(),
                Some(_) => Vec::new(),
            };
        Ok((
            start,
            candidates
                .into_iter()
                .filter(|candidate| candidate.starts_with(word))
                .collect(),
        ))
    }
}

impl Hinter for ShellHelper {
    type Hint = String;
}

impl Highlighter for ShellHelper {}

impl Validator for ShellHelper {}

impl rustyline::Helper for ShellHelper {}

#[cfg(test)]
mod tests {
    use super::{
        line_words,
        split,
    };

    fn words(line: &str) -> Vec<String> {
        split(line).unwrap()
    }

    #[test]
    fn split_keeps_hash_inside_a_line() {
        assert_eq!(words("vertex g #3"), ["vertex", "g", "#3"]);
        assert_eq!(words("a#b #"), ["a#b", "#"]);
    }

    #[test]
    fn split_posix_quotes_and_escapes() {
        assert_eq!(words("vertex g '#3'"), ["vertex", "g", "#3"]);
        assert_eq!(words("read g \"a b\""), ["read", "g", "a b"]);
        assert_eq!(words("read g a\\ b"), ["read", "g", "a b"]);
        assert_eq!(words("'it'\\''s'"), ["it's"]);
        assert_eq!(words(r#""\"\\\$\n""#), [r#""\$\n"#]);
        assert_eq!(words("'' x"), ["", "x"]);
        assert_eq!(words("  a \t b  "), ["a", "b"]);
    }

    #[test]
    fn comment_lines_have_no_words() {
        assert!(line_words("# comment").unwrap().is_empty());
        assert!(line_words("  # comment").unwrap().is_empty());
        assert!(line_words("   ").unwrap().is_empty());
        assert_eq!(line_words("  vertex g #3 ").unwrap(), ["vertex", "g", "#3"]);
    }

    #[test]
    fn split_rejects_unclosed_quotes() {
        assert!(split("read g 'abc").is_err());
        assert!(split("read g \"abc").is_err());
        assert!(split("read g abc\\").is_err());
    }
}
