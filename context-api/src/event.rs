//! Events pushed to subscribers (server WebSocket, shell, viewer).

use serde::{
    Deserialize,
    Serialize,
};

use crate::{
    control::{
        WaitHolder,
        WaitReason,
    },
    ts_export,
    types::logs::TraceRecord,
};

ts_export! {
    /// Event topics a client can subscribe to.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum Topic {
        GraphChanged,
        /// Progress of a request, delivered only on its own event route.
        Progress,
        Saved,
        /// Live trace/v1 records of requests (`Event::Trace`); not part of
        /// "all topics", and it needs what the log commands need.
        Trace,
        /// A write or exclusive lease is in progress.
        GraphBusy,
    }

    /// What a request is doing now.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum ProgressPhase {
        Starting,
        Blocked,
        Loading,
        Reading,
        Running,
        Saving,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum ProgressUnit {
        Chars,
        Bytes,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct Amount {
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub done: u64,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub total: u64,
        pub unit: ProgressUnit,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct ItemProgress {
        pub index: usize,
        pub count: usize,
        pub label: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct Blocked {
        pub reason: WaitReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub holder: Option<WaitHolder>,
        pub position: usize,
    }

    /// An event about a graph.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(tag = "event", rename_all = "snake_case")]
    pub enum Event {
        /// A mutating command changed the graph.
        GraphChanged {
            graph: String,
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            generation: u64,
            vertex_count: usize,
            new_inputs: Vec<u32>,
        },
        Saved {
            graph: String,
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            generation: u64,
        },
        /// The subscriber fell behind; `skipped` events were dropped.
        Lagged {
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            skipped: u64,
        },
        /// Sent to all tenants leasing the graph when a write or an
        /// exclusive lease starts.
        GraphBusy {
            graph: String,
            holder: WaitHolder,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            eta_ms: Option<u64>,
        },
        /// The phase and whole-request estimate, computed by the daemon.
        Progress {
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            request_id: Option<u64>,
            graph: String,
            phase: ProgressPhase,
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            elapsed_ms: u64,
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            remaining_ms: u64,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(optional))]
            amount: Option<Amount>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(optional))]
            item: Option<ItemProgress>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(optional))]
            blocked: Option<Blocked>,
        },
        /// One trace/v1 line of a running request (08_TRACES.md §4): the line
        /// its trace file gets, without the `header` and `footer`. The
        /// `span_close` of the request's own span (`span` 1) ends the stream.
        Trace {
            graph: String,
            /// The request id of the caller (not unique: HTTP routes have
            /// none, WebSocket clients choose theirs).
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            request: Option<u64>,
            /// Identifies the stream of one request; span ids of records
            /// are unique only within it. Equals `trace` in the header of
            /// the request's trace file.
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            trace: u64,
            record: TraceRecord,
        },
        /// An event this version does not know (a newer peer); ignore it.
        #[serde(other)]
        Unknown,
    }
}

impl Event {
    pub fn topic(&self) -> Option<Topic> {
        match self {
            Event::Progress { .. } => Some(Topic::Progress),
            Event::GraphChanged { .. } => Some(Topic::GraphChanged),
            Event::Saved { .. } => Some(Topic::Saved),
            Event::GraphBusy { .. } => Some(Topic::GraphBusy),
            Event::Trace { .. } => Some(Topic::Trace),
            Event::Lagged { .. } | Event::Unknown => None,
        }
    }

    pub fn graph(&self) -> Option<&str> {
        match self {
            Event::Progress { graph, .. }
            | Event::GraphChanged { graph, .. }
            | Event::Saved { graph, .. }
            | Event::GraphBusy { graph, .. }
            | Event::Trace { graph, .. } => Some(graph),
            Event::Lagged { .. } | Event::Unknown => None,
        }
    }
}

/// Receiver of session events. It is called synchronously, possibly in the
/// middle of a graph operation, so it must not block; a sink given to a
/// `context_daemon::Host` must also not call back into that host (forward the
/// event to a queue instead).
pub type EventSink = std::sync::Arc<dyn Fn(&Event) + Send + Sync>;
