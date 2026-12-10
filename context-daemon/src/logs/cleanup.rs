use std::{
    fs,
    path::Path,
    time::{
        Duration,
        SystemTime,
    },
};

use context_api::{
    error::LogError,
    types::logs::LogDeleteResult,
};

use super::{
    resolve_log_file,
    trace_files,
};

/// Delete one trace file.
pub fn delete_log(
    log_dir: &Path,
    filename: &str,
) -> Result<LogDeleteResult, LogError> {
    let path = resolve_log_file(log_dir, filename)?;
    let freed_bytes = fs::metadata(&path)?.len();
    fs::remove_file(&path)?;
    Ok(LogDeleteResult { deleted_count: 1, freed_bytes })
}

/// Delete the trace files of a graph, or only those not modified for
/// `older_than_days`. Other files in the directory stay.
pub fn delete_logs(
    log_dir: &Path,
    older_than_days: Option<u32>,
) -> Result<LogDeleteResult, LogError> {
    let cutoff = older_than_days.map(|days| SystemTime::now() - Duration::from_secs(u64::from(days) * 86_400));
    let mut result = LogDeleteResult { deleted_count: 0, freed_bytes: 0 };
    for entry in trace_files(log_dir)? {
        let Ok(metadata) = entry.metadata() else { continue };
        let old = cutoff.is_none_or(|cutoff| metadata.modified().is_ok_and(|modified| modified < cutoff));
        if old && fs::remove_file(entry.path()).is_ok() {
            result.deleted_count += 1;
            result.freed_bytes += metadata.len();
        }
    }
    Ok(result)
}
