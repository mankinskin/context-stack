use std::fs;

use tempfile::TempDir;

use super::*;

const SPAN_NEW: &str = r#"{"v":1,"at":"2026-12-09T21:55:39.310123Z","rec":"span_new","span":17,"parent":12,"name":"sequence","target":"context::read","level":"DEBUG","thread":"t","fields":{"sequence":0,"chars":12}}"#;
const EVENT: &str = r#"{"v":1,"at":"2026-12-09T21:55:39.310200Z","rec":"event","span":17,"name":"read.step","target":"context::read","level":"TRACE","file":"context-read/src/reader.rs","line":88,"fields":{"width":3}}"#;
const CLOSE: &str = r#"{"v":1,"at":"2026-12-09T21:55:39.310300Z","rec":"span_close","span":17,"busy_ns":81233,"idle_ns":0}"#;

fn read(content: &str) -> Result<Vec<TraceRecord>, LogError> {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("t.jsonl");
    fs::write(&path, content).unwrap();
    read_records(&path, "t.jsonl")
}

#[test]
fn every_record_kind_of_the_spec_parses() {
    let records = read(&format!("{SPAN_NEW}\n{EVENT}\n\n{CLOSE}\n")).unwrap();
    assert!(matches!(&records[0], TraceRecord::SpanNew { span: 17, parent: Some(12), .. }));
    assert!(matches!(&records[1], TraceRecord::Event { span: Some(17), line: Some(88), .. }));
    assert!(matches!(&records[2], TraceRecord::SpanClose { busy_ns: 81233, .. }));
    assert_eq!(records.len(), 3);
}

#[test]
fn a_last_line_cut_inside_a_multibyte_character_is_dropped() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("t.jsonl");
    let mut bytes = format!("{SPAN_NEW}\n").into_bytes();
    bytes.extend_from_slice(b"{\"v\":1,\"rec\":\"event\",\"fields\":{\"m\":\"\xC3");
    fs::write(&path, bytes).unwrap();
    assert_eq!(read_records(&path, "t.jsonl").unwrap().len(), 1);
}

#[test]
fn a_cut_last_line_is_dropped_and_a_bad_middle_line_is_an_error() {
    assert_eq!(read(&format!("{SPAN_NEW}\n{{\"v\":1,\"rec\":\"ev")).unwrap().len(), 1);
    let err = read(&format!("{SPAN_NEW}\nnot json\n{CLOSE}\n")).unwrap_err();
    assert!(matches!(err, LogError::InvalidTrace { line: 2, .. }), "{err}");
}
