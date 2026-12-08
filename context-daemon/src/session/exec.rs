//! Running one request: panic isolation, events and the save policy.

use std::thread;

use super::Session;
use crate::ops::read::SignalSink;
use context_api::{
    command::{
        Request,
        Response,
    },
    error::ApiError,
    event::EventSink,
};

/// Stack of the thread every command runs on.
const COMMAND_STACK_SIZE: usize = 256 << 20;

impl Session {
    /// Run a request. Panics of the algorithms are caught: the in-memory
    /// state of the affected graph is dropped (the next command reloads its
    /// last save) and an internal error is returned.
    pub fn execute(
        &self,
        request: Request,
    ) -> Response {
        self.execute_with(request, None, None)
    }

    /// [`Self::execute`], additionally sending the `ReadProgress` events of
    /// this request (and only those) to `on_event`. The session's global
    /// sink still receives every event.
    pub fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        self.execute_with(request, Some(on_event), None)
    }

    pub(crate) fn execute_signals(&self, request: Request, on_signal: SignalSink) -> Response {
        self.execute_with(request, None, Some(on_signal))
    }

    fn execute_with(
        &self,
        request: Request,
        observed: Option<EventSink>,
        signals: Option<SignalSink>,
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
        // The algorithms recurse over the nesting depth of the graph, which
        // grows with repetitive input, so commands run on a thread with a
        // large (lazily committed) stack; a panic there is caught by `join`.
        let joined = thread::scope(|scope| {
            thread::Builder::new()
                .name("context-command".into())
                .stack_size(COMMAND_STACK_SIZE)
                .spawn_scoped(scope, || self.run(id, command, observed.as_ref(), signals.as_ref()))
                .map(|handle| handle.join())
        });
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
        if let Some(slot) = graph.as_deref().and_then(|g| self.store.resolve(g).ok()).and_then(|l| self.open_slot(&l)) {
            slot.touch();
        }
        Response::from_result(id, result)
    }
}
