//! The console destination: a formatted view with a run-time filter.

use std::{
    io,
    sync::Mutex,
};

use tracing_subscriber::{
    EnvFilter,
    Layer,
    Registry,
    fmt,
    reload,
};

use super::{
    BoxLayer,
    rotate::open_private,
};
use crate::{
    ConsoleConfig,
    ConsoleOutput,
};

pub(crate) type FilterHandle = reload::Handle<EnvFilter, Registry>;

/// The console layer and the handle that changes its filter.
/// `test_writer` routes stderr through libtest's output capture.
pub(crate) fn console_layer(
    config: &ConsoleConfig,
    test_writer: bool,
) -> io::Result<(BoxLayer, FilterHandle)> {
    let filter = EnvFilter::try_new(&config.filter).map_err(io::Error::other)?;
    let (filter, handle) = reload::Layer::new(filter);
    let layer = fmt::layer().with_ansi(config.ansi);
    let boxed = match &config.output {
        ConsoleOutput::Stderr if test_writer => layer.with_writer(fmt::TestWriter::with_stderr()).with_filter(filter).boxed(),
        ConsoleOutput::Stderr => layer.with_writer(io::stderr).with_filter(filter).boxed(),
        ConsoleOutput::File(path) => {
            let file = open_private(path)?;
            layer.with_writer(Mutex::new(file)).with_filter(filter).boxed()
        },
    };
    Ok((boxed, handle))
}
