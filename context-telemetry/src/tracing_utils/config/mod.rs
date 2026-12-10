//! Formatting options of the legacy formatter (the process configuration
//! is `crate::TelemetryConfig`)

mod loader;
mod types;

pub use types::{
    FormatConfig,
    PanicConfig,
};
