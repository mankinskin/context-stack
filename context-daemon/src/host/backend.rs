//! A host as a [`Backend`] of one caller.

use super::{
    Caller,
    ExecOptions,
    Host,
    delivery::Observer,
};
use context_api::{
    backend::Backend,
    command::{
        Request,
        Response,
    },
};

impl Host {
    /// A [`Backend`] executing as `caller` (for handlers written against
    /// `Backend`, such as the MCP tools).
    pub fn backend(
        &self,
        caller: Caller,
    ) -> HostBackend {
        HostBackend {
            host: self.clone(),
            caller,
        }
    }
}

/// [`Host::execute`] as one caller.
#[derive(Clone)]
pub struct HostBackend {
    host: Host,
    caller: Caller,
}

impl Backend for HostBackend {
    fn execute(
        &self,
        request: Request,
    ) -> Response {
        self.host.execute(self.caller, request, &ExecOptions::default())
    }

    fn execute_observed(
        &self,
        request: Request,
        on_event: Observer,
    ) -> Response {
        let opts = ExecOptions {
            on_event: Some(on_event),
            ..ExecOptions::default()
        };
        self.host.execute(self.caller, request, &opts)
    }
}
