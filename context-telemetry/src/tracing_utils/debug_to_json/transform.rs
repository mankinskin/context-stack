//! Transformation of whole JSON log entries

use super::{
    SignatureStore,
    signature::{
        collect_signature_from_fields,
        parse_fn_signature,
        record_signature,
        simplify_spans_array,
    },
    value::{
        looks_like_rust_debug,
        try_parse_value,
    },
};

/// Convert Windows paths to Unix paths in a string
fn to_unix_path(s: &str) -> String {
    // Replace backslashes with forward slashes
    let mut result = s.replace('\\', "/");
    // Collapse consecutive slashes (e.g., // -> /) but preserve :// for URLs
    while result.contains("//") {
        result = result.replace("//", "/");
    }
    result
}

/// Check if a string looks like a JSON object or array
fn looks_like_json(s: &str) -> bool {
    let s = s.trim();
    (s.starts_with('{') && s.ends_with('}'))
        || (s.starts_with('[') && s.ends_with(']'))
}

/// Try to parse a string value into a structured JSON value.
///
/// Attempts parsing in this order:
/// 1. `fn_sig` fields: parse as function signature
/// 2. JSON strings (starting with `{` or `[`): parse as JSON objects/arrays
/// 3. Rust Debug output (e.g., `StructName { field: value }`): parse as structured JSON
///
/// Returns `Some(parsed)` if a non-string value was produced, `None` otherwise.
fn try_parse_string_to_json(
    key: &str,
    s: &str,
) -> Option<serde_json::Value> {
    // Special handling for fn_sig - parse function signatures
    if key == "fn_sig" {
        if let Some(parsed) = parse_fn_signature(s) {
            return Some(parsed);
        }
    }

    // Try parsing as a JSON string (object or array)
    if looks_like_json(s) {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(s) {
            // Only return if it actually parsed into an object or array (not a plain string)
            if !matches!(parsed, serde_json::Value::String(_)) {
                return Some(parsed);
            }
        }
    }

    // Try parsing as Rust Debug formatted struct/enum
    if looks_like_rust_debug(s) {
        let parsed = try_parse_value(s);
        if !matches!(parsed, serde_json::Value::String(_)) {
            return Some(parsed);
        }
    }

    None
}

/// Transform ALL string fields that look like JSON or Rust debug values into structured JSON objects.
///
/// Also collects fn_sig entries into the signature store (if provided) and
/// strips them from the output to reduce log file size.
pub fn transform_structured_fields(
    value: &mut serde_json::Value,
    signatures: Option<&SignatureStore>,
) {
    match value {
        serde_json::Value::Object(obj) => {
            // Process each key-value pair
            let keys: Vec<String> = obj.keys().cloned().collect();
            for key in keys {
                if let Some(val) = obj.get_mut(&key) {
                    // First, recursively transform nested objects/arrays
                    transform_structured_fields(val, signatures);

                    // Then try to parse string values into structured JSON
                    if let serde_json::Value::String(s) = val {
                        if let Some(parsed) = try_parse_string_to_json(&key, s)
                        {
                            *val = parsed;
                        }
                    }
                }
            }

            // Collect fn_sig from span/spans objects and strip them
            collect_and_strip_fn_sigs(obj, signatures);
        },
        serde_json::Value::Array(arr) =>
            for item in arr {
                transform_structured_fields(item, signatures);
            },
        _ => {},
    }
}

/// Collect fn_sig and self_type from span objects, store in signatures,
/// then simplify spans to plain name strings.
///
/// Looks for fn_sig/self_type in:
/// - `span` (current span object)
/// - `spans[*]` (span stack objects)
/// - `fields.fn_sig` (event fields inherited from span)
///
/// After collection, span objects `{"name": "foo", "self_type": "..."}` become
/// plain strings `"foo"`, and self_type is merged into the fn_sig entry.
fn collect_and_strip_fn_sigs(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    signatures: Option<&SignatureStore>,
) {
    /// Extract fn_sig and self_type from a span object, collect into store.
    /// Returns the span name if found.
    fn collect_from_span_obj(
        span_obj: &mut serde_json::Map<String, serde_json::Value>,
        signatures: Option<&SignatureStore>,
    ) -> Option<String> {
        let name = span_obj
            .get("name")
            .and_then(|n| n.as_str())
            .map(|s| s.to_string());
        let fn_sig = span_obj.remove("fn_sig");
        let self_type = span_obj.remove("self_type");

        if let (Some(store), Some(fn_name)) = (signatures, name.as_deref()) {
            record_signature(store, fn_name, fn_sig, self_type.as_ref());
        }

        name
    }

    fn simplify_span_field(
        obj: &mut serde_json::Map<String, serde_json::Value>,
        signatures: Option<&SignatureStore>,
    ) {
        if let Some(serde_json::Value::Object(span_obj)) = obj.get_mut("span") {
            if let Some(name) = collect_from_span_obj(span_obj, signatures) {
                obj.insert("span".to_string(), serde_json::Value::String(name));
            }
        }
    }

    fn simplify_spans_field(
        obj: &mut serde_json::Map<String, serde_json::Value>,
        signatures: Option<&SignatureStore>,
    ) {
        if let Some(serde_json::Value::Array(spans)) = obj.get_mut("spans") {
            for span in spans.iter_mut() {
                if let serde_json::Value::Object(span_obj) = span {
                    let _ = collect_from_span_obj(span_obj, signatures);
                }
            }
            simplify_spans_array(spans);
        }
    }

    simplify_span_field(obj, signatures);
    simplify_spans_field(obj, signatures);

    if let Some(serde_json::Value::Object(fields_obj)) = obj.get_mut("fields") {
        collect_signature_from_fields(fields_obj, signatures);
    }
}

/// Recursively convert all path-like strings in a JSON value to Unix format
pub fn convert_paths_to_unix(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(s) => {
            // Convert if it looks like a path (contains backslash)
            if s.contains('\\') {
                *s = to_unix_path(s);
            }
        },
        serde_json::Value::Array(arr) =>
            for item in arr {
                convert_paths_to_unix(item);
            },
        serde_json::Value::Object(obj) =>
            for (_, v) in obj {
                convert_paths_to_unix(v);
            },
        _ => {},
    }
}
