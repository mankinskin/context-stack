//! `context-api` — the protocol, client and display layer of the context
//! stack, shared by every crate.
//!
//! Clients (CLI, shell, MCP server) send [`Request`]s to the store daemon
//! through a [`Backend`] (see `connect`, feature `client`) and get a
//! [`Response`]. The daemon (`context_daemon::Graphs`, hosted by
//! `context-http`) executes them: it owns the store of graphs
//! (`<store>/<name>.ctx`), reads text into them with `context_read::read`
//! (the only mutation), searches them with `context-search`, and renders
//! small graphs. This crate does not depend on the graph crates.
//!
//! ```text
//! context-cli / shell ─┐
//! context-mcp ─────────┴──► Request ──► context-http ──► context_daemon::Graphs::execute -> Response
//!                                                              │
//!                                          context-read · context-search · context-trace
//! ```
//!
//! Plan: `agents/plans/20261126_PLAN_CONTEXT_TOOLS/`.

pub mod backend;
pub mod command;
pub mod daemon;
pub mod display;
pub mod error;
pub mod event;
pub mod input;
pub mod observe;
pub mod progress;
#[cfg(all(unix, feature = "test-api"))]
pub mod testing;
pub mod types;
pub mod util;

// The modules of the daemon side keep their paths from before `daemon/`.
#[cfg(feature = "client")]
pub use self::daemon::{
    client,
    connect,
};
pub use self::daemon::{
    control,
    framed,
};
#[cfg(feature = "client")]
pub use self::connect::{
    ConnectOptions,
    Connection,
    DaemonMode,
    Lifetime,
    Route,
    connect,
};
pub use self::{
    backend::Backend,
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
    observe::{
        OBSERVE_HEADER,
        ObserveToken,
    },
    progress::{
        Eta,
        PlannedInput,
        ProgressPhase,
        ProgressSnapshot,
        ProgressTracker,
        ProgressView,
        ReadPlan,
        holder_text,
        plan_read,
        unique_request_id,
        wait_text,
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
