//! Loading order: profile defaults, file, environment, flags.

use std::{
    io::IsTerminal,
    path::{
        Path,
        PathBuf,
    },
};

use serde::Deserialize;
use tracing::Level;
use tracing_subscriber::EnvFilter;

use super::{
    CaptureConfig,
    ConsoleConfig,
    ConsoleOutput,
    DEFAULT_MAX_BYTES,
    DEFAULT_MAX_FILES,
    DEFAULT_RETENTION,
    Locations,
    Overrides,
    Profile,
    TelemetryConfig,
    TraceConfig,
};

type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Variables of the old configuration, still understood with a warning.
const LEGACY_FILTER: [&str; 2] = ["LOG_STDOUT_FILTER", "LOG_FILTER"];

/// Load the configuration of `profile` from the process environment.
pub fn load(
    profile: Profile,
    locations: &Locations,
    flags: Overrides,
) -> TelemetryConfig {
    load_with(profile, locations, flags, &|name| {
        std::env::var(name).ok().filter(|value| !value.is_empty())
    })
}

/// [`load`] with the environment given as a function.
pub fn load_with(
    profile: Profile,
    locations: &Locations,
    flags: Overrides,
    env: Env<'_>,
) -> TelemetryConfig {
    let mut warnings = Vec::new();
    let profile = match env("CONTEXT_PROFILE") {
        // `Test` logs through libtest's capture; a binary must not get it.
        Some(text) if Profile::parse(&text) == Some(Profile::Test) && profile != Profile::Test => {
            warnings.push("CONTEXT_PROFILE=test is only for test binaries; ignored".to_owned());
            profile
        },
        Some(text) => Profile::parse(&text).unwrap_or_else(|| {
            warnings.push(format!("CONTEXT_PROFILE={text:?} is not test, dev, production or client; ignored"));
            profile
        }),
        None => profile,
    };
    let mut config = defaults(profile, locations, flags.console_default.as_deref());
    config.warnings = warnings;
    // RUST_LOG is the fallback: the file and CONTEXT_LOG win over it.
    if let Some(filter) = env("RUST_LOG") {
        set_filter(&mut config, filter, "RUST_LOG");
    }
    apply_file(&mut config, locations, env);
    apply_env(&mut config, locations, env);
    apply_flags(&mut config, locations, flags);
    config.measure_file = measure_file(&config, locations);
    config
}

fn defaults(
    profile: Profile,
    locations: &Locations,
    console_default: Option<&str>,
) -> TelemetryConfig {
    let daemon = matches!(profile, Profile::Dev | Profile::Production);
    let output = match (&locations.log_file, daemon) {
        (Some(file), true) => ConsoleOutput::File(file.clone()),
        _ => ConsoleOutput::Stderr,
    };
    let filter = console_default.map(str::to_owned).unwrap_or_else(|| {
        match profile {
            Profile::Dev | Profile::Production => "info",
            Profile::Test | Profile::Client => "warn",
        }
        .to_owned()
    });
    let ansi = output == ConsoleOutput::Stderr && std::io::stderr().is_terminal();
    let trace = match profile {
        Profile::Test => trace(Some(test_logs(locations)), false),
        Profile::Dev => trace(locations.trace_dir.clone(), true),
        Profile::Production | Profile::Client => trace(None, false),
    };
    let requests = match profile {
        Profile::Test | Profile::Dev => CaptureConfig::On {
            level: Level::TRACE,
            retention: DEFAULT_RETENTION,
        },
        Profile::Production | Profile::Client => CaptureConfig::Off,
    };
    TelemetryConfig {
        profile,
        console: ConsoleConfig {
            filter,
            output,
            ansi,
        },
        trace,
        requests,
        measure: profile == Profile::Dev,
        measure_file: None,
        warnings: Vec::new(),
    }
}

fn trace(
    dir: Option<PathBuf>,
    always: bool,
) -> TraceConfig {
    TraceConfig {
        always: always && dir.is_some(),
        dir,
        prefix: String::new(),
        max_files: DEFAULT_MAX_FILES,
        max_bytes: DEFAULT_MAX_BYTES,
        enter_exit: true,
    }
}

