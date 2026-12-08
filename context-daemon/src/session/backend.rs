//! [`Session`] as a [`Backend`].

use context_api::{
    backend::Backend,
    command::{
        Request,
        Response,
    },
    event::EventSink,
};

use super::Session;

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
