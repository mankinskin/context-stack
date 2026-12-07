//! The in-process backend: a session of the caller's own.

use std::{
    path::PathBuf,
    sync::Arc,
};

use super::{
    ConnectOptions,
    Connection,
    Lifetime,
    Route,
    lock::daemon_running,
};
use crate::{
    Backend,
    ErrorKind,
    Event,
    EventSink,
    Outcome,
    Request,
    Response,
    SaveMode,
    Session,
    SessionConfig,
};

/// The in-process session of `options`, configured by the lifetime.
pub(super) fn in_process(options: ConnectOptions) -> Connection {
    let mut config = SessionConfig::new(&options.store);
    config.allow_fs = options.local.allow_fs.clone();
    config.allow_graph_paths = options.local.allow_graph_paths;
    config.render_cap = options.local.render_cap;
    config.lock_wait = options.wait;
    match options.lifetime {
        Lifetime::OneShot => {
            config.keep_open = false;
            config.save = SaveMode::OnWrite;
        },
        Lifetime::LongLived => {
            config.keep_open = true;
            config.lease = true;
            config.idle_evict = options.local.idle_evict;
        },
    }
    let mut session = Session::new(config);
    if let Some(sink) = options.events.clone() {
        // Only waits: progress reaches callers through `execute_observed`.
        session.set_event_sink(Arc::new(move |event: &Event| {
            if matches!(event, Event::Wait { .. } | Event::WaitEnd { .. }) {
                sink(event);
            }
        }));
    }
    let session = Arc::new(session);
    let backend = Arc::new(InProcess {
        session: session.clone(),
        store: options.store.clone(),
        program: options.program.clone(),
    });
    Connection::new(Route::InProcess, backend, Some(session), None, options, Vec::new())
}

/// The in-process backend: the session, with instructions on graphs the
/// store daemon holds.
pub(super) struct InProcess {
    session: Arc<Session>,
    store: PathBuf,
    program: String,
}

impl InProcess {
    fn explain(
        &self,
        graph: Option<String>,
        mut response: Response,
    ) -> Response {
        if let Outcome::Error(error) = &mut response.outcome
            && error.kind == ErrorKind::Locked
            && error.message.contains("locked by another process")
            && let Some(graph) = graph
            && daemon_running(&self.store).unwrap_or(false)
        {
            let pid = error.holder.as_ref().and_then(|holder| holder.pid);
            error.message = format!(
                "graph {graph} is locked by the store daemon{}",
                pid.map(|pid| format!(" (pid {pid})")).unwrap_or_default()
            );
            error.hints = vec![
                "to use the daemon: run the command without `--daemon off` (default --daemon auto)".into(),
                format!("to release the graph: {} close {graph}", self.program),
            ];
            error.hint = error.hints.first().cloned();
        }
        response
    }
}

impl Backend for InProcess {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        let graph = request.command.graph().map(str::to_string);
        self.explain(graph, self.session.execute(request))
    }

    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        let graph = request.command.graph().map(str::to_string);
        self.explain(graph, self.session.execute_observed(request, on_event))
    }
}
