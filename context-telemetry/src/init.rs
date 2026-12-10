//! Install the process dispatcher.

use std::{
    error::Error,
    fmt,
    io,
    sync::{
        Mutex,
        RwLock,
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
};

use tracing_subscriber::{
    EnvFilter,
    layer::SubscriberExt,
};

use crate::{
    CaptureConfig,
    Profile,
    SinkLayer,
    TelemetryConfig,
    layers::{
        BoxLayer,
        RotatingFile,
        TraceLayer,
        console::{
            FilterHandle,
            console_layer,
        },
        measure::selected_measure_layer,
    },
    tracing_utils::{
        config::PanicConfig,
        panic::install_panic_hook,
    },
};

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static CAPTURE: RwLock<CaptureConfig> = RwLock::new(CaptureConfig::Off);

/// The request-trace setting of the process: from `init`, then `configure`.
/// `Off` before `init`.
pub fn capture() -> CaptureConfig {
    CAPTURE.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

fn set_capture(capture: &CaptureConfig) {
    *CAPTURE.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = capture.clone();
}

#[derive(Debug)]
pub enum InitError {
    /// `init` runs once per process.
    AlreadyInitialized,
    Io(io::Error),
    /// An invalid console filter.
    Filter(String),
    /// Another global dispatcher exists.
    Install(String),
}

impl fmt::Display for InitError {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match self {
            Self::AlreadyInitialized => f.write_str("telemetry is already initialized in this process"),
            Self::Io(err) => write!(f, "cannot open a telemetry file: {err}"),
            Self::Filter(err) => write!(f, "invalid console filter: {err}"),
            Self::Install(err) => write!(f, "cannot install the tracing dispatcher: {err}"),
        }
    }
}

impl Error for InitError {}

impl From<io::Error> for InitError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// A run-time change; `None` leaves a setting as it is.
#[derive(Clone, Debug, Default)]
pub struct Configure {
    pub console_filter: Option<String>,
    pub capture: Option<CaptureConfig>,
}

/// The handle of the installed dispatcher.
pub struct Telemetry {
    config: TelemetryConfig,
    console: FilterHandle,
    filter: Mutex<String>,
    capture: Mutex<CaptureConfig>,
}

impl Telemetry {
    /// The configuration `init` started with.
    pub fn config(&self) -> &TelemetryConfig {
        &self.config
    }

    pub fn console_filter(&self) -> String {
        self.filter.lock().unwrap().clone()
    }

    /// The request-trace setting, as changed by `configure`.
    pub fn capture(&self) -> CaptureConfig {
        self.capture.lock().unwrap().clone()
    }

    /// Change the console filter and the request-trace setting at run time.
    pub fn configure(
        &self,
        change: Configure,
    ) -> Result<(), InitError> {
        if let Some(filter) = change.console_filter {
            let parsed = EnvFilter::try_new(&filter).map_err(|err| InitError::Filter(err.to_string()))?;
            self.console
                .reload(parsed)
                .map_err(|err| InitError::Filter(err.to_string()))?;
            *self.filter.lock().unwrap() = filter;
        }
        if let Some(capture) = change.capture {
            set_capture(&capture);
            *self.capture.lock().unwrap() = capture;
        }
        Ok(())
    }
}

/// Install the process dispatcher: a `SinkLayer`, the console, and
/// according to the profile the maximal trace and the measurements. Call it
/// exactly once, at the start of a binary (tests use `test::init`).
pub fn init(config: TelemetryConfig) -> Result<Telemetry, InitError> {
    if INITIALIZED.swap(true, Ordering::AcqRel) {
        return Err(InitError::AlreadyInitialized);
    }
    build(config).inspect_err(|_| INITIALIZED.store(false, Ordering::Release))
}

fn build(config: TelemetryConfig) -> Result<Telemetry, InitError> {
    let (console, handle) = console_layer(&config.console, config.profile == Profile::Test)?;
    let mut layers: Vec<BoxLayer> = vec![Box::new(SinkLayer::new()), console];
    // A test's trace stays in memory, see `test::span`.
    if let (Some(dir), true) = (&config.trace.dir, config.profile != Profile::Test) {
        let file = RotatingFile::create(dir, &config.trace.prefix, config.trace.max_files, config.trace.max_bytes)?;
        layers.push(Box::new(TraceLayer::new(file, config.trace.enter_exit)));
    }
    if let Some(path) = &config.measure_file {
        if let Some(layer) = selected_measure_layer(config.measure, path)? {
            layers.push(layer);
        }
    }
    let subscriber = tracing_subscriber::registry().with(layers);
    tracing::subscriber::set_global_default(subscriber).map_err(|err| InitError::Install(err.to_string()))?;
    if config.profile != Profile::Client {
        install_panic_hook(PanicConfig {
            show_stderr: config.profile == Profile::Test,
            ..PanicConfig::default()
        });
    }
    set_capture(&config.requests);
    for warning in &config.warnings {
        tracing::warn!(target: "context::telemetry", "{warning}");
    }
    Ok(Telemetry {
        filter: Mutex::new(config.console.filter.clone()),
        capture: Mutex::new(config.requests.clone()),
        console: handle,
        config,
    })
}
