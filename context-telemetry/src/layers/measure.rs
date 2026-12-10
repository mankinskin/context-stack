//! Measurements: events of target `context::measure` as JSON lines.

use std::{
    io,
    path::Path,
};

use tracing_subscriber::{
    Layer,
    filter::filter_fn,
};

use super::{
    BoxLayer,
    TraceLayer,
    rotate::{
        open_private,
        private_dir,
    },
};

pub const TARGET: &str = "context::measure";

/// The debug-only layer; D4 adds the emitters.
pub(crate) fn measure_layer(path: &Path) -> io::Result<BoxLayer> {
    if let Some(parent) = path.parent() {
        private_dir(parent)?;
    }
    let layer = TraceLayer::new(open_private(path)?, false);
    Ok(layer.with_filter(filter_fn(|meta| meta.target() == TARGET)).boxed())
}
