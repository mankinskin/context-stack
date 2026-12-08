//! `context-api` — the command API of the context stack.
//!
//! Every tool (CLI, shell, HTTP/WebSocket server, MCP server) sends a
//! [`Request`] to a [`Session`] (in process or through a server) and gets a
//! [`Response`]. The session owns a store of graphs (`<store>/<name>.ctx`),
//! reads text into them with `context_read::read` (the only mutation),
//! searches them with `context-search`, and renders small graphs.
//!
//! ```text
//! context-cli / shell ─┐
//! context-http ────────┼──► Session::execute(Request) -> Response
//! context-mcp ─────────┘          │
//!                     context-read · context-search · context-trace
//! ```
//!
//! Plan: `agents/plans/20261126_PLAN_CONTEXT_TOOLS/`.

pub mod ascii_graph;
mod base64;
pub mod command;
pub mod daemon;
pub mod display;
pub mod error;
pub mod event;
mod ops;
pub mod progress;
pub mod session;
pub mod store;
#[cfg(all(unix, feature = "test-api"))]
pub mod testing;
pub mod types;
pub mod util;

#[cfg(feature = "logs")]
pub mod logs;
// The log tooling keeps its paths from before `logs/`.
#[cfg(feature = "logs")]
pub use self::logs::{
    jq,
    log_parser,
    tracing_capture,
};

// The modules of the daemon side keep their paths from before `daemon/`.
#[cfg(feature = "client")]
pub use self::daemon::{
    client,
    connect,
};
pub use self::daemon::{
    control,
    host,
};
#[cfg(feature = "client")]
pub use self::connect::{
    ConnectOptions,
    Connection,
    DaemonMode,
    Lifetime,
    LocalOptions,
    Route,
    connect,
};
pub use self::{
    command::{
        Command,
        CommandResult,
        Outcome,
        Request,
        Response,
    },
    control::{
        Control,
        ControlOutcome,
        ControlReply,
        ControlRequest,
        ControlResponse,
        DaemonInfo,
        DaemonSave,
        DaemonSettings,
        DaemonStatus,
        GraphStatus,
        LeaseInfo,
        LeaseMode,
        ListenerInfo,
        PROTOCOL_VERSION,
        QueueEntry,
        Secret,
        TenantInfo,
        TenantKind,
        TokenEntry,
        TokenPermission,
        WaitHolder,
        WaitReason,
    },
    error::{
        ApiError,
        ErrorKind,
        ErrorResponse,
    },
    event::{
        Event,
        EventSink,
        ReadPhase,
        Topic,
    },
    host::{
        Caller,
        Clock,
        ExecOptions,
        Host,
        HostConfig,
        HostTiming,
        SystemClock,
        TenantId,
    },
    progress::{
        Eta,
        PlannedInput,
        ProgressPhase,
        ProgressSnapshot,
        ProgressTracker,
        ReadPlan,
        holder_text,
        plan_read,
        unique_request_id,
        wait_text,
    },
    session::{
        Backend,
        SaveMode,
        Session,
        SessionConfig,
    },
};

/// Canonical `export_to` path for ts-rs (`#[ts(export_to = "...")]`),
/// relative to `<crate>/bindings/`. Must match [`ts_export!`].
pub const TS_EXPORT_DIR: &str =
    "../../packages/context-types/src/generated/";

/// Derives and exports a TypeScript type via ts-rs (feature `ts-gen`) for
/// every wrapped item, keeping the export path in one place.
#[macro_export]
macro_rules! ts_export {
    ($($item:item)*) => {
        $(
            #[cfg_attr(feature = "ts-gen", derive(ts_rs::TS))]
            #[cfg_attr(
                feature = "ts-gen",
                ts(export, export_to = "../../packages/context-types/src/generated/")
            )]
            $item
        )*
    };
}
