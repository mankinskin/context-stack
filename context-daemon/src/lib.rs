//! The store daemon: hosts graphs for many tenants ([`Host`]) and is the
//! only crate that opens graphs ([`Graphs`], `ops`, [`store`], `logs`).
//! Only `context-http` runs it.
//!
//! ```text
//! context-cli / shell ─┐
//! context-mcp ─────────┼──► context-http ──► Host ──► Graphs::execute(Request) -> Response
//!                      │                                  │
//!                      │      context-read · context-search · context-render · context-format
//! ```

pub mod host;
mod ops;
pub mod graphs;
pub mod signals;
#[cfg(all(test, feature = "ts-gen"))]
mod ts_signals;
pub mod store;
mod work;

mod traces;

#[cfg(feature = "logs")]
pub mod logs;
// The log tooling keeps its paths from before `logs/`.
#[cfg(feature = "logs")]
pub use self::logs::{
    jq,
    log_parser,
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
        RequestObserver,
        SystemClock,
        TenantId,
        TraceWatch,
    },
    graphs::{
        SaveMode,
        Graphs,
        GraphsConfig,
    },
};
