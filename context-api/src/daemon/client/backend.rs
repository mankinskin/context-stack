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
    ObserveToken,
};

impl Backend for RemoteBackend {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        self.execute_with(request, None)
    }

    /// Runs the request under a fresh [`ObserveToken`] and forwards its
    /// `progress` events. Events still in flight when the response arrives
    /// may be dropped.
    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        let token = ObserveToken::generate();
        let _watcher = self
            .watch_request(&token, move |event| on_event(&event))
            .map_err(|err| tracing::warn!("no progress from {}: {}", self.url, err.message))
            .ok();
        self.execute_with(request, Some(&token))
    }
}

impl RemoteBackend {
    /// [`Backend::execute`] with a token that names the request's `progress`
    /// stream for [`Self::watch_request`].
    pub fn execute_with(
        &self,
        request: Request,
        observe: Option<&ObserveToken>,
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
        self.send_request(id, |credential| self.execute_once(id, &body, write, credential, observe))
    }
}
