//! Signals of the daemon: the request lifecycle (target `context::request`,
//! emitted inside the request span) and the host (target `context::host`,
//! emitted inside the `host` span).

use context_telemetry::{
    Field,
    FieldValue,
    signals,
};
use tracing::field::Value;

/// What the host decided about a request that asks for a graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// It runs now.
    Granted,
    /// It waits behind a lease, a writer, a load or a close.
    Queued,
    /// It failed (`Busy`, `Closed`, queue limit or an error).
    Rejected,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Queued => "queued",
            Self::Rejected => "rejected",
        }
    }
}

impl FieldValue for Decision {
    fn as_value(&self) -> impl Value + '_ {
        self.as_str()
    }

    fn parse(field: &Field) -> Option<Self> {
        match field.as_str()? {
            "granted" => Some(Self::Granted),
            "queued" => Some(Self::Queued),
            "rejected" => Some(Self::Rejected),
            _ => None,
        }
    }
}

signals! {
    /// The graph of the request was created by the request.
    #[signal(name = "request.created", target = "context::request", level = DEBUG)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RequestCreated {}

    /// The graph is being saved at the end of a read.
    #[signal(name = "request.saving", target = "context::request", level = DEBUG)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RequestSaving {}

    /// The request ran; `ms` is the time of the graph call, not of any wait.
    #[signal(name = "request.finished", target = "context::request", level = INFO)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RequestFinished {
        pub ok: bool,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub ms: u64,
    }

    /// One decision of the admission of a request (`position`: places
    /// ahead in the writer queue, 0 when it does not queue).
    #[signal(name = "host.admission", target = "context::host", level = DEBUG)]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Admission {
        #[cfg_attr(feature = "ts-gen", ts(type = "number", optional))]
        pub request: Option<u64>,
        pub graph: String,
        #[cfg_attr(feature = "ts-gen", ts(type = "\"granted\" | \"queued\" | \"rejected\""))]
        pub decision: Decision,
        pub position: usize,
    }

    /// A waiting request reports (or repeats) why it waits.
    #[signal(name = "host.wait", target = "context::host", level = DEBUG)]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct HostWait {
        #[cfg_attr(feature = "ts-gen", ts(type = "number", optional))]
        pub request: Option<u64>,
        pub graph: String,
        pub reason: String,
        pub position: usize,
        #[cfg_attr(feature = "ts-gen", ts(type = "number", optional))]
        pub eta_ms: Option<u64>,
    }

    /// A request that had waited stopped waiting.
    #[signal(name = "host.wait_end", target = "context::host", level = DEBUG)]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct HostWaitEnd {
        #[cfg_attr(feature = "ts-gen", ts(type = "number", optional))]
        pub request: Option<u64>,
        pub graph: String,
    }

    /// A lease was `granted`, `released` or `expired`.
    #[signal(name = "host.lease", target = "context::host", level = DEBUG)]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct LeaseChange {
        pub tenant: String,
        pub graph: String,
        pub action: String,
        pub mode: String,
    }

    /// A tenant session `hello`, `ended` or `expired`.
    #[signal(name = "host.session", target = "context::host", level = INFO)]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Session {
        pub tenant: String,
        pub event: String,
    }

    /// The host `draining` (shutdown or idle exit begun), `resumed` (it did
    /// not complete) or `unloaded` (all graphs saved and unloaded; `graphs`
    /// are the ones that stay loaded because saving them failed).
    #[signal(name = "host.lifecycle", target = "context::host", level = INFO)]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Lifecycle {
        pub phase: String,
        pub graphs: usize,
    }

    /// The periodic reap ended tenants or unloaded graphs.
    #[signal(name = "host.reap", target = "context::host", level = DEBUG)]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Reap {
        pub tenants: usize,
        pub unloaded: usize,
        pub failed: usize,
    }

    /// The work tracker of a request entered `phase` (`Loading`, `Running`,
    /// `Reading` or `Saving`).
    #[signal(name = "host.work", target = "context::host", level = TRACE)]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct WorkTransition {
        #[cfg_attr(feature = "ts-gen", ts(type = "number", optional))]
        pub request: Option<u64>,
        pub phase: String,
    }

    /// A measured work sample and the model fitted with it.
    #[signal(name = "measure.sample", target = "context::measure", level = TRACE)]
    #[derive(Clone, Debug, PartialEq)]
    pub struct MeasureSample {
        pub graph: String,
        pub kind: String,
        pub x: f64,
        pub seconds: f64,
        pub c: f64,
        pub p: f64,
    }
}
