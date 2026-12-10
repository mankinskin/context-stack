//! `TestTracing`: the `init_test_tracing!` guard, a wrapper of
//! `context_telemetry::test::span` until E3.

use std::path::PathBuf;

use context_telemetry::test::{
    SpanGuard,
    span,
};

#[cfg(any(test, feature = "test-api"))]
use super::graph_ref::AsGraphRef;

/// Guard of one test: its events are recorded in memory and written to
/// `<target>/test-logs/<crate>/<test>.jsonl` if the test fails (always
/// with `CONTEXT_TRACE=1`). Also clears a registered test graph on drop.
pub struct TestTracing {
    guard: SpanGuard,
    clear_test_graph_on_drop: bool,
}

impl TestTracing {
    /// Initialize tracing for a test
    ///
    /// # Example
    /// ```no_run
    /// use context_trace::logging::tracing_utils::TestTracing;
    ///
    /// #[test]
    /// fn my_test() {
    ///     let _tracing = TestTracing::init("my_test");
    /// }
    /// ```
    pub fn init(test_name: &str) -> Self {
        Self::new(test_name, false)
    }

    /// Initialize tracing and register a test graph (any
    /// [`AsGraphRef`]; row-model example in
    /// `context_trace_legacy::graph::test_graph::as_graph_ref`).
    #[cfg(any(test, feature = "test-api"))]
    pub fn init_with_graph<G>(
        test_name: &str,
        graph: impl AsGraphRef<G>,
    ) -> Self
    where
        G: crate::graph::kind::GraphKind + Send + Sync + 'static,
        G::Atom: std::fmt::Display,
    {
        graph.register_test_graph();
        Self::new(test_name, true)
    }

    fn new(
        test_name: &str,
        clear_test_graph_on_drop: bool,
    ) -> Self {
        Self {
            guard: span(test_name),
            clear_test_graph_on_drop,
        }
    }

    /// The file this test's trace is written to, if traces are written.
    pub fn log_file(&self) -> Option<PathBuf> {
        self.guard.trace_file()
    }

    /// Write the trace even if the test passes
    pub fn keep_log(mut self) -> Self {
        self.guard.keep_trace();
        self
    }

    /// Explicitly clear the test graph on drop
    ///
    /// Useful if you manually registered a test graph but didn't use init_with_graph
    pub fn clear_test_graph(mut self) -> Self {
        self.clear_test_graph_on_drop = true;
        self
    }
}

impl Drop for TestTracing {
    fn drop(&mut self) {
        #[cfg(any(test, feature = "test-api"))]
        if self.clear_test_graph_on_drop {
            crate::graph::vertex::name_resolver::clear_token_name_resolver();
        }
    }
}
