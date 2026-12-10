//! One configuration for every destination of the telemetry.
//!
//! The values come, in this order, from the defaults of the [`Profile`],
//! the file `CONTEXT_TELEMETRY` (else [`Locations::config_file`]), the
//! environment (`CONTEXT_LOG`, `CONTEXT_TRACE`, `CONTEXT_CAPTURE`,
//! `CONTEXT_PROFILE`; the old `LOG_*`, `KEEP_SUCCESS_LOGS` and
//! `TRACING_CONFIG` map to them with a warning until E3) and the
//! command-line flags ([`Overrides`]). Loading is pure apart from reading
//! the file: [`load_with`] takes the environment as a function.

mod load;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use tracing::Level;

pub use self::load::{
    load,
    load_with,
};

pub const DEFAULT_MAX_FILES: usize = 5;
pub const DEFAULT_MAX_BYTES: u64 = 256 << 20;
pub const DEFAULT_RETENTION: usize = 100;

/// What kind of process this is; selects the defaults of every destination.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    /// Test binaries: console on stderr (`warn`), traces in memory per test.
    Test,
    /// A debug daemon: log file, maximal trace, request traces, measurements.
    Dev,
    /// A release daemon: log file only.
    Production,
    /// The CLI and the MCP server: a quiet console on stderr.
    Client,
}

impl Profile {
    /// `Dev` in debug builds, `Production` in release builds.
    pub fn for_build() -> Self {
        if cfg!(debug_assertions) {
            Self::Dev
        } else {
            Self::Production
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "test" => Some(Self::Test),
            "dev" => Some(Self::Dev),
            "production" | "prod" => Some(Self::Production),
            "client" => Some(Self::Client),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConsoleOutput {
    Stderr,
    /// Appended to, mode `0600`.
    File(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConsoleConfig {
    /// `EnvFilter` directives, e.g. `context_mcp=info,warn`.
    pub filter: String,
    pub output: ConsoleOutput,
    pub ansi: bool,
}

/// The maximal trace: every event and span lifecycle notification of the
/// process (`Test`: of one test, kept in memory).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TraceConfig {
    /// Where trace files go; `None` is off. In `Test` the directory only
    /// receives the trace of a failed test unless `always` is set.
    pub dir: Option<PathBuf>,
    /// Prefix of the trace file names and of `measurements.jsonl`; processes
    /// that share a directory use different ones.
    pub prefix: String,
    /// Write without a failure (always for the process trace).
    pub always: bool,
    /// Files kept in `dir` (the oldest are removed).
    pub max_files: usize,
    /// Size at which a new file is started.
    pub max_bytes: u64,
    /// Include `enter` and `exit` lines.
    pub enter_exit: bool,
}

/// Request trace files, one per request (see 01 §6).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CaptureConfig {
    Off,
    On {
        level: Level,
        /// Request trace files kept per graph.
        retention: usize,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TelemetryConfig {
    pub profile: Profile,
    pub console: ConsoleConfig,
    pub trace: TraceConfig,
    pub requests: CaptureConfig,
    /// The debug-only `context::measure` layer.
    pub measure: bool,
    /// Where `measure` writes (`measurements.jsonl`).
    pub measure_file: Option<PathBuf>,
    /// Problems found while loading (old variables, bad values); `init`
    /// logs them as warnings once a subscriber exists.
    pub warnings: Vec<String>,
}

/// The places of a process; for a daemon see `DaemonPaths::locations`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Locations {
    /// The daemon log, the console file of `Dev` and `Production`.
    pub log_file: Option<PathBuf>,
    /// The directory of process trace files and `measurements.jsonl`.
    pub trace_dir: Option<PathBuf>,
    /// The measurement signal file.
    pub measurement_file: Option<PathBuf>,
    /// `telemetry.toml`, read when `CONTEXT_TELEMETRY` is unset.
    pub config_file: Option<PathBuf>,
    /// Cargo's target directory (tests); found from the environment if unset.
    pub target_dir: Option<PathBuf>,
}

impl Locations {
    pub fn daemon(
        log_file: PathBuf,
        trace_dir: PathBuf,
        measurement_file: PathBuf,
        config_file: PathBuf,
    ) -> Self {
        Self {
            log_file: Some(log_file),
            trace_dir: Some(trace_dir),
            measurement_file: Some(measurement_file),
            config_file: Some(config_file),
            target_dir: None,
        }
    }
}

/// Command-line flags, the last word before runtime `configure`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Overrides {
    /// Replaces the console filter of the profile, below file and environment.
    pub console_default: Option<String>,
    pub console_filter: Option<String>,
    /// Log to stderr even where the profile logs to a file.
    pub foreground: bool,
    /// Prefix of this process's trace and measurement files.
    pub file_prefix: Option<String>,
    pub capture: Option<CaptureConfig>,
    pub trace: Option<bool>,
    pub measure: Option<bool>,
}
