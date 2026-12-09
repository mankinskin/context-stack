//! [`Graphs`] as a [`Backend`].

use context_api::{
    backend::Backend,
    command::{
        Request,
        Response,
    },
    event::EventSink,
};

use super::Graphs;

impl Backend for Graphs {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        Graphs::execute(self, request)
    }

    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        Graphs::execute_observed(self, request, on_event)
    }
}
