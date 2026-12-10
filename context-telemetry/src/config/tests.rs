use std::{
    collections::HashMap,
    path::PathBuf,
};

use tracing::Level;

use super::*;

fn locations() -> Locations {
    Locations {
        log_file: Some("/s/log".into()),
        trace_dir: Some("/s/trace".into()),
        measurement_file: None,
        config_file: None,
        target_dir: Some("/t".into()),
    }
}

fn load_in(
    profile: Profile,
    vars: &[(&str, &str)],
    flags: Overrides,
) -> TelemetryConfig {
    let vars: HashMap<_, _> = vars.iter().copied().collect();
    load_with(profile, &locations(), flags, &|name| vars.get(name).map(|value| value.to_string()))
}

fn on(level: Level) -> CaptureConfig {
    CaptureConfig::On {
        level,
        retention: DEFAULT_RETENTION,
    }
}

#[test]
fn profile_defaults() {
    // profile: console filter, daemon log, trace dir, always, requests, measure
    let table = [
        (Profile::Test, "warn", false, Some("/t/test-logs"), false, on(Level::TRACE), false),
        (Profile::Dev, "info", true, Some("/s/trace"), true, on(Level::TRACE), true),
        (Profile::Production, "info", true, None, false, CaptureConfig::Off, false),
        (Profile::Client, "warn", false, None, false, CaptureConfig::Off, false),
    ];
    for (profile, filter, to_log, dir, always, requests, measure) in table {
        let config = load_in(profile, &[], Overrides::default());
        let name = format!("{profile:?}");
        assert_eq!(config.profile, profile, "{name}");
        assert_eq!(config.console.filter, filter, "{name}");
        let output = if to_log { ConsoleOutput::File("/s/log".into()) } else { ConsoleOutput::Stderr };
        assert_eq!(config.console.output, output, "{name}");
        assert_eq!(config.trace.dir, dir.map(PathBuf::from), "{name}");
        assert_eq!(config.trace.always, always, "{name}");
        assert_eq!(config.requests, requests, "{name}");
        assert_eq!(config.measure, measure, "{name}");
        assert_eq!(config.warnings, Vec::<String>::new(), "{name}");
    }
}

#[test]
fn environment_overrides_every_profile() {
    for profile in [Profile::Test, Profile::Dev, Profile::Production, Profile::Client] {
        let vars = [("CONTEXT_LOG", "context_read=debug,warn"), ("CONTEXT_CAPTURE", "debug"), ("CONTEXT_TRACE", "off")];
        let config = load_in(profile, &vars, Overrides::default());
        assert_eq!(config.console.filter, "context_read=debug,warn", "{profile:?}");
        assert_eq!(config.requests, on(Level::DEBUG), "{profile:?}");
        assert_eq!((config.trace.dir, config.trace.always), (None, false), "{profile:?}");
    }
    let config = load_in(Profile::Production, &[("CONTEXT_TRACE", "on")], Overrides::default());
    assert_eq!((config.trace.dir, config.trace.always), (Some("/s/trace".into()), true));
    let config = load_in(Profile::Test, &[("CONTEXT_TRACE", "1")], Overrides::default());
    assert_eq!((config.trace.dir, config.trace.always), (Some("/t/test-logs".into()), true));
    let config = load_in(Profile::Client, &[("CONTEXT_TRACE", "/elsewhere")], Overrides::default());
    assert_eq!((config.trace.dir, config.trace.always), (Some("/elsewhere".into()), true));
    assert_eq!(config.measure_file, Some("/s/trace/measurements.jsonl".into()));
}

#[test]
fn flags_win_over_environment_and_client_default_yields_to_it() {
    let flags = Overrides {
        console_filter: Some("trace".into()),
        foreground: true,
        capture: Some(CaptureConfig::Off),
        measure: Some(false),
        ..Overrides::default()
    };
    let vars = [("CONTEXT_LOG", "error"), ("CONTEXT_CAPTURE", "trace")];
    let config = load_in(Profile::Dev, &vars, flags);
    assert_eq!(config.console.filter, "trace");
    assert_eq!(config.console.output, ConsoleOutput::Stderr);
    assert_eq!((config.requests, config.measure), (CaptureConfig::Off, false));

    let quiet = Overrides {
        console_default: Some("off".into()),
        ..Overrides::default()
    };
    assert_eq!(load_in(Profile::Client, &[], quiet.clone()).console.filter, "off");
    assert_eq!(load_in(Profile::Client, &[("CONTEXT_LOG", "info")], quiet).console.filter, "info");
}

#[test]
fn context_profile_selects_the_profile() {
    let config = load_in(Profile::Client, &[("CONTEXT_PROFILE", "Dev")], Overrides::default());
    assert_eq!((config.profile, config.console.filter.as_str()), (Profile::Dev, "info"));
    assert!(config.measure);

    let config = load_in(Profile::Client, &[("CONTEXT_PROFILE", "nonsense")], Overrides::default());
    assert_eq!(config.profile, Profile::Client);
    assert_eq!(config.warnings.len(), 1);
}

#[test]
fn keep_success_logs_enables_trace() {
    let config = load_in(Profile::Test, &[("KEEP_SUCCESS_LOGS", "true")], Overrides::default());
    assert!(config.trace.always);
    assert_eq!(config.warnings.len(), 1);
}

#[test]
fn invalid_values_are_ignored_with_a_warning() {
    let vars = [("CONTEXT_LOG", "x=nolevel"), ("CONTEXT_CAPTURE", "loud")];
    let config = load_in(Profile::Dev, &vars, Overrides::default());
    assert_eq!(config.console.filter, "info");
    assert_eq!(config.requests, on(Level::TRACE));
    assert_eq!(config.warnings.len(), 2, "{:?}", config.warnings);
}

#[test]
fn a_binary_never_gets_the_test_profile_from_the_environment() {
    let config = load_in(Profile::Client, &[("CONTEXT_PROFILE", "test")], Overrides::default());
    assert_eq!(config.profile, Profile::Client);
    assert_eq!(config.warnings.len(), 1, "{:?}", config.warnings);
    let config = load_in(Profile::Test, &[("CONTEXT_PROFILE", "test")], Overrides::default());
    assert_eq!((config.profile, config.warnings.len()), (Profile::Test, 0));
}
