//! Tracing setup utilities for tests
//!
//! Provides per-test logging to files with automatic cleanup on success.
//! Logs are written to `<target-dir>/test-logs/<test_name>.log` and deleted if the test passes.
//! The target directory is automatically detected from the Cargo build environment.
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
    TracingConfig,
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

    // With graph and config
    ($graph:expr, $config:expr) => {{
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
        #[cfg(any(test, feature = "test-api"))]
        let _tracing = {
            $crate::logging::tracing_utils::TestTracing::init_with_config_and_graph(
                test_name, $config, $graph
            )
        };
        #[cfg(not(any(test, feature = "test-api")))]
        let _tracing = {
            // Fallback - just use config if test_graph is not available
            $crate::logging::tracing_utils::TestTracing::init_with_config(
                test_name, $config
            )
        };
        $crate::__tracing::info!(test_name = %test_name, "test started");
        _tracing
    }};

    // Internal rule to detect graph vs config
    (@detect $test_name:expr, $arg:expr) => {{
        // This is a bit of a hack, but we try to call init_with_graph
        // and if that fails to compile, the user should use the two-arg form
        let test_name = $test_name;
        #[cfg(any(test, feature = "test-api"))]
        let _tracing = {
            $crate::logging::tracing_utils::TestTracing::init_with_graph(
                test_name, $arg
            )
        };
        #[cfg(not(any(test, feature = "test-api")))]
        let _tracing = {
            // Fallback to config-based init if test_graph is not available
            $crate::logging::tracing_utils::TestTracing::init_with_config(
                test_name, $arg
            )
        };
        $crate::__tracing::info!(test_name = %test_name, "test started");
        _tracing
    }};
}
