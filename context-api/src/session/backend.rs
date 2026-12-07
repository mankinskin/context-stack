//! The [`Backend`] seam every transport executes requests through.

use super::Session;
use crate::{
    command::{
        Request,
        Response,
    },
    event::EventSink,
};

/// Executes requests in process or on a server. Implementations are
/// shared between threads and run requests concurrently.
pub trait Backend: Send + Sync {
    fn execute(
        &self,
        request: Request,
    ) -> Response;

    /// [`Self::execute`], sending the `ReadProgress` events of this request
    /// (and only those) to `on_event`. The default sends none.
    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        let _ = on_event;
        self.execute(request)
    }
}

impl Backend for Session {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        Session::execute(self, request)
    }

    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        Session::execute_observed(self, request, on_event)
    }
}
