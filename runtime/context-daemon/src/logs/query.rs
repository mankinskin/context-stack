use std::path::Path;

use context_api::{
    error::LogError,
    types::logs::{
        LogFileSearchResult,
        TraceRecord,
    },
};

use super::{
    log_parser::read_records,
    resolve_log_file,
    trace_files,
};

fn kind(record: &TraceRecord) -> &'static str {
    match record {
        TraceRecord::Header { .. } => "header",
        TraceRecord::SpanNew { .. } => "span_new",
        TraceRecord::Enter { .. } => "enter",
        TraceRecord::Event { .. } => "event",
        TraceRecord::Exit { .. } => "exit",
        TraceRecord::SpanClose { .. } => "span_close",
        TraceRecord::Footer { .. } => "footer",
    }
}

/// Whether `filter` names the level, the kind of the record (`event`,
/// `span_new`, …) or its name or target; case-insensitive for levels and kinds.
fn matches_filter(
    record: &TraceRecord,
    filter: &str,
) -> bool {
    let (name, target, level) = match record {
        TraceRecord::Event { name, target, level, .. } | TraceRecord::SpanNew { name, target, level, .. } =>
            (Some(name), Some(target), Some(level)),
        _ => (None, None, None),
    };
    level.is_some_and(|level| level.eq_ignore_ascii_case(filter))
        || kind(record).eq_ignore_ascii_case(filter)
        || name.is_some_and(|name| name == filter)
        || target.is_some_and(|target| target == filter)
}

/// A page of the records of a trace file, in file order, with the total
/// number of records that match `filter` (see [`matches_filter`]).
pub fn get_log(
    log_dir: &Path,
    filename: &str,
    filter: Option<&str>,
    limit: usize,
    offset: usize,
) -> Result<(Vec<TraceRecord>, usize), LogError> {
    let records = read_records(&resolve_log_file(log_dir, filename)?, filename)?;
    let matching: Vec<_> = records
        .into_iter()
        .filter(|record| filter.is_none_or(|filter| matches_filter(record, filter)))
        .collect();
    let total = matching.len();
    Ok((matching.into_iter().skip(offset).take(limit).collect(), total))
}

fn run_query(
    records: &[TraceRecord],
    query: &str,
    limit: usize,
) -> Result<(Vec<TraceRecord>, usize), LogError> {
    let values: Vec<_> = records.iter().filter_map(|record| serde_json::to_value(record).ok()).collect();
    let matching = crate::jq::filter_values(values.iter(), query).map_err(|err| LogError::QueryError(err.to_string()))?;
    let total = matching.len();
    let found = matching
        .into_iter()
        .take(limit)
        .filter_map(|value| serde_json::from_value(value).ok())
        .collect();
    Ok((found, total))
}

/// The records of a trace file a jq query selects, and how many it selects.
pub fn query_log(
    log_dir: &Path,
    filename: &str,
    query: &str,
    limit: usize,
) -> Result<(Vec<TraceRecord>, usize), LogError> {
    let records = read_records(&resolve_log_file(log_dir, filename)?, filename)?;
    run_query(&records, query, limit)
}

/// The same query over every trace file of the graph (files that cannot
/// be read are skipped); and the number of files with matches.
pub fn search_logs(
    log_dir: &Path,
    query: &str,
    limit_per_file: usize,
) -> Result<(Vec<LogFileSearchResult>, usize), LogError> {
    let mut results = Vec::new();
    for entry in trace_files(log_dir)? {
        let filename = entry.file_name().to_string_lossy().to_string();
        let Ok(records) = read_records(&entry.path(), &filename) else { continue };
        let (entries, matches) = run_query(&records, query, limit_per_file)?;
        if matches > 0 {
            results.push(LogFileSearchResult { filename, matches, entries });
        }
    }
    let files = results.len();
    Ok((results, files))
}
