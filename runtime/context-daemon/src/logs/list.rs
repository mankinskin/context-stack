use std::{
    collections::BTreeSet,
    fs::File,
    io::{
        BufRead,
        BufReader,
        Read,
        Seek,
        SeekFrom,
    },
    path::Path,
};

use context_api::{
    error::LogError,
    types::logs::{
        LogFileInfo,
        TraceRecord,
    },
};

use super::{
    log_parser::{
        parse_line,
        read_records,
    },
    trace_files,
};

/// How much of the end of a file is searched for the footer.
const TAIL: u64 = 4096;

/// The groups of signals (`context::<group>`) among `records`.
fn groups_of<'a>(records: impl IntoIterator<Item = &'a TraceRecord>) -> Vec<String> {
    let found: BTreeSet<_> = records
        .into_iter()
        .filter_map(|record| match record {
            TraceRecord::Event { target, .. } => target.strip_prefix("context::")?.split("::").next(),
            _ => None,
        })
        .filter(|group| matches!(*group, "read" | "search" | "insert" | "graph"))
        .collect();
    found.into_iter().map(str::to_owned).collect()
}

fn first_line(path: &Path) -> Option<TraceRecord> {
    let mut line = String::new();
    BufReader::new(File::open(path).ok()?).read_line(&mut line).ok()?;
    parse_line(&line).ok()
}

fn footer(path: &Path) -> Option<TraceRecord> {
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::End(-(TAIL.min(file.metadata().ok()?.len()) as i64))).ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    let record = parse_line(String::from_utf8_lossy(&tail).lines().last()?).ok()?;
    matches!(record, TraceRecord::Footer { .. }).then_some(record)
}

fn info_of(
    path: &Path,
    filename: String,
    size: u64,
    modified: String,
) -> LogFileInfo {
    let mut info = LogFileInfo {
        command: filename.trim_end_matches(".jsonl").rsplit('-').next().unwrap_or_default().to_owned(),
        filename,
        size,
        modified,
        tenant: None,
        started: None,
        ms: None,
        outcome: None,
        records: 0,
        groups: Vec::new(),
    };
    if let Some(TraceRecord::Header { command, tenant, started, .. }) = first_line(path) {
        info.command = command;
        info.tenant = tenant;
        info.started = Some(started);
    }
    match footer(path) {
        Some(TraceRecord::Footer { outcome, ms, records, groups, .. }) => {
            info.outcome = Some(outcome);
            info.ms = Some(ms);
            info.records = records;
            info.groups = groups;
        },
        // A trace without a footer (a running request, a crash): count it.
        _ => {
            let records = read_records(path, &info.filename).unwrap_or_default();
            info.records = records.len() as u64;
            info.groups = groups_of(&records);
        },
    }
    info
}

/// The stored request traces of a graph, newest first, from their header
/// and footer.
pub fn list_logs(
    log_dir: &Path,
    pattern: Option<&str>,
    limit: usize,
) -> Result<Vec<LogFileInfo>, LogError> {
    let mut logs = Vec::new();
    for entry in trace_files(log_dir)? {
        let filename = entry.file_name().to_string_lossy().to_string();
        if pattern.is_some_and(|pattern| !filename.contains(pattern)) {
            continue;
        }
        let metadata = entry.metadata()?;
        let modified = metadata
            .modified()
            .ok()
            .map(|time| chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339())
            .unwrap_or_default();
        logs.push(info_of(&entry.path(), filename, metadata.len(), modified));
        if logs.len() >= limit {
            break;
        }
    }
    Ok(logs)
}

