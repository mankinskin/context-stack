use context_api::types::logs::TraceRecord;
use tempfile::TempDir;

use super::*;

/// A finished request trace: header, `request` › `sequence` spans, two
/// events (one ERROR), footer.
fn sample(command: &str) -> String {
    let lines = [
        r#"{"v":1,"at":"2026-12-09T21:55:39.000000Z","rec":"header","graph":"g","request":7,"tenant":"cli","command":"COMMAND","started":"2026-12-09T21:55:39.000000Z","daemon_version":"0.1.0","graph_generation_before":3}"#,
        r#"{"v":1,"at":"2026-12-09T21:55:39.000001Z","rec":"span_new","span":1,"name":"request","target":"context_daemon","level":"DEBUG","fields":{"command":"COMMAND"}}"#,
        r#"{"v":1,"at":"2026-12-09T21:55:39.000002Z","rec":"span_new","span":2,"parent":1,"name":"sequence","target":"context::read","level":"DEBUG","fields":{"chars":12}}"#,
        r#"{"v":1,"at":"2026-12-09T21:55:39.000003Z","rec":"event","span":2,"name":"read.step","target":"context::read","level":"TRACE","file":"r.rs","line":8,"fields":{"width":3}}"#,
        r#"{"v":1,"at":"2026-12-09T21:55:39.000004Z","rec":"event","span":2,"name":"event","target":"context_daemon","level":"ERROR","fields":{"message":"boom"}}"#,
        r#"{"v":1,"at":"2026-12-09T21:55:39.000005Z","rec":"span_close","span":2,"busy_ns":50,"idle_ns":5}"#,
        r#"{"v":1,"at":"2026-12-09T21:55:39.000006Z","rec":"span_close","span":1,"busy_ns":90,"idle_ns":10}"#,
        r#"{"v":1,"at":"2026-12-09T21:55:39.000007Z","rec":"footer","outcome":"ok","ms":4,"graph_generation_after":4,"records":8,"groups":["read"]}"#,
    ];
    lines.join("\n").replace("COMMAND", command) + "\n"
}

fn write(
    dir: &Path,
    name: &str,
    content: &str,
) {
    fs::write(dir.join(name), content).unwrap();
}

#[test]
fn list_logs_reads_header_and_footer_newest_first() {
    let tmp = TempDir::new().unwrap();
    write(tmp.path(), "20261209T215539000-7-read.jsonl", &sample("read"));
    write(tmp.path(), "20261209T215540000-8-search.jsonl", &sample("search"));
    write(tmp.path(), "notes.txt", "not a trace");

    let logs = list_logs(tmp.path(), None, 100).unwrap();
    assert_eq!(logs.iter().map(|log| log.command.as_str()).collect::<Vec<_>>(), ["search", "read"]);
    let read = &logs[1];
    assert_eq!(read.tenant.as_deref(), Some("cli"));
    assert_eq!(read.outcome.as_deref(), Some("ok"));
    assert_eq!((read.ms, read.records, read.groups.clone()), (Some(4), 8, vec!["read".to_string()]));
    assert_eq!(list_logs(tmp.path(), Some("search"), 100).unwrap().len(), 1);
    assert_eq!(list_logs(tmp.path(), None, 1).unwrap().len(), 1);
    assert!(list_logs(&tmp.path().join("missing"), None, 10).unwrap().is_empty());
}

#[test]
fn a_trace_without_footer_is_counted_from_its_records() {
    let tmp = TempDir::new().unwrap();
    let cut: String = sample("read").lines().take(4).collect::<Vec<_>>().join("\n");
    write(tmp.path(), "20261209T215539000-7-read.jsonl", &cut);
    let info = &list_logs(tmp.path(), None, 10).unwrap()[0];
    assert_eq!((info.outcome.clone(), info.records, info.groups.clone()), (None, 4, vec!["read".to_string()]));
}

#[test]
fn get_log_pages_concatenate_to_the_file_and_filter() {
    let tmp = TempDir::new().unwrap();
    write(tmp.path(), "a.jsonl", &sample("read"));
    let whole = log_parser::read_records(&tmp.path().join("a.jsonl"), "a.jsonl").unwrap();
    let mut paged = Vec::new();
    for offset in (0..whole.len()).step_by(3) {
        let (page, total) = get_log(tmp.path(), "a.jsonl", None, 3, offset).unwrap();
        assert_eq!(total, whole.len());
        paged.extend(page);
    }
    assert_eq!(paged, whole);
    assert_eq!(get_log(tmp.path(), "a.jsonl", Some("error"), 10, 0).unwrap().1, 1);
    assert_eq!(get_log(tmp.path(), "a.jsonl", Some("read.step"), 10, 0).unwrap().1, 1);
    assert_eq!(get_log(tmp.path(), "a.jsonl", Some("span_new"), 10, 0).unwrap().1, 2);
}

