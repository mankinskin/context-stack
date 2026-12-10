//! Types of the log commands: stored request traces in trace/v1.

use std::collections::HashMap;

use serde::{
    Deserialize,
    Serialize,
};

use crate::ts_export;


ts_export! {
    /// One stored request trace (`<graph>.ctx.logs/*.jsonl`), from its
    /// header and footer.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct LogFileInfo {
        /// The file name (not the full path).
        pub filename: String,
        /// File size in bytes.
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub size: u64,
        /// Last modified time as RFC 3339 string.
        pub modified: String,
        /// The command of the traced request.
        pub command: String,
        /// The tenant that made the request.
        #[serde(default)]
        pub tenant: Option<String>,
        /// When the request started (RFC 3339).
        #[serde(default)]
        pub started: Option<String>,
        /// Duration of the request; absent while it runs or if it was cut short.
        #[serde(default)]
        #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
        pub ms: Option<u64>,
        /// `ok` or `error`; absent without a footer.
        #[serde(default)]
        pub outcome: Option<String>,
        /// Number of records (lines) in the file.
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub records: u64,
        /// Signal groups present: `read`, `search`, `insert`, `graph`.
        #[serde(default)]
        pub groups: Vec<String>,
    }
}

ts_export! {
    /// One line of a trace/v1 file (08_TRACES.md §2). `at` is RFC 3339 with
    /// microseconds; span ids are unique within a file.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[serde(tag = "rec", rename_all = "snake_case")]
    pub enum TraceRecord {
        /// First line of a request trace.
        Header {
            v: u32,
            at: String,
            graph: String,
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            request: Option<u64>,
            tenant: Option<String>,
            command: String,
            started: String,
            daemon_version: String,
            /// Id of the live stream (`Event::Trace.trace`) of this request,
            /// unique within one daemon run.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number", optional))]
            trace: Option<u64>,
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            graph_generation_before: Option<u64>,
        },
        SpanNew {
            v: u32,
            at: String,
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            span: u64,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number", optional))]
            parent: Option<u64>,
            name: String,
            target: String,
            level: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(optional))]
            thread: Option<String>,
            #[schemars(with = "serde_json::Value")]
            #[cfg_attr(feature = "ts-gen", ts(type = "Record<string, unknown>"))]
            fields: serde_json::Value,
        },
        Enter {
            v: u32,
            at: String,
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            span: u64,
        },
        Event {
            v: u32,
            at: String,
            /// The span the event happened in, if any.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(type = "number", optional))]
            span: Option<u64>,
            /// The signal name (`read.step`) or the tracing event name.
            name: String,
            target: String,
            level: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(optional))]
            file: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            #[cfg_attr(feature = "ts-gen", ts(optional))]
            line: Option<u32>,
            #[schemars(with = "serde_json::Value")]
            #[cfg_attr(feature = "ts-gen", ts(type = "Record<string, unknown>"))]
            fields: serde_json::Value,
        },
        Exit {
            v: u32,
            at: String,
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            span: u64,
        },
        SpanClose {
            v: u32,
            at: String,
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            span: u64,
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            busy_ns: u64,
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            idle_ns: u64,
        },
        /// Last line of a finished request trace.
        Footer {
            v: u32,
            at: String,
            /// `ok` or `error`.
            outcome: String,
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            ms: u64,
            #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
            graph_generation_after: Option<u64>,
            /// Lines in the file, header and footer included.
            #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
            records: u64,
            /// Signal groups present: `read`, `search`, `insert`, `graph`.
            groups: Vec<String>,
        },
    }
}

ts_export! {
    /// Overview of a request trace.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct LogAnalysis {
        /// Number of records.
        pub records: usize,
        /// Record count by level (spans and events).
        pub by_level: HashMap<String, usize>,
        /// Event count by name (signals by their stable name).
        pub by_name: HashMap<String, usize>,
        /// The span tree, parents before children.
        pub spans: Vec<SpanNode>,
        /// Events of level ERROR.
        pub errors: Vec<TraceRecord>,
    }
}

ts_export! {
    /// A span of a request trace with its place in the tree and its times.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct SpanNode {
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub span: u64,
        #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
        pub parent: Option<u64>,
        /// Number of ancestors in the trace.
        pub depth: usize,
        pub name: String,
        pub target: String,
        #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
        pub busy_ns: Option<u64>,
        #[cfg_attr(feature = "ts-gen", ts(type = "number | null"))]
        pub idle_ns: Option<u64>,
    }
}

ts_export! {
    /// Result of deleting log files.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct LogDeleteResult {
        /// Number of log files deleted.
        pub deleted_count: usize,
        /// Total bytes freed.
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub freed_bytes: u64,
    }
}

ts_export! {
    /// Per-file results from a cross-file log search.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
    pub struct LogFileSearchResult {
        /// The log filename.
        pub filename: String,
        /// Number of matching entries in this file.
        pub matches: usize,
        /// The matching entries.
        pub entries: Vec<TraceRecord>,
    }
}

