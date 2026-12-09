//! Tracing setup utilities: capture dispatch, config, formatting, writers

// Internal modules
pub mod capture;
pub mod config;
pub mod debug_to_json;
pub mod field_visitor;
pub mod formatter;
pub mod panic;
pub mod path;
pub mod span_fields;
pub mod special_fields;
pub mod syntax;
pub mod timer;
pub mod writers;

// Re-export public API
pub use capture::{
    CaptureDispatch,
    build_capture_dispatch,
};
pub use config::TracingConfig;
pub use debug_to_json::{
    SignatureStore,
    new_signature_store,
};
pub use span_fields::SpanFieldFormatter;
pub use special_fields::{
    CorrelationFields,
    SpecialFieldExtractor,
    current_correlation_fields,
};
pub use writers::{
    FlushingWriter,
    PrettyJsonWriter,
};

/// Macro to create a tracing span with the function signature captured at compile time.
///
/// This macro wraps the standard `tracing::span!` macro and adds a `fn_sig` field
/// containing the function signature string.
///
/// # Usage
///
/// ```rust,ignore
/// use context_telemetry::span_with_sig;
///
/// fn my_function(x: i32, y: &str) -> Result<bool, Error> {
///     let _span = span_with_sig!(tracing::Level::INFO, "my_function");
///     // function body
/// }
/// ```
///
/// This will create a span with a field `fn_sig` containing the function signature.
#[macro_export]
macro_rules! span_with_sig {
    ($level:expr, $name:expr, $($fields:tt)*) => {{
        // Capture the function signature by stringifying the surrounding context
        // This is a compile-time operation
        let fn_sig = concat!(
            module_path!(),
            "::",
            $name,
            " @ ",
            file!(),
            ":",
            line!()
        );
        tracing::span!($level, $name, fn_sig = %fn_sig, $($fields)*)
    }};
    ($level:expr, $name:expr) => {{
        let fn_sig = concat!(
            module_path!(),
            "::",
            $name,
            " @ ",
            file!(),
            ":",
            line!()
        );
        tracing::span!($level, $name, fn_sig = %fn_sig)
    }};
}

/// Macro to wrap `#[instrument]` and automatically add function signature.
///
/// This macro generates the function signature string and adds it to the span fields.
///
/// # Usage
///
/// Instead of:
/// ```rust,ignore
/// #[instrument]
/// fn my_function(x: i32, y: &str) -> bool { }
/// ```
///
/// Use:
/// ```rust,ignore
/// #[instrument(fields(fn_sig = %fn_signature!("fn my_function(x: i32, y: &str) -> bool")))]
/// fn my_function(x: i32, y: &str) -> bool { }
/// ```
///
/// Or more simply, provide it as a string:
/// ```rust,ignore
/// #[instrument(fields(fn_sig = "fn my_function(x: i32, y: &str) -> bool"))]
/// fn my_function(x: i32, y: &str) -> bool { }
/// ```
#[macro_export]
macro_rules! fn_signature {
    ($sig:expr) => {
        $sig
    };
}
