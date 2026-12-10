//! Request traces: one trace/v1 file per request in `<graph>.ctx.logs/`,
//! written by a `RequestTrace` sink on the request span (08_TRACES.md §2).

use std::{
    fs,
    path::Path,
    sync::Arc,
    time::{
        Duration,
        SystemTime,
    },
};

use context_telemetry::{
    Fields,
    layers::RequestTrace,
};
use serde_json::json;
use tracing::Span;

/// Request traces of a graph are capped by size, too (the count is a setting).
pub(crate) const MAX_BYTES: u64 = 1 << 30;

/// Commands whose traces are not kept: log commands would trace themselves
/// into the list they read, and `delete` removes the directory.
pub(crate) fn is_traced(command: &str) -> bool {
    !matches!(
        command,
        "list_logs" | "get_log" | "query_log" | "analyze_log" | "search_logs" | "delete_log" | "delete_logs" | "delete"
    )
}

pub(crate) struct Header<'a> {
    pub graph: &'a str,
    pub request: Option<u64>,
    pub tenant: Option<&'a str>,
    pub command: &'a str,
    pub daemon_version: &'a str,
    pub trace: u64,
    pub generation_before: Option<u64>,
}

/// Remove the oldest trace files of `dir` until at most `keep` files and
/// `max_bytes` remain.
pub(crate) fn prune(
    dir: &Path,
    keep: usize,
    max_bytes: u64,
) {
    let Ok(read) = fs::read_dir(dir) else { return };
    let mut files: Vec<_> = read
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
        .filter_map(|entry| Some((entry.file_name(), entry.metadata().ok()?.len(), entry.path())))
        .collect();
    // Names start with the start time.
    files.sort();
    let mut bytes: u64 = files.iter().map(|(_, len, _)| len).sum();
    let mut count = files.len();
    for (_, len, path) in files {
        if count <= keep && bytes <= max_bytes {
            break;
        }
        if fs::remove_file(path).is_ok() {
            count -= 1;
            bytes -= len;
        }
    }
}

/// Create the trace file of a request, leaving room for it under `keep`.
/// Returns `None` (after a warning) if the file cannot be created: a
/// request is never refused for its trace.
pub(crate) fn start(
    dir: &Path,
    keep: usize,
    span: &Span,
    header: Header<'_>,
    fields: Fields,
    at: SystemTime,
) -> Option<Arc<RequestTrace>> {
    prune(dir, keep.saturating_sub(1), MAX_BYTES);
    let now = chrono::Utc::now();
    let stamp = now.format("%Y%m%dT%H%M%S%3f");
    let request = header.request.map_or_else(|| "x".to_owned(), |id| id.to_string());
    let name = format!("{stamp}-{request}-{}.jsonl", header.command);
    let record = json!({
        "graph": header.graph,
        "request": header.request,
        "tenant": header.tenant,
        "command": header.command,
        "started": now.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        "daemon_version": header.daemon_version,
        "trace": header.trace,
        "graph_generation_before": header.generation_before,
    });
    match RequestTrace::create(&dir.join(&name), span, record, fields, at) {
        Ok(trace) => Some(trace),
        Err(err) => {
            tracing::warn!(target: "context::request", dir = %dir.display(), %err, "cannot create the request trace");
            None
        },
    }
}

pub(crate) fn finish(
    trace: &RequestTrace,
    ok: bool,
    elapsed: Duration,
    generation_after: Option<u64>,
) {
    let footer = json!({
        "outcome": if ok { "ok" } else { "error" },
        "ms": elapsed.as_millis() as u64,
        "graph_generation_after": generation_after,
    });
    if let Err(err) = trace.finish(footer) {
        tracing::warn!(target: "context::request", %err, "cannot finish the request trace");
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn files(dir: &Path, names: &[(&str, usize)]) {
        for (name, len) in names {
            fs::write(dir.join(name), vec![b'x'; *len]).unwrap();
        }
    }

    fn left(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn prune_removes_the_oldest_by_count_and_by_size_and_only_trace_files() {
        let tmp = TempDir::new().unwrap();
        files(tmp.path(), &[("1.jsonl", 10), ("2.jsonl", 10), ("3.jsonl", 10), ("notes.txt", 10)]);
        prune(tmp.path(), 2, 1000);
        assert_eq!(left(tmp.path()), ["2.jsonl", "3.jsonl", "notes.txt"]);
        prune(tmp.path(), 5, 15);
        assert_eq!(left(tmp.path()), ["3.jsonl", "notes.txt"]);
    }
}
