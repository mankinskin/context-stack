use std::sync::atomic::Ordering;

use context_api::{
    CommandResult,
    ConnectOptions,
    Control,
    ControlReply,
    DaemonMode,
    LeaseMode,
    Outcome,
    Request,
    Response,
    Route,
    Topic,
    util::{
        sync::lock,
        time::approx,
    },
};

use super::{
    helper::SHELL_COMMANDS,
    Flow,
    Mode,
    Shell,
};
use crate::{
    args::OutputFormat,
    error::{
        CliError,
        EXIT_OK,
        exit_code,
    },
    progress::{
        self,
        ProgressDisplay,
    },
};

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

impl Shell {
    pub(super) fn command(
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
        let prepared = match crate::run::prepare(
            &command,
            format,
            Some(&sub),
            &mut std::io::empty(),
            true,
        ) {
            Ok(prepared) => prepared,
            Err(err) => {
                crate::run::report_error(&err.response, err.exit, format);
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
        let display = crate::run::start_display(&prepared.command, prepared.input_bytes, self.quiet);
        self.relay.set(display.as_ref().map(ProgressDisplay::sink));
        let request = Request::new(prepared.command);
        let response = match &self.mode {
            Mode::Open { connection, .. } =>
                crate::run::execute(connection, request, display.as_ref(), self.quiet),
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
            crate::run::finish(command.name(), response, &prepared.post, format);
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
    pub(super) fn setting(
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
                            .map(|ttl| format!(", ends in {}", approx(std::time::Duration::from_millis(ttl))))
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
            crate::run::print_notes(connection, self.quiet, &mut self.hinted);
        }
    }

    /// Connect with `options` and switch to the new connection; the old
    /// one stays if that fails. A server must answer first.
    pub(super) fn switch(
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
    pub(super) fn rewatch(&mut self) {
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
