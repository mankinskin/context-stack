//! Function signature parsing and the signature store bookkeeping

use super::SignatureStore;

/// Parse a Rust function signature into a JSON object
/// e.g., "fn foo(&mut self, x: Type) -> Result" -> {"name": "foo", "params": [...], "return_type": "Result"}
pub(super) fn parse_fn_signature(s: &str) -> Option<serde_json::Value> {
    let s = s.trim();
    if !s.starts_with("fn ") {
        return None;
    }

    // Extract function name
    let after_fn = &s[3..];
    let name_end = after_fn.find('(')?;
    let name = after_fn[..name_end].trim();

    // Find params between first ( and matching )
    let params_start = s.find('(')?;
    let mut depth = 0;
    let mut params_end = None;
    for (i, c) in s[params_start..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    params_end = Some(params_start + i);
                    break;
                }
            },
            _ => {},
        }
    }
    let params_end = params_end?;
    let params_str = &s[params_start + 1..params_end];

    // Parse params - split by comma but respect nested brackets
    let params = parse_param_list(params_str);

    // Extract return type if present
    let after_params = &s[params_end + 1..];
    let return_type = if let Some(arrow_pos) = after_params.find("->") {
        Some(after_params[arrow_pos + 2..].trim().to_string())
    } else {
        None
    };

    let mut obj = serde_json::Map::new();
    obj.insert(
        "name".to_string(),
        serde_json::Value::String(name.to_string()),
    );
    obj.insert("params".to_string(), serde_json::Value::Array(params));
    if let Some(ret) = return_type {
        obj.insert("return_type".to_string(), serde_json::Value::String(ret));
    }

    Some(serde_json::Value::Object(obj))
}

/// Parse a comma-separated parameter list respecting nested brackets
fn parse_param_list(s: &str) -> Vec<serde_json::Value> {
    let mut params = Vec::new();
    let mut current = String::new();
    let mut depth = 0;

    for c in s.chars() {
        match c {
            '(' | '[' | '<' | '{' => {
                depth += 1;
                current.push(c);
            },
            ')' | ']' | '>' | '}' => {
                depth -= 1;
                current.push(c);
            },
            ',' if depth == 0 => {
                let param = current.trim();
                if !param.is_empty() {
                    params.push(parse_param(param));
                }
                current.clear();
            },
            _ => current.push(c),
        }
    }

    let param = current.trim();
    if !param.is_empty() {
        params.push(parse_param(param));
    }

    params
}

/// Parse a single parameter like "&mut self" or "x: Type" into JSON
fn parse_param(s: &str) -> serde_json::Value {
    let s = s.trim();

    // Handle self parameters
    if s == "self" || s == "&self" || s == "&mut self" {
        let mut obj = serde_json::Map::new();
        obj.insert(
            "self".to_string(),
            serde_json::Value::String(s.to_string()),
        );
        return serde_json::Value::Object(obj);
    }

    // Try to split name: type
    if let Some(colon_pos) = s.find(':') {
        let name = s[..colon_pos].trim();
        let ty = s[colon_pos + 1..].trim();
        let mut obj = serde_json::Map::new();
        obj.insert(
            "name".to_string(),
            serde_json::Value::String(name.to_string()),
        );
        obj.insert(
            "type".to_string(),
            serde_json::Value::String(ty.to_string()),
        );
        return serde_json::Value::Object(obj);
    }

    // Fallback: just return as string
    serde_json::Value::String(s.to_string())
}

fn merge_self_type(
    sig: &mut serde_json::Value,
    self_type: &serde_json::Value,
) {
    if let Some(sig_obj) = sig.as_object_mut() {
        sig_obj
            .entry("self_type".to_string())
            .or_insert(self_type.clone());
    }
}

pub(super) fn record_signature(
    store: &SignatureStore,
    fn_name: &str,
    fn_sig: Option<serde_json::Value>,
    self_type: Option<&serde_json::Value>,
) {
    if let Ok(mut sigs) = store.lock() {
        if let Some(mut sig) = fn_sig {
            if let Some(self_type_val) = self_type {
                merge_self_type(&mut sig, self_type_val);
            }
            sigs.entry(fn_name.to_string()).or_insert(sig);
            return;
        }

        if let Some(self_type_val) = self_type {
            if let Some(existing) = sigs.get_mut(fn_name) {
                merge_self_type(existing, self_type_val);
            }
        }
    }
}

pub(super) fn collect_signature_from_fields(
    fields_obj: &mut serde_json::Map<String, serde_json::Value>,
    signatures: Option<&SignatureStore>,
) {
    if let Some(fn_sig) = fields_obj.remove("fn_sig") {
        if let Some(store) = signatures {
            let fn_name = fn_sig
                .get("name")
                .and_then(|n| n.as_str())
                .map(str::to_string);
            if let Some(name) = fn_name.as_deref() {
                record_signature(store, name, Some(fn_sig), None);
            }
        }
    }
    fields_obj.remove("self_type");
}

pub(super) fn simplify_spans_array(spans: &mut Vec<serde_json::Value>) {
    let simplified: Vec<serde_json::Value> = spans
        .iter()
        .map(|span| match span {
            serde_json::Value::Object(obj) =>
                obj.get("name").cloned().unwrap_or(serde_json::Value::Null),
            other => other.clone(),
        })
        .collect();
    *spans = simplified;
}
