//! Rust Debug format to JSON conversion
//!
//! Transforms Rust Debug-formatted values (e.g., `StructName { field: value }`)
//! into structured JSON objects for log file post-processing.
//!
//! This module handles the conversion of string fields in JSON log entries
//! that contain Rust Debug output, function signatures, or serialized data
//! into proper structured JSON objects.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        Mutex,
    },
};

mod signature;
mod transform;
mod value;

pub use transform::{
    convert_paths_to_unix,
    transform_structured_fields,
};

/// Thread-safe store for collecting function signatures during logging.
///
/// Maps function name to its parsed fn_sig JSON object.
/// Signatures are collected during log writing and later dumped to
/// `target/debug_signatures/<test_name>.json`.
pub type SignatureStore = Arc<Mutex<HashMap<String, serde_json::Value>>>;

/// Create a new empty signature store.
pub fn new_signature_store() -> SignatureStore {
    Arc::new(Mutex::new(HashMap::new()))
}
