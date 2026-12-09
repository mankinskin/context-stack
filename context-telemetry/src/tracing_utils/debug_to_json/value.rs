//! Parsing of Rust Debug-formatted strings into JSON values

/// Parse a token-like value: "text"(index) -> {"text": "text", "index": index}
fn parse_token_value(s: &str) -> Option<serde_json::Value> {
    let s = s.trim();

    // Pattern: "text"(number) or 'text'(number)
    if !s.starts_with('"') && !s.starts_with('\'') {
        return None;
    }

    let quote_char = s.chars().next()?;
    let end_quote = s[1..].find(quote_char)?;
    let text = &s[1..end_quote + 1];

    let after_quote = &s[end_quote + 2..];
    if !after_quote.starts_with('(') || !after_quote.ends_with(')') {
        return None;
    }

    let index_str = &after_quote[1..after_quote.len() - 1];
    let index: i64 = index_str.parse().ok()?;

    let mut obj = serde_json::Map::new();
    obj.insert(
        "text".to_string(),
        serde_json::Value::String(text.to_string()),
    );
    obj.insert("index".to_string(), serde_json::Value::Number(index.into()));

    Some(serde_json::Value::Object(obj))
}

/// Map of known enum variants to their parent enum type
fn get_enum_parent(variant: &str) -> Option<&'static str> {
    match variant {
        "Some" | "None" => Some("Option"),
        "Ok" | "Err" => Some("Result"),
        _ => None,
    }
}

fn matching_delimiter(open: char) -> Option<char> {
    match open {
        '{' => Some('}'),
        '(' => Some(')'),
        '[' => Some(']'),
        '<' => Some('>'),
        _ => None,
    }
}

fn update_nesting_depth(
    depth: &mut i32,
    c: char,
) {
    match c {
        '(' | '[' | '<' | '{' => *depth += 1,
        ')' | ']' | '>' | '}' => *depth -= 1,
        _ => {},
    }
}

fn find_balanced_end(
    s: &str,
    content_start: usize,
    open: char,
    close: char,
) -> Option<usize> {
    let mut depth = 1;

    for (i, c) in s[content_start..].char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some(content_start + i);
            }
        }
    }

    None
}

fn is_valid_debug_type_name(name: &str) -> bool {
    !(name.is_empty()
        || name.contains(' ')
        || name.contains('"')
        || name.contains('[')
        || name.contains(']'))
}

fn insert_debug_type_fields(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    struct_name: &str,
) {
    if let Some(parent_enum) = get_enum_parent(struct_name) {
        obj.insert(
            "_type".to_string(),
            serde_json::Value::String(parent_enum.to_string()),
        );
        obj.insert(
            "_variant".to_string(),
            serde_json::Value::String(struct_name.to_string()),
        );
    } else {
        obj.insert(
            "_type".to_string(),
            serde_json::Value::String(struct_name.to_string()),
        );
    }
}

fn split_top_level_items(s: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut depth = 0;
    let mut start = 0;

    for (i, c) in s.char_indices() {
        update_nesting_depth(&mut depth, c);
        if c == ',' && depth == 0 {
            items.push(s[start..i].trim());
            start = i + c.len_utf8();
        }
    }

    items.push(s[start..].trim());
    items
}

fn split_top_level_field(item: &str) -> Option<(&str, &str)> {
    let mut depth = 0;

    for (i, c) in item.char_indices() {
        update_nesting_depth(&mut depth, c);
        if c == ':' && depth == 0 {
            return Some((item[..i].trim(), item[i + c.len_utf8()..].trim()));
        }
    }

    None
}

fn parse_rust_array_value(s: &str) -> Option<serde_json::Value> {
    if s.starts_with('[') && s.ends_with(']') {
        let inner = &s[1..s.len() - 1];
        return Some(serde_json::Value::Array(parse_tuple_fields(inner)));
    }

    None
}

fn parse_rust_map_value(s: &str) -> Option<serde_json::Value> {
    if !(s.starts_with('{') && s.ends_with('}')) {
        return None;
    }
    if serde_json::from_str::<serde_json::Value>(s).is_ok() {
        return None;
    }

    let inner = &s[1..s.len() - 1];
    let mut obj = serde_json::Map::new();
    parse_struct_fields(inner, &mut obj);
    if obj.is_empty() {
        None
    } else {
        Some(serde_json::Value::Object(obj))
    }
}

fn parse_phantom_data_value(s: &str) -> Option<serde_json::Value> {
    if !(s.starts_with("PhantomData<") && s.ends_with('>')) {
        return None;
    }

    let inner = &s[12..s.len() - 1];
    let mut obj = serde_json::Map::new();
    obj.insert(
        "_type".to_string(),
        serde_json::Value::String("PhantomData".to_string()),
    );
    obj.insert(
        "type_param".to_string(),
        serde_json::Value::String(inner.to_string()),
    );
    Some(serde_json::Value::Object(obj))
}

