use std::{
    collections::HashMap,
    path::Path,
};

use context_api::{
    error::LogError,
    types::logs::{
        LogAnalysis,
        SpanNode,
        TraceRecord,
    },
};

use super::{
    log_parser::read_records,
    resolve_log_file,
};

/// Span tree with times, event counts by name, and errors of a trace file.
pub fn analyze_log(
    log_dir: &Path,
    filename: &str,
) -> Result<LogAnalysis, LogError> {
    let records = read_records(&resolve_log_file(log_dir, filename)?, filename)?;
    let mut by_level: HashMap<String, usize> = HashMap::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    let mut spans: Vec<SpanNode> = Vec::new();
    let mut index: HashMap<u64, usize> = HashMap::new();
    let mut errors = Vec::new();
    for record in &records {
        match record {
            TraceRecord::SpanNew { span, parent, name, target, level, .. } => {
                *by_level.entry(level.clone()).or_default() += 1;
                let depth = parent.and_then(|parent| index.get(&parent)).map_or(0, |at| spans[*at].depth + 1);
                index.insert(*span, spans.len());
                spans.push(SpanNode {
                    span: *span,
                    parent: *parent,
                    depth,
                    name: name.clone(),
                    target: target.clone(),
                    busy_ns: None,
                    idle_ns: None,
                });
            },
            TraceRecord::Event { name, level, .. } => {
                *by_level.entry(level.clone()).or_default() += 1;
                *by_name.entry(name.clone()).or_default() += 1;
                if level == "ERROR" {
                    errors.push(record.clone());
                }
            },
            TraceRecord::SpanClose { span, busy_ns, idle_ns, .. } =>
                if let Some(node) = index.get(span).map(|at| &mut spans[*at]) {
                    node.busy_ns = Some(*busy_ns);
                    node.idle_ns = Some(*idle_ns);
                },
            _ => {},
        }
    }
    Ok(LogAnalysis {
        records: records.len(),
        by_level,
        by_name,
        spans,
        errors,
    })
}
