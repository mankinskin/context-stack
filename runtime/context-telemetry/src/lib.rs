#![doc = include_str!("../README.md")]

#[cfg(feature = "ts")]
extern crate self as context_telemetry;

pub mod compact_format;
mod config;
mod deferred;
pub mod fields;
pub mod format_utils;
mod init;
mod layer;
pub mod layers;
mod signal;
mod sink;
mod spawn;
pub mod test;
pub mod tracing_utils;

#[doc(hidden)]
pub use signal::field_value as __field_value;
#[doc(hidden)]
pub use tracing as __tracing;
#[cfg(feature = "ts")]
#[doc(hidden)]
pub use ts_rs as __ts_rs;

pub use config::{
    CaptureConfig,
    ConsoleConfig,
    ConsoleOutput,
    Locations,
    Overrides,
    Profile,
    TelemetryConfig,
    TraceConfig,
    load,
    load_with,
};
pub use deferred::defer;
#[doc(hidden)]
pub use deferred::with_deferred as __with_deferred;
pub use fields::{
    Field,
    FieldValue,
    Fields,
};
pub use init::{
    Configure,
    InitError,
    Telemetry,
    capture,
    init,
};
pub use layer::{
    SinkLayer,
    attach,
    sinks_available,
};
pub use signal::Signal;
pub use sink::{
    Interest,
    Record,
    RecordKind,
    Recorder,
    Sink,
    TelemetryError,
    from_fn,
    record_current,
};
pub use spawn::spawn_in;
pub use tracing_utils::build_capture_dispatch;
