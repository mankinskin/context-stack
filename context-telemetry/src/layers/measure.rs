//! Measurements: events of target `context::measure` as JSON lines.

use std::{
    io,
    path::Path,
};

use tracing_subscriber::{
    Layer,
    Registry,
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

/// A JSONL layer that accepts only measurement signals.
pub(crate) fn measure_layer(
    path: &Path,
) -> io::Result<impl Layer<Registry> + Send + Sync + 'static> {
    if let Some(parent) = path.parent() {
        private_dir(parent)?;
    }
    let layer = TraceLayer::new(open_private(path)?, false);
    Ok(layer.with_filter(filter_fn(|meta| meta.target() == TARGET)))
}

pub(crate) fn selected_measure_layer(
    enabled: bool,
    path: &Path,
) -> io::Result<Option<BoxLayer>> {
    if !enabled || !cfg!(debug_assertions) {
        return Ok(None);
    }
    Ok(Some(Box::new(measure_layer(path)?)))
}

#[cfg(all(test, not(debug_assertions)))]
mod tests {
    use super::*;

    #[test]
    fn release_builds_do_not_select_the_measure_layer() {
        assert!(selected_measure_layer(true, Path::new("measurements.jsonl")).unwrap().is_none());
    }
}
