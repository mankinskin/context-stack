//! Formatting options of the legacy formatter: file and `TRACING_*`
//! variables. Filters, destinations and files are `TelemetryConfig`.

use super::types::FormatConfig;
use std::{
    env,
    fs,
    path::Path,
};

fn parse_env_bool(var: &str) -> Option<bool> {
    env::var(var)
        .ok()
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

fn parse_env_bool_with_legacy(
    primary: &str,
    legacy: &str,
) -> Option<bool> {
    parse_env_bool(primary).or_else(|| parse_env_bool(legacy))
}

fn apply_span_enter_env(config: &mut FormatConfig) {
    if let Some(value) = parse_env_bool("TRACING_SPAN_ENTER_SHOW") {
        config.span_enter.show = value;
    }
    if let Some(value) = parse_env_bool_with_legacy(
        "TRACING_SPAN_ENTER_SHOW_FN_SIGNATURE",
        "TRACING_SHOW_FN_SIGNATURE",
    ) {
        config.span_enter.show_fn_signature = value;
    }
    if let Some(value) = parse_env_bool_with_legacy(
        "TRACING_SPAN_ENTER_SHOW_FIELDS",
        "TRACING_SHOW_SPAN_FIELDS",
    ) {
        config.span_enter.show_fields = value;
    }
}

fn apply_span_close_env(config: &mut FormatConfig) {
    if let Some(value) = parse_env_bool("TRACING_SPAN_CLOSE_SHOW") {
        config.span_close.show = value;
    }
    if let Some(value) = parse_env_bool_with_legacy(
        "TRACING_SPAN_CLOSE_SHOW_TIMING",
        "TRACING_SHOW_SPAN_TIMING",
    ) {
        config.span_close.show_timing = value;
    }
}

fn apply_panic_env(config: &mut FormatConfig) {
    if let Some(value) = parse_env_bool("TRACING_PANIC_SHOW") {
        config.panic.show = value;
    }
    if let Some(value) = parse_env_bool("TRACING_PANIC_SHOW_MESSAGE") {
        config.panic.show_message = value;
    }
    if let Some(value) = parse_env_bool("TRACING_PANIC_SHOW_STDERR") {
        config.panic.show_stderr = value;
    }
    if let Some(value) = parse_env_bool("TRACING_PANIC_SHOW_DEFAULT_HOOK") {
        config.panic.show_default_hook = value;
    }
}

fn apply_general_format_env(config: &mut FormatConfig) {
    if let Some(value) = parse_env_bool("TRACING_ENABLE_INDENTATION") {
        config.enable_indentation = value;
    }
    if let Some(value) = parse_env_bool("TRACING_SHOW_FILE_LOCATION") {
        config.show_file_location = value;
    }
    if let Some(value) = parse_env_bool("TRACING_ENABLE_ANSI") {
        config.enable_ansi = value;
    }
}

impl FormatConfig {
    /// Load formatting options from a TOML file
    ///
    /// Note: In TOML, top-level keys MUST appear before any [section] headers.
    /// Keys after a [section] header are part of that section, not top-level.
    ///
    /// ```toml
    /// enable_indentation = true
    /// show_file_location = true
    /// enable_ansi = true
    /// show_timestamp = true
    ///
    /// [span_enter]
    /// show = true
    /// show_fn_signature = true
    /// show_fields = true
    ///
    /// [span_close]
    /// show = true
    /// show_timing = true
    ///
    /// [whitespace]
    /// blank_line_before_events = false
    /// blank_line_after_events = false
    /// blank_line_before_span_enter = false
    /// blank_line_after_span_enter = false
    /// blank_line_before_span_close = false
    /// blank_line_after_span_close = false
    /// ```
    pub fn from_file<P: AsRef<Path>>(path: P) -> Result<Self, String> {
        let contents = fs::read_to_string(path.as_ref())
            .map_err(|e| format!("Failed to read config file: {}", e))?;

        toml::from_str(&contents)
            .map_err(|e| {
                let msg = format!("Failed to parse config file: {}", e);
                if msg.contains("unknown field") {
                    tracing::error!(
                        %msg,
                        "tracing.toml: check for typos or misplaced options (global options must be before any [section])"
                    );
                    return format!(
                        "{msg}\n  -> Check for typos or misplaced options (global options must be before any [section])"
                    );
                }
                msg
            })
    }

    /// Parse from environment variables
    ///
    /// Supports both flat and nested paths:
    /// - TRACING_SPAN_ENTER_SHOW=0
    /// - TRACING_SPAN_ENTER_SHOW_FN_SIGNATURE=0
    /// - TRACING_SPAN_ENTER_SHOW_FIELDS=0
    /// - TRACING_SPAN_CLOSE_SHOW=0
    /// - TRACING_SPAN_CLOSE_SHOW_TIMING=0
    /// - TRACING_PANIC_SHOW=0
    /// - TRACING_PANIC_SHOW_MESSAGE=0
    /// - TRACING_PANIC_SHOW_STDERR=0
    /// - TRACING_PANIC_SHOW_DEFAULT_HOOK=0
    /// - TRACING_ENABLE_INDENTATION=0
    /// - TRACING_SHOW_FILE_LOCATION=0
    /// - TRACING_ENABLE_ANSI=0
    ///
    /// Legacy flat names also supported:
    /// - TRACING_SHOW_FN_SIGNATURE
    /// - TRACING_SHOW_SPAN_FIELDS
    /// - TRACING_SHOW_SPAN_TIMING
    pub fn from_env() -> Self {
        let mut config = Self::default();

        apply_span_enter_env(&mut config);
        apply_span_close_env(&mut config);
        apply_panic_env(&mut config);
        apply_general_format_env(&mut config);

        config
    }
}
