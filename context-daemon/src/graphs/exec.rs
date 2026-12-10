//! Running one request: panic isolation, events and the save policy.

use tracing::Span;

use super::{
    Graphs,
    PendingInputs,
    PendingSource,
};
use context_api::{
    command::{
        Request,
        Response,
    },
    error::ApiError,
};
use context_telemetry::{
    fields,
    spawn_in,
};

/// Stack of the thread every command runs on.
const COMMAND_STACK_SIZE: usize = 256 << 20;

impl Graphs {
    /// Run a request inside the current span (the request span of the
    /// host; a request span of its own when none is entered). Panics of the
    /// algorithms are caught: the in-memory state of the affected graph is
    /// dropped (the next command reloads its last save) and an internal
    /// error is returned.
    pub fn execute(
        &self,
        request: Request,
    ) -> Response {
        self.execute_with(request, PendingInputs::none())
    }

    /// [`Self::execute`] for a request that runs beside reads of the graph:
    /// `pending` yields the roots those reads finished so far.
    pub fn execute_with(
        &self,
        request: Request,
        pending: PendingSource,
    ) -> Response {
        let Request { id, command } = request;
        self.evict_idle();
        let graph = command.graph().map(str::to_string);
        let checked = match &graph {
            Some(graph) => self.check_graph_ref(graph),
            None => Ok(()),
        };
        if let Err(err) = checked {
            return Response::from_result(id, Err(err));
        }
        let span = match Span::current() {
            span if span.is_none() => tracing::debug_span!(
                "request",
                { fields::REQUEST } = id,
                { fields::COMMAND } = command.name(),
            ),
            span => span,
        };
        // The algorithms recurse over the nesting depth of the graph, which
        // grows with repetitive input, so commands run on a thread with a
        // large (lazily committed) stack; a panic there is caught by `join`.
        let graphs = self.clone();
        let joined = spawn_in(span, "context-command", COMMAND_STACK_SIZE, move || graphs.run(command, &pending))
            .map(|handle| handle.join());
        let result = match joined {
            Ok(Ok(result)) => result,
            Ok(Err(payload)) => {
                let message = payload
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".into());
                if let Some(graph) = &graph {
                    self.forget(graph);
                }
                Err(ApiError::Internal(format!(
                    "command panicked: {message}; unsaved changes of the graph were dropped"
                )))
            },
            Err(err) => Err(ApiError::Internal(format!("cannot start command thread: {err}"))),
        };
        if let Some(slot) = graph.as_deref().and_then(|g| self.store.resolve(g).ok()).and_then(|l| self.find_loaded(&l)) {
            slot.touch();
        }
        Response::from_result(id, result)
    }
}
