//! The destinations of the subscriber: console, maximal trace, measurements.

pub(crate) mod console;
pub mod envelope;
pub(crate) mod measure;
mod request;
mod rotate;
pub mod trace;

use tracing_subscriber::{
    Layer,
    Registry,
};

pub use self::{
    request::RequestTrace,
    rotate::RotatingFile,
    trace::TraceLayer,
};

pub(crate) type BoxLayer = Box<dyn Layer<Registry> + Send + Sync + 'static>;
