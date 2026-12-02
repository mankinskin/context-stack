//! Output budget: fit a `Response` JSON into `max_output` bytes by
//! shortening lists, render text and vertex labels item-wise, never
//! cutting JSON text.

use serde_json::{
    Map,
    Value,
    json,
};

/// JSON pointers of the lists that may be shortened.
const LISTS: &[&str] = &[
    "/ok/graphs/graphs",
    "/ok/search/parents",
    "/ok/inputs/items",
    "/ok/vertex/parents",
    "/ok/vertex/composition",
    "/ok/read/inputs",
    "/ok/read/skipped",
    "/ok/render/graph/vertices",
    "/ok/render/graph/edges",
    "/ok/log_list/logs",
    "/ok/log_entries/entries",
    "/ok/log_query_result/entries",
    "/ok/log_search_result/results",
];

/// JSON pointers of strings that may be shortened at line boundaries.
const TEXTS: &[&str] = &["/ok/render/text"];

/// JSON pointers of every vertex label a request's `label_width` applies
/// to (`"full"` can make them large); `*` matches every list index. A shortened label gets
/// `label_truncated: true`.
const LABELS: &[&str] = &[
    "/ok/vertex/token/label",
    "/ok/vertex/composition/*/child/label",
    "/ok/vertex/parents/*/parent/label",
    "/ok/inputs/items/*/vertex/label",
    "/ok/search/outcome/token/label",
    "/ok/search/outcome/host/label",
    "/ok/search/parents/*/parent/label",
    "/ok/search/path/root/label",
    "/ok/search/path/start_path/*/parent/label",
    "/ok/search/path/start_path/*/child/label",
    "/ok/search/path/end_path/*/parent/label",
    "/ok/search/path/end_path/*/child/label",
    "/ok/render/graph/vertices/*/label",
];

const HINT: &str = "output exceeded the MCP output budget and lists were shortened; \
                    ask for fewer items (limit), a smaller label_width, a part of a \
                    long vertex text (span), or render a subgraph with root and depth";

/// The serialized result and whether it had to be replaced by an error.
pub(crate) struct Fitted {
    pub text: String,
    pub overflow: bool,
}

/// Shortened JSON objects have sorted keys (`serde_json::Value` without
/// `preserve_order`).
pub(crate) fn fit(
    mut value: Value,
    max_output: usize,
) -> Fitted {
    let text = to_string(&value);
    if text.len() <= max_output {
        return Fitted {
            text,
            overflow: false,
        };
    }
    let original_bytes = text.len();
    let mut shortened = Map::new();
    loop {
        let Some(item) = largest_shrinkable(&value) else {
            return Fitted {
                text: overflow_error(&value, original_bytes, max_output),
                overflow: true,
            };
        };
        shrink(&mut value, item, &mut shortened);
        mark(&mut value, &shortened);
        let text = to_string(&value);
        if text.len() <= max_output {
            return Fitted {
                text,
                overflow: false,
            };
        }
    }
}

fn to_string(value: &Value) -> String {
    serde_json::to_string(value).expect("JSON values serialize")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    List,
    Text,
    Label,
}

/// The largest shrinkable item. Lists of one item come last, so a single
/// item with a long label keeps its shortened label rather than vanishing.
fn largest_shrinkable(value: &Value) -> Option<(String, Kind)> {
    let lists = LISTS.iter().map(|pointer| (pointer.to_string(), Kind::List));
    let texts = TEXTS.iter().map(|pointer| (pointer.to_string(), Kind::Text));
    let labels = LABELS
        .iter()
        .flat_map(|pattern| expand(value, pattern))
        .map(|pointer| (pointer, Kind::Label));
    let candidates: Vec<_> = lists
        .chain(texts)
        .chain(labels)
        .filter_map(|(pointer, kind)| {
            let (size, last) = match value.pointer(&pointer)? {
                Value::Array(items) if !items.is_empty() =>
                    (to_string(&Value::Array(items.clone())).len(), items.len() == 1),
                Value::String(text) if !text.is_empty() => (text.len(), false),
                _ => return None,
            };
            Some((last, size, pointer, kind))
        })
        .collect();
    candidates
        .into_iter()
        .max_by_key(|(last, size, _, _)| (!last, *size))
        .map(|(_, _, pointer, kind)| (pointer, kind))
}

/// The pointers matching `pattern` in `value`, `*` matching every index of
/// an array.
fn expand(
    value: &Value,
    pattern: &str,
) -> Vec<String> {
    match pattern.split_once("/*") {
        None => vec![pattern.to_string()],
        Some((head, tail)) => match value.pointer(head) {
            Some(Value::Array(items)) => (0..items.len())
                .flat_map(|i| expand(value, &format!("{head}/{i}{tail}")))
                .collect(),
            _ => Vec::new(),
        },
    }
}

