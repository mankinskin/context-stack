//! `init` installs one dispatcher: sinks attach, the console filter changes
//! at run time, the trace and measurements are written. One test, because
//! the dispatcher is global.

use std::{
    fs,
    path::Path,
};

use context_telemetry::{
    CaptureConfig,
    Configure,
    ConsoleOutput,
    InitError,
    Interest,
    Locations,
    Overrides,
    Profile,
    Recorder,
    attach,
    init,
    load,
};
use tracing::{
    debug_span,
    info,
    trace,
    warn,
};

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn init_installs_console_trace_measurements_and_sinks() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("init-test");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let locations = Locations::daemon(
        dir.join("daemon.log"),
        dir.join("trace"),
        dir.join("trace/measurements.jsonl"),
        dir.join("telemetry.toml"),
    );
    let mut config = load(Profile::Dev, &locations, Overrides::default());
    config.warnings.push("a warning found while loading".to_owned());
    assert_eq!(config.console.output, ConsoleOutput::File(dir.join("daemon.log")));
    let telemetry = init(config.clone()).unwrap();
    assert!(matches!(init(config), Err(InitError::AlreadyInitialized)));
    assert!(context_telemetry::sinks_available());

    let span = debug_span!("request", request = 1_u64);
    let recorder = std::sync::Arc::new(Recorder::default());
    attach(&span, Interest::all(), recorder.clone()).unwrap();
    span.in_scope(|| {
        info!("visible");
        trace!(target: "context::measure", ms = 3_u64, "a measurement");
        trace!("hidden");
    });
    assert_eq!(recorder.records().len(), 5, "new, enter, three events, exit");

    // The console shows `info` and above; `configure` changes that at run time.
    telemetry
        .configure(Configure {
            console_filter: Some("trace".into()),
            capture: Some(CaptureConfig::Off),
        })
        .unwrap();
    trace!("now visible");
    warn!("last");
    assert!(telemetry.configure(Configure { console_filter: Some("=[".into()), capture: None }).is_err());
    assert_eq!(telemetry.console_filter(), "trace");
    assert_eq!(telemetry.capture(), CaptureConfig::Off);
    drop(span);

    let log = read(&dir.join("daemon.log"));
    assert!(log.contains("a warning found while loading"), "{log}");
    assert!(log.contains("visible") && !log.contains("hidden"), "{log}");
    assert!(log.contains("now visible") && log.contains("last"), "{log}");

    let files: Vec<_> = fs::read_dir(dir.join("trace")).unwrap().flatten().map(|entry| entry.path()).collect();
    let trace_file = files.iter().find(|path| path.file_name().unwrap() != "measurements.jsonl").unwrap();
    let trace = read(trace_file);
    for text in ["\"rec\":\"span_new\"", "\"rec\":\"span_close\"", "\"hidden\"", "\"now visible\""] {
        assert!(trace.contains(text), "{text} in {trace}");
    }
    let measurements = read(&dir.join("trace/measurements.jsonl"));
    assert_eq!(measurements.lines().count(), 1, "{measurements}");
    assert!(measurements.contains("a measurement"), "{measurements}");
}

#[test]
fn the_trace_file_rotates_and_keeps_only_the_newest_files() {
    use std::io::Write;

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("rotate-test");
    let _ = fs::remove_dir_all(&dir);
    let mut file = context_telemetry::layers::RotatingFile::create(&dir, "", 2, 16).unwrap();
    for line in ["0123456789\n", "abcdefghij\n", "klmnopqrst\n", "uvwxyz\n"] {
        file.write_all(line.as_bytes()).unwrap();
    }
    fs::write(dir.join("measurements.jsonl"), "kept\n").unwrap();
    drop(file);
    let mut names: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|entry| entry.file_name()).collect();
    names.sort();
    assert_eq!(names.len(), 3, "two trace files and the measurements: {names:?}");
    let last = fs::read_to_string(dir.join(&names[1])).unwrap();
    assert_eq!(last, "uvwxyz\n", "the newest file holds the last line");
}

#[test]
fn pruning_leaves_the_files_of_other_prefixes() {
    use std::io::Write;

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("prefix-test");
    let _ = fs::remove_dir_all(&dir);
    let mut daemon = context_telemetry::layers::RotatingFile::create(&dir, "", 1, 1 << 20).unwrap();
    let mut serve_files = Vec::new();
    for _ in 0..3 {
        let mut serve = context_telemetry::layers::RotatingFile::create(&dir, "serve-", 1, 1 << 20).unwrap();
        serve.write_all(b"x\n").unwrap();
    }
    daemon.write_all(b"d\n").unwrap();
    for entry in fs::read_dir(&dir).unwrap().flatten() {
        serve_files.push(entry.file_name().to_string_lossy().into_owned());
    }
    assert_eq!(serve_files.iter().filter(|name| name.starts_with("serve-")).count(), 1, "{serve_files:?}");
    assert_eq!(serve_files.iter().filter(|name| !name.starts_with("serve-")).count(), 1, "{serve_files:?}");
}
