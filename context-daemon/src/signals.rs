//! Signals of the request lifecycle (target `context::request`), emitted by
//! graph code inside the request span.

use context_telemetry::signals;

signals! {
    /// The graph of the request was created by the request.
    #[signal(name = "request.created", target = "context::request", level = DEBUG)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RequestCreated {}

    /// The graph is being saved at the end of a read.
    #[signal(name = "request.saving", target = "context::request", level = DEBUG)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RequestSaving {}
}
