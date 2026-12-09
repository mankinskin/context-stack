//! The store daemon: hosts graphs for many tenants ([`Host`]) and is the
//! only crate that opens graphs ([`Session`], `ops`, [`store`], `logs`).
//! Only `context-http` runs it.
//!
//! ```text
//! context-cli / shell ─┐
//! context-mcp ─────────┼──► context-http ──► Host ──► Session::execute(Request) -> Response
//!                      │                                  │
//!                      │            context-read · context-search · context-trace
//! ```

pub mod ascii_graph;
mod base64;
pub mod host;
mod ops;
pub mod session;
pub mod store;
mod work;

#[cfg(feature = "logs")]
pub mod logs;
// The log tooling keeps its paths from before `logs/`.
#[cfg(feature = "logs")]
pub use self::logs::{
    jq,
    log_parser,
    tracing_capture,
};

pub use self::{
    host::{
        Caller,
        ChannelId,
        Clock,
        ExecOptions,
        Host,
        HostBackend,
        HostConfig,
        HostTiming,
        Reaped,
        Registration,
        SystemClock,
        TenantId,
    },
    session::{
        SaveMode,
        Session,
        SessionConfig,
    },
};