fn parse_primitive_value(s: &str) -> Option<serde_json::Value> {
    if s.starts_with('"') && s.ends_with('"') {
        return Some(serde_json::Value::String(s[1..s.len() - 1].to_string()));
    }
    if let Ok(n) = s.parse::<i64>() {
        return Some(serde_json::Value::Number(n.into()));
    }
    if let Ok(n) = s.parse::<f64>() {
        if let Some(num) = serde_json::Number::from_f64(n) {
            return Some(serde_json::Value::Number(num));
        }
    }
    if s == "true" || s == "false" {
        return Some(serde_json::Value::Bool(s == "true"));
    }
    if s == "()" {
        return Some(serde_json::Value::Null);
    }

    None
}

fn starts_with_type_name(s: &str) -> bool {
    s.chars()
        .next()
        .map(|c| c.is_ascii_uppercase())
        .unwrap_or(false)
        && (s.contains('{') || s.contains('(') || s.contains("::"))
}

fn has_debug_prefix(s: &str) -> bool {
    ["Some(", "None", "Ok(", "Err(", "PhantomData"]
        .iter()
        .any(|prefix| s.starts_with(prefix))
}

/// Try to parse a Rust Debug-formatted struct, e.g., "StructName { field: value }"
fn parse_rust_debug(s: &str) -> Option<serde_json::Value> {
    let s = s.trim();

    // Don't try to parse arrays as structs
    if s.starts_with('[') {
        return None;
    }

    // Handle unit variants like "None" without braces
    if s == "None" {
        let mut obj = serde_json::Map::new();
        obj.insert(
            "_type".to_string(),
            serde_json::Value::String("Option".to_string()),
        );
        obj.insert(
            "_variant".to_string(),
            serde_json::Value::String("None".to_string()),
        );
        return Some(serde_json::Value::Object(obj));
    }

    // Check if it looks like "Name { ... }" or "Name(...)"
    let brace_pos = s.find(|c| c == '{' || c == '(');
    let brace_pos = brace_pos?;

    let struct_name = s[..brace_pos].trim();

    // struct_name must be a valid identifier (alphanumeric, ::, _, no quotes/brackets)
    if !is_valid_debug_type_name(struct_name) {
        return None;
    }

    let open_brace = s.chars().nth(brace_pos)?;
    let close_brace = matching_delimiter(open_brace)?;

    // Find matching close brace
    let content_start = brace_pos + 1;
    let content_end =
        find_balanced_end(s, content_start, open_brace, close_brace)?;
    let content = &s[content_start..content_end];

    let mut obj = serde_json::Map::new();

    // Check if this is a known enum variant (e.g., Some, Ok, Err)
    // If so, use the parent enum as _type and add _variant
    insert_debug_type_fields(&mut obj, struct_name);

    // Parse fields
    if open_brace == '{' {
        // Named fields: "field: value, field2: value2"
        parse_struct_fields(content, &mut obj);
    } else {
        // Tuple fields: "value1, value2"
        let values = parse_tuple_fields(content);
        if !values.is_empty() {
            obj.insert("_values".to_string(), serde_json::Value::Array(values));
        }
    }

    Some(serde_json::Value::Object(obj))
}

/// Parse struct fields like "field: value, field2: value2"
fn parse_struct_fields(
    s: &str,
    obj: &mut serde_json::Map<String, serde_json::Value>,
) {
    for item in split_top_level_items(s) {
        if let Some((key, value)) = split_top_level_field(item) {
            if !key.is_empty() {
                obj.insert(key.to_string(), try_parse_value(value));
            }
        }
    }
}

/// Parse tuple fields
fn parse_tuple_fields(s: &str) -> Vec<serde_json::Value> {
    split_top_level_items(s)
        .into_iter()
        .filter(|value| !value.is_empty())
        .map(try_parse_value)
        .collect()
}

/// Try to parse a value into a more structured form
pub(super) fn try_parse_value(s: &str) -> serde_json::Value {
    let s = s.trim();

    // Try parsing as a Rust array [...] first
    if let Some(parsed) = parse_rust_array_value(s) {
        return parsed;
    }

    // Try parsing as a Rust HashMap/BTreeMap {key: value, ...}
    // Only if not valid JSON (JSON is handled separately)
    if let Some(parsed) = parse_rust_map_value(s) {
        return parsed;
    }

    // Try parsing as a token like "a"(0) -> {"text": "a", "index": 0}
    if let Some(parsed) = parse_token_value(s) {
        return parsed;
    }

    // Try parsing as a nested struct
    if let Some(parsed) = parse_rust_debug(s) {
        return parsed;
    }

    // Handle PhantomData<...> by extracting the type parameter
    if let Some(parsed) = parse_phantom_data_value(s) {
        return parsed;
    }

    if let Some(parsed) = parse_primitive_value(s) {
        return parsed;
    }

    // Fallback: return as string
    serde_json::Value::String(s.to_string())
}

/// Check if a string looks like it might be a parseable Rust debug value
pub(super) fn looks_like_rust_debug(s: &str) -> bool {
    let s = s.trim();
    // Struct/Enum patterns: Name { ... }, Name(...), Name
    // Array pattern: [...]
    // HashMap pattern: {key: value, ...}
    // Token pattern: "text"(num)
    // Option/Result: Some(...), None, Ok(...), Err(...)
    // With path: path::Name { ... }
    s.starts_with('[')
        || (s.starts_with('{') && s.ends_with('}'))
        || (s.starts_with('"') && s.contains('('))
        || has_debug_prefix(s)
        || starts_with_type_name(s)
}
