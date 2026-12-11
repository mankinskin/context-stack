//! Tracing setup utilities for tests
//!
//! `init_test_tracing!` wraps `context_telemetry::test::span` until E3: a
//! test's events are recorded in memory and written to
//! `<target-dir>/test-logs/<crate>/<test>.jsonl` if the test fails (always
//! with `CONTEXT_TRACE=1`).
//!

// Internal modules
pub mod graph_ref;
mod test_tracing;

// Re-export public API
pub use context_telemetry::tracing_utils::{
    CaptureDispatch,
    CorrelationFields,
    FlushingWriter,
    PrettyJsonWriter,
    SignatureStore,
    SpanFieldFormatter,
    SpecialFieldExtractor,
    build_capture_dispatch,
    capture,
    current_correlation_fields,
    new_signature_store,
}; // until E3
pub use test_tracing::TestTracing;

/// Convenience macro to initialize tracing for a test
///
/// # Examples
///
/// Basic usage:
/// ```no_run
/// use context_trace::init_test_tracing;
///
/// #[test]
/// fn my_test() {
///     let _tracing = init_test_tracing!();
///     // Your test code
/// }
/// ```
///
/// With a test graph (automatically registers and clears on drop), any
/// graph implementing [`AsGraphRef`](graph_ref::AsGraphRef) can be passed as
/// `init_test_tracing!(graph)`; the row-model example lives in
/// `context_trace_legacy::graph::test_graph::as_graph_ref`.
#[macro_export]
macro_rules! init_test_tracing {
    // No arguments - basic initialization
    () => {{
        // Extract test name from function
        let test_name = {
            fn f() {}
            fn type_name_of<T>(_: T) -> &'static str {
                std::any::type_name::<T>()
            }
            let name = type_name_of(f);
            // Extract function name from the path
            name.strip_suffix("::f")
                .and_then(|s| s.split("::").last())
                .unwrap_or("unknown")
        };
        let _tracing = $crate::logging::tracing_utils::TestTracing::init(test_name);
        // Emit an event at the macro call site to record the test file and line.
        // Because this tracing::info! call is inside a macro_rules! body, it
        // expands at the call site, so file!() and line!() capture the test location.
        $crate::__tracing::info!(test_name = %test_name, "test started");
        _tracing
    }};

    // With graph only
    ($graph:expr) => {{
        let test_name = {
            fn f() {}
            fn type_name_of<T>(_: T) -> &'static str {
                std::any::type_name::<T>()
            }
            let name = type_name_of(f);
            name.strip_suffix("::f")
                .and_then(|s| s.split("::").last())
                .unwrap_or("unknown")
        };
        // Try to detect if this is a graph or config
        // If it has a .graph() method or is &Hypergraph, treat as graph
        $crate::init_test_tracing!(@detect test_name, $graph)
    }};

    // Internal rule: register the graph and initialize
    (@detect $test_name:expr, $arg:expr) => {{
        let test_name = $test_name;
        let _tracing = $crate::logging::tracing_utils::TestTracing::init_with_graph(
            test_name, $arg
        );
        $crate::__tracing::info!(test_name = %test_name, "test started");
        _tracing
    }};
}
