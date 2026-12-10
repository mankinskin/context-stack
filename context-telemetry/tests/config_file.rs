//! The file stage of the loading order: profile < file < environment < flags.

use std::{
    collections::HashMap,
    fs,
};

use context_telemetry::{
    CaptureConfig,
    Locations,
    Overrides,
    Profile,
    load_with,
};
use tracing::Level;

const FILE: &str = r#"
measure = false

[console]
filter = "context_read=debug,warn"
ansi = false

[trace]
dir = "/from/file"
max_files = 2
enter_exit = false

[capture]
level = "debug"
retention = 7
"#;

#[test]
fn file_overrides_the_profile_and_yields_to_environment_and_flags() {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("telemetry-order.toml");
    fs::write(&path, FILE).unwrap();
    let locations = Locations {
        config_file: Some(path),
        trace_dir: Some("/s/trace".into()),
        ..Locations::default()
    };
    let load = |vars: &[(&str, &str)], flags: Overrides| {
        let vars: HashMap<_, _> = vars.iter().copied().collect();
        load_with(Profile::Dev, &locations, flags, &|name| vars.get(name).map(|value| value.to_string()))
    };

    let config = load(&[], Overrides::default());
    assert_eq!(config.console.filter, "context_read=debug,warn");
    assert!(!config.console.ansi);
    assert_eq!(config.trace.dir, Some("/from/file".into()));
    assert_eq!((config.trace.max_files, config.trace.enter_exit), (2, false));
    assert_eq!(config.requests, CaptureConfig::On { level: Level::DEBUG, retention: 7 });
    assert!(!config.measure);
    assert!(config.warnings.is_empty(), "{:?}", config.warnings);

    let config = load(&[("CONTEXT_LOG", "error"), ("CONTEXT_CAPTURE", "trace")], Overrides::default());
    assert_eq!(config.console.filter, "error");
    assert_eq!(config.requests, CaptureConfig::On { level: Level::TRACE, retention: 7 });

    let flags = Overrides {
        console_filter: Some("info".into()),
        ..Overrides::default()
    };
    assert_eq!(load(&[("CONTEXT_LOG", "error")], flags).console.filter, "info");
}

#[test]
fn a_broken_file_warns_and_leaves_the_defaults() {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("telemetry-broken.toml");
    fs::write(&path, "[console]\nfilters = \"info\"\n").unwrap();
    let locations = Locations {
        config_file: Some(path),
        ..Locations::default()
    };
    let config = load_with(Profile::Client, &locations, Overrides::default(), &|_| None);
    assert_eq!(config.console.filter, "warn");
    assert_eq!(config.warnings.len(), 1, "{:?}", config.warnings);
}

#[test]
fn rust_log_is_only_a_fallback_below_the_file_and_context_log() {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("telemetry-rust-log.toml");
    fs::write(&path, "[console]\nfilter = \"info\"\n").unwrap();
    let with_file = Locations {
        config_file: Some(path),
        ..Locations::default()
    };
    let load = |locations: &Locations, vars: &[(&str, &str)]| {
        let vars: HashMap<_, _> = vars.iter().copied().collect();
        load_with(Profile::Client, locations, Overrides::default(), &|name| vars.get(name).map(|value| value.to_string()))
            .console
            .filter
    };
    assert_eq!(load(&with_file, &[("RUST_LOG", "trace")]), "info", "the file wins over RUST_LOG");
    assert_eq!(load(&with_file, &[("RUST_LOG", "trace"), ("CONTEXT_LOG", "error")]), "error");
    assert_eq!(load(&Locations::default(), &[("RUST_LOG", "trace")]), "trace");
}
