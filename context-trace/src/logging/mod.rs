/// Utilities for test logging and tracing with automatic cleanup
pub mod tracing_utils;

// Moved to `context-telemetry`; re-exported at the old paths.
pub use context_telemetry::{
    compact_format,
    format_utils,
}; // until E3

/// Typed debug wrapper that includes full type paths
pub mod typed_debug;

// Re-export commonly used items for convenience
pub use compact_format::{
    Compact,
    CompactFormat,
    format_mode,
    write_indent,
};
pub use format_utils::{
    PrettyDebug,
    pretty,
};
pub use tracing_utils::{
    CaptureDispatch,
    FlushingWriter,
    PrettyJsonWriter,
    SignatureStore,
    SpanFieldFormatter,
    SpecialFieldExtractor,
    TestTracing,
    TracingConfig,
    build_capture_dispatch,
    new_signature_store,
};
pub use typed_debug::TypedDebug;