fn shrink(
    value: &mut Value,
    (pointer, kind): (String, Kind),
    shortened: &mut Map<String, Value>,
) {
    let pointer = pointer.as_str();
    let entry = shortened.get(pointer).cloned();
    match value.pointer_mut(pointer) {
        Some(Value::Array(items)) => {
            let total = entry
                .as_ref()
                .and_then(|e| e["total"].as_u64())
                .unwrap_or(items.len() as u64);
            items.truncate(items.len() / 2);
            shortened.insert(
                pointer.into(),
                json!({ "kept": items.len(), "total": total }),
            );
        },
        Some(Value::String(text)) => {
            let total = entry
                .as_ref()
                .and_then(|e| e["total_bytes"].as_u64())
                .unwrap_or(text.len() as u64);
            let mut cut = text.len() / 2;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            let cut = match kind {
                Kind::Label => cut,
                _ => text[..cut]
                    .rfind('\n')
                    .map_or(cut, |line_end| line_end + 1),
            };
            text.truncate(cut);
            shortened.insert(
                pointer.into(),
                json!({ "kept_bytes": text.len(), "total_bytes": total }),
            );
            if kind == Kind::Label {
                let token = &pointer[..pointer.len() - "/label".len()];
                if let Some(Value::Object(token)) = value.pointer_mut(token) {
                    token.insert("label_truncated".into(), Value::Bool(true));
                }
            }
        },
        _ => {},
    }
}

fn mark(
    value: &mut Value,
    shortened: &Map<String, Value>,
) {
    if let Value::Object(object) = value {
        object.insert("truncated_output".into(), Value::Bool(true));
        object
            .insert("truncated_items".into(), Value::Object(shortened.clone()));
        object.insert("truncated_hint".into(), Value::String(HINT.into()));
    }
}

/// Nothing left to shorten: a `too_large` error response instead.
fn overflow_error(
    value: &Value,
    bytes: usize,
    max_output: usize,
) -> String {
    let mut error = json!({
        "error": {
            "kind": "too_large",
            "message": format!(
                "result of {bytes} bytes exceeds the MCP output budget of {max_output} bytes"
            ),
            "hint": "narrow the request (limit, root/depth); start the server with a larger --max-output for big results",
        },
        "truncated_output": true,
    });
    if let Some(id) = value.get("id") {
        error["id"] = id.clone();
    }
    to_string(&error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_lists_and_keeps_valid_json() {
        let items: Vec<_> = (0..100)
            .map(|i| json!({ "id": i, "label": "x".repeat(50) }))
            .collect();
        let value = json!({ "ok": { "inputs": { "total": 100, "items": items } } });
        let fitted = fit(value, 1500);
        assert!(!fitted.overflow);
        assert!(fitted.text.len() <= 1500);
        let parsed: Value = serde_json::from_str(&fitted.text).unwrap();
        assert_eq!(parsed["truncated_output"], true);
        let entry = &parsed["truncated_items"]["/ok/inputs/items"];
        assert_eq!(entry["total"], 100);
        assert_eq!(
            entry["kept"].as_u64().unwrap() as usize,
            parsed["ok"]["inputs"]["items"]
                .as_array()
                .unwrap()
                .len()
        );
    }

    #[test]
    fn shortens_full_labels_and_keeps_the_item() {
        let label: String = "ab\u{e9}".repeat(1000);
        let token = json!({ "index": 7, "width": 3000, "label": label });
        let value = json!({ "ok": {
            "vertex": { "token": token.clone(), "composition": [], "parents": [] },
            "inputs": { "total": 1, "items": [{ "id": 0, "vertex": token }] },
        } });
        let fitted = fit(value, 2000);
        assert!(!fitted.overflow);
        assert!(fitted.text.len() <= 2000);
        let parsed: Value = serde_json::from_str(&fitted.text).unwrap();
        for pointer in ["/ok/vertex/token", "/ok/inputs/items/0/vertex"] {
            let token = parsed.pointer(pointer).unwrap();
            let kept = token["label"].as_str().unwrap();
            assert!(!kept.is_empty() && label.starts_with(kept), "{pointer}");
            assert_eq!(token["label_truncated"], true);
            let entry = &parsed["truncated_items"][format!("{pointer}/label")];
            assert_eq!(entry["total_bytes"].as_u64(), Some(label.len() as u64));
        }
        assert_eq!(parsed["truncated_output"], true);
    }

    #[test]
    fn unshrinkable_becomes_error() {
        let value =
            json!({ "id": 3, "ok": { "export": { "data": "y".repeat(500) } } });
        let fitted = fit(value, 100);
        assert!(fitted.overflow);
        let parsed: Value = serde_json::from_str(&fitted.text).unwrap();
        assert_eq!(parsed["error"]["kind"], "too_large");
        assert_eq!(parsed["id"], 3);
    }
}