fn test_logs(locations: &Locations) -> PathBuf {
    locations
        .target_dir
        .clone()
        .unwrap_or_else(crate::tracing_utils::path::get_target_dir)
        .join("test-logs")
}

fn measure_file(
    config: &TelemetryConfig,
    locations: &Locations,
) -> Option<PathBuf> {
    if config.profile == Profile::Test {
        return None;
    }
    if let Some(path) = &locations.measurement_file {
        return Some(path.clone());
    }
    let dir = match config.profile {
        Profile::Test => None,
        _ => locations.trace_dir.as_ref().or(config.trace.dir.as_ref()),
    };
    dir.map(|dir| dir.join(format!("{}measurements.jsonl", config.trace.prefix)))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    console: Option<FileConsole>,
    trace: Option<FileTrace>,
    capture: Option<FileCapture>,
    measure: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConsole {
    filter: Option<String>,
    ansi: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileTrace {
    enabled: Option<bool>,
    dir: Option<PathBuf>,
    max_files: Option<usize>,
    max_bytes: Option<u64>,
    enter_exit: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileCapture {
    level: Option<String>,
    retention: Option<usize>,
}

fn apply_file(
    config: &mut TelemetryConfig,
    locations: &Locations,
    env: Env<'_>,
) {
    let explicit = env("CONTEXT_TELEMETRY").map(PathBuf::from).or_else(|| {
        let legacy = env("TRACING_CONFIG")?;
        config
            .warnings
            .push(format!("TRACING_CONFIG={legacy} is deprecated; use CONTEXT_TELEMETRY (telemetry.toml)"));
        Some(PathBuf::from(legacy))
    });
    let (path, required) = match (explicit, &locations.config_file) {
        (Some(path), _) => (path, true),
        (None, Some(path)) => (path.clone(), false),
        (None, None) => return,
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) => {
            if required {
                config.warnings.push(format!("cannot read {}: {err}", path.display()));
            }
            return;
        },
    };
    match toml::from_str::<FileConfig>(&text) {
        Ok(file) => merge_file(config, locations, file),
        Err(err) => config.warnings.push(format!("cannot parse {}: {err}", path.display())),
    }
}

fn merge_file(
    config: &mut TelemetryConfig,
    locations: &Locations,
    file: FileConfig,
) {
    if let Some(console) = file.console {
        if let Some(filter) = console.filter {
            set_filter(config, filter, "telemetry file");
        }
        config.console.ansi = console.ansi.unwrap_or(config.console.ansi);
    }
    if let Some(trace) = file.trace {
        match (trace.enabled, trace.dir) {
            (Some(false), _) => set_trace(config, locations, "off"),
            (_, Some(dir)) => set_trace(config, locations, &dir.to_string_lossy()),
            (Some(true), None) => set_trace(config, locations, "on"),
            (None, None) => {},
        }
        config.trace.max_files = trace.max_files.unwrap_or(config.trace.max_files);
        config.trace.max_bytes = trace.max_bytes.unwrap_or(config.trace.max_bytes);
        config.trace.enter_exit = trace.enter_exit.unwrap_or(config.trace.enter_exit);
    }
    if let Some(capture) = file.capture {
        if let Some(level) = capture.level {
            set_capture(config, &level);
        }
        if let (Some(retention), CaptureConfig::On { retention: current, .. }) =
            (capture.retention, &mut config.requests)
        {
            *current = retention;
        }
    }
    config.measure = file.measure.unwrap_or(config.measure);
}

fn apply_env(
    config: &mut TelemetryConfig,
    locations: &Locations,
    env: Env<'_>,
) {
    apply_legacy(config, locations, env);
    if let Some(filter) = env("CONTEXT_LOG") {
        set_filter(config, filter, "CONTEXT_LOG");
    }
    if let Some(setting) = env("CONTEXT_TRACE") {
        set_trace(config, locations, &setting);
    }
    if let Some(setting) = env("CONTEXT_CAPTURE") {
        set_capture(config, &setting);
    }
}

fn apply_legacy(
    config: &mut TelemetryConfig,
    locations: &Locations,
    env: Env<'_>,
) {
    let truthy = |name: &str| {
        env(name).is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
    };
    let mut filtered = false;
    for name in LEGACY_FILTER {
        if let Some(filter) = env(name) {
            config.warnings.push(format!("{name} is deprecated; use CONTEXT_LOG"));
            if !filtered {
                set_filter(config, filter, name);
                filtered = true;
            }
        }
    }
    if truthy("LOG_STDOUT") {
        config.warnings.push("LOG_STDOUT is deprecated; use CONTEXT_LOG=debug".to_owned());
        if !filtered {
            set_filter(config, "debug".to_owned(), "LOG_STDOUT");
        }
    }
    if env("LOG_FILE_FILTER").is_some() {
        config
            .warnings
            .push("LOG_FILE_FILTER is deprecated and ignored; the trace contains everything".to_owned());
    }
    if truthy("KEEP_SUCCESS_LOGS") {
        config.warnings.push("KEEP_SUCCESS_LOGS is deprecated; use CONTEXT_TRACE=on".to_owned());
        set_trace(config, locations, "on");
    }
}

fn apply_flags(
    config: &mut TelemetryConfig,
    locations: &Locations,
    flags: Overrides,
) {
    if let Some(filter) = flags.console_filter {
        set_filter(config, filter, "--log");
    }
    if let Some(prefix) = flags.file_prefix {
        config.trace.prefix = prefix;
    }
    if flags.foreground {
        config.console.output = ConsoleOutput::Stderr;
        config.console.ansi = std::io::stderr().is_terminal();
    }
    if let Some(capture) = flags.capture {
        config.requests = capture;
    }
    if let Some(on) = flags.trace {
        set_trace(config, locations, if on { "on" } else { "off" });
    }
    config.measure = flags.measure.unwrap_or(config.measure);
}

fn set_filter(
    config: &mut TelemetryConfig,
    filter: String,
    source: &str,
) {
    match EnvFilter::try_new(&filter) {
        Ok(_) => config.console.filter = filter,
        Err(err) => config.warnings.push(format!("{source}: invalid filter {filter:?}: {err}")),
    }
}

/// `off`, `on` (the default directory of the profile) or a directory.
fn set_trace(
    config: &mut TelemetryConfig,
    locations: &Locations,
    setting: &str,
) {
    match setting.trim().to_ascii_lowercase().as_str() {
        "off" | "0" | "false" | "no" => {
            config.trace.dir = None;
            config.trace.always = false;
        },
        "on" | "1" | "true" | "yes" => {
            let dir = match config.profile {
                Profile::Test => Some(test_logs(locations)),
                _ => locations.trace_dir.clone(),
            };
            match dir {
                Some(dir) => {
                    config.trace.dir = Some(dir);
                    config.trace.always = true;
                },
                None => config.warnings.push("the trace is on, but this process has no trace directory".to_owned()),
            }
        },
        _ => {
            config.trace.dir = Some(Path::new(setting).to_path_buf());
            config.trace.always = true;
        },
    }
}

/// `off`, `debug`, `trace` (or `on`, which is `trace`).
fn set_capture(
    config: &mut TelemetryConfig,
    setting: &str,
) {
    let retention = match &config.requests {
        CaptureConfig::On { retention, .. } => *retention,
        CaptureConfig::Off => DEFAULT_RETENTION,
    };
    config.requests = match setting.trim().to_ascii_lowercase().as_str() {
        "off" => CaptureConfig::Off,
        "debug" => CaptureConfig::On {
            level: Level::DEBUG,
            retention,
        },
        "trace" | "on" => CaptureConfig::On {
            level: Level::TRACE,
            retention,
        },
        _ => {
            config.warnings.push(format!("capture level {setting:?} is not off, debug or trace; ignored"));
            return;
        },
    };
}
