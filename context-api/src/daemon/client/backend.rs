//! A [`RemoteBackend`] as a [`Backend`].

use super::{
    RemoteBackend,
    reply::error,
};
use crate::{
    Backend,
    ErrorKind,
    EventSink,
    Request,
    Response,
    progress::unique_request_id,
};

impl Backend for RemoteBackend {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        let id = request.id;
        let body = match serde_json::to_string(&request) {
            Ok(body) => body,
            Err(err) =>
                return Response::error(
                    id,
                    error(
                        ErrorKind::Internal,
                        format!("cannot encode request: {err}"),
                        None,
                    ),
                ),
        };
        let write = request.command.is_mutation();
        self.send_request(id, |credential| self.execute_once(id, &body, write, credential))
    }

    /// Runs the request under a fresh wire id (a caller's id may be shared
    /// by concurrent calls) and forwards the progress and wait events of
    /// exactly that id; the response carries the caller's id. Events still
    /// in flight when the response arrives may be dropped.
    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        let Some(graph) = request.command.graph().map(str::to_string) else {
            return self.execute(request);
        };
        let Request { id, command } = request;
        let wire = unique_request_id();
        let watcher = self
            .watch_request(&graph, wire, move |event| on_event(&event))
            .map_err(|err| {
                tracing::warn!(
                    "no read progress from {}: {}",
                    self.url,
                    err.message
                )
            })
            .ok();
        let mut response = self.execute(Request {
            id: Some(wire),
            command,
        });
        drop(watcher);
        response.id = id;
        response
    }
}
