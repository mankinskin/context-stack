//! The destinations of the subscriber: console, maximal trace, measurements.

pub(crate) mod console;
pub(crate) mod measure;
mod rotate;
pub mod trace;

use tracing_subscriber::{
    Layer,
    Registry,
};

pub use self::{
    rotate::RotatingFile,
    trace::TraceLayer,
};

pub(crate) type BoxLayer = Box<dyn Layer<Registry> + Send + Sync + 'static>;