#[test]
fn query_and_search_select_records_by_jq() {
    let tmp = TempDir::new().unwrap();
    write(tmp.path(), "a.jsonl", &sample("read"));
    write(tmp.path(), "b.jsonl", &sample("search"));
    let query = r#"select(.rec == "event" and .name == "read.step")"#;
    let (found, total) = query_log(tmp.path(), "a.jsonl", query, 10).unwrap();
    assert_eq!((found.len(), total), (1, 1));
    assert!(matches!(&found[0], TraceRecord::Event { name, .. } if name == "read.step"));
    let (results, files) = search_logs(tmp.path(), query, 10).unwrap();
    assert_eq!((results.len(), files), (2, 2));
    assert!(matches!(query_log(tmp.path(), "a.jsonl", "(((", 10), Err(LogError::QueryError(_))));
}

#[test]
fn analyze_log_gives_the_span_tree_with_times_counts_and_errors() {
    let tmp = TempDir::new().unwrap();
    write(tmp.path(), "a.jsonl", &sample("read"));
    let analysis = analyze_log(tmp.path(), "a.jsonl").unwrap();
    assert_eq!(analysis.records, 8);
    let tree: Vec<_> = analysis.spans.iter().map(|span| (span.name.as_str(), span.depth, span.busy_ns)).collect();
    assert_eq!(tree, [("request", 0, Some(90)), ("sequence", 1, Some(50))]);
    assert_eq!(analysis.by_name["read.step"], 1);
    assert_eq!(analysis.by_level["ERROR"], 1);
    assert_eq!(analysis.errors.len(), 1);
}

#[test]
fn delete_commands_report_counts_and_bytes_and_keep_other_files() {
    let tmp = TempDir::new().unwrap();
    write(tmp.path(), "a.jsonl", "12345");
    write(tmp.path(), "b.jsonl", "123");
    write(tmp.path(), "c.jsonl", "1");
    write(tmp.path(), "keep.txt", "keep me");
    let one = delete_log(tmp.path(), "a.jsonl").unwrap();
    assert_eq!((one.deleted_count, one.freed_bytes), (1, 5));
    assert_eq!(delete_logs(tmp.path(), Some(1)).unwrap().deleted_count, 0);
    let rest = delete_logs(tmp.path(), None).unwrap();
    assert_eq!((rest.deleted_count, rest.freed_bytes), (2, 4));
    assert!(tmp.path().join("keep.txt").exists());
    assert_eq!(delete_logs(&tmp.path().join("missing"), None).unwrap().deleted_count, 0);
    assert!(matches!(delete_log(tmp.path(), "a.jsonl"), Err(LogError::FileNotFound { .. })));
}

#[test]
fn log_commands_reject_names_that_are_not_plain_trace_names() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("logs");
    fs::create_dir(&dir).unwrap();
    let victim = tmp.path().join("victim.jsonl");
    fs::write(&victim, sample("read")).unwrap();
    write(&dir, "ok.jsonl", &sample("read"));
    write(&dir, "notes.txt", "keep");
    let absolute = victim.display().to_string();
    for name in [absolute.as_str(), "../victim.jsonl", "sub/ok.jsonl", "..\\victim.jsonl", "..", ".jsonl", "notes.txt", "ok.log", ""] {
        assert!(matches!(get_log(&dir, name, None, 10, 0), Err(LogError::InvalidFilename { .. })), "get_log {name:?}");
        assert!(matches!(analyze_log(&dir, name), Err(LogError::InvalidFilename { .. })), "analyze_log {name:?}");
        assert!(matches!(delete_log(&dir, name), Err(LogError::InvalidFilename { .. })), "delete_log {name:?}");
    }
    assert!(victim.exists() && dir.join("notes.txt").exists());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&victim, dir.join("link.jsonl")).unwrap();
        assert!(matches!(get_log(&dir, "link.jsonl", None, 10, 0), Err(LogError::InvalidFilename { .. })));
        assert!(matches!(delete_log(&dir, "link.jsonl"), Err(LogError::InvalidFilename { .. })));
    }
}
