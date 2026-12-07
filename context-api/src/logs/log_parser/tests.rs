use super::*;


#[test]
fn test_parse_simple_event() {
    let json = r#"{
        "timestamp": "2026-03-14T00:55:30.028572Z",
        "level": "INFO",
        "fields": {
            "message": "test message",
            "some_field": "value"
        },
        "target": "test_target",
        "filename": "test.rs",
        "line_number": 42
    }"#;

    let parser = LogParser::new();
    let entries = parser.parse(json);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].level, "INFO");
    assert_eq!(entries[0].message, "test message");
    assert_eq!(entries[0].file.as_deref(), Some("test.rs"));
    assert_eq!(entries[0].source_line, Some(42));
    assert!(entries[0].fields.contains_key("some_field"));
}

#[test]
fn test_parse_multiple_entries() {
    let json = r#"{"timestamp": "t1", "level": "INFO", "fields": {"message": "first"}}
{"timestamp": "t2", "level": "WARN", "fields": {"message": "second"}}"#;

    let parser = LogParser::new();
    let entries = parser.parse(json);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].message, "first");
    assert_eq!(entries[1].message, "second");
    assert_eq!(entries[1].level, "WARN");
}

#[test]
fn test_parse_span_enter() {
    let parser = LogParser::new();
    let content = r#"{"timestamp":"2024-01-01T00:00:00.000000Z","level":"INFO","fields":{"message":"enter"},"target":"test","span":{"name":"my_function"}}"#;
    let entries = parser.parse(content);

    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry.level, "INFO");
    assert_eq!(entry.event_type, "span_enter");
    assert_eq!(entry.span_name.as_deref(), Some("my_function"));
}

#[test]
fn test_parse_span_close() {
    let parser = LogParser::new();
    let content = r#"{"timestamp":"2024-01-01T00:00:00.000000Z","level":"INFO","fields":{"message":"close"},"target":"test","span":{"name":"my_function"}}"#;
    let entries = parser.parse(content);

    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry.level, "INFO");
    assert_eq!(entry.event_type, "span_exit");
    assert_eq!(entry.span_name.as_deref(), Some("my_function"));
}

#[test]
fn test_calculate_depth() {
    let parser = LogParser::new();
    let entry1 =
        r#"{"level":"INFO","fields":{"message":"test"},"spans":[]}"#;
    let entry2 = r#"{"level":"INFO","fields":{"message":"test"},"spans":[{"name":"a"}]}"#;
    let entry3 = r#"{"level":"INFO","fields":{"message":"test"},"spans":[{"name":"a"},{"name":"b"}]}"#;

    let entries =
        parser.parse(&format!("{}\n{}\n{}", entry1, entry2, entry3));
    assert_eq!(entries[0].depth, 0);
    assert_eq!(entries[1].depth, 1);
    assert_eq!(entries[2].depth, 2);
}

#[test]
fn test_strip_ansi_codes() {
    assert_eq!(strip_ansi_codes("\x1b[31mred\x1b[0m"), "red");
    assert_eq!(strip_ansi_codes("no codes"), "no codes");
}

#[test]
fn test_parse_panic_location() {
    let msg = "panicked at src/main.rs:42:5: assertion failed";
    let result = parse_panic_location(msg);
    assert!(result.is_some());
    let (file, line, col) = result.unwrap();
    assert_eq!(file, "src/main.rs");
    assert_eq!(line, 42);
    assert_eq!(col, 5);
}

#[test]
fn test_default_impl() {
    let parser = LogParser::default();
    let entries =
        parser.parse(r#"{"level":"DEBUG","fields":{"message":"hi"}}"#);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].message, "hi");
}
