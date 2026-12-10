//! The log commands: the read API of stored request traces
//! (`<graph>.ctx.logs/*.jsonl`, trace/v1; see 08_TRACES.md §4).

mod analyze;
mod cleanup;
pub mod jq;
mod list;
pub mod log_parser;
mod query;
#[cfg(test)]
mod tests;

use std::{
    fs,
    path::{
        Component,
        Path,
        PathBuf,
    },
};

use context_api::error::LogError;

pub use self::{
    analyze::analyze_log,
    cleanup::{
        delete_log,
        delete_logs,
    },
    list::list_logs,
    query::{
        get_log,
        query_log,
        search_logs,
    },
};

/// The extension of trace files.
pub(crate) const EXTENSION: &str = "jsonl";

/// Check that `filename` is a single plain `*.jsonl` path component.
fn validate_filename(filename: &str) -> Result<(), LogError> {
    let invalid = |reason: &str| LogError::InvalidFilename {
        filename: filename.to_string(),
        reason: reason.to_string(),
    };
    if filename.is_empty() {
        return Err(invalid("it is empty"));
    }
    if filename.contains(['/', '\\', '\0']) {
        return Err(invalid("it must be a file name, not a path"));
    }
    let mut components = Path::new(filename).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => {},
        _ => return Err(invalid("it must be a plain file name")),
    }
    if !filename.ends_with(".jsonl") || filename == ".jsonl" {
        return Err(invalid("it must end in '.jsonl'"));
    }
    Ok(())
}

/// The path of the trace file `filename` in `log_dir`, for reading or
/// deleting. Every log command that names a file goes through here: the
/// name is validated, and the resolved path must stay inside the log
/// directory (symlinks included).
pub(crate) fn resolve_log_file(
    log_dir: &Path,
    filename: &str,
) -> Result<PathBuf, LogError> {
    validate_filename(filename)?;
    let not_found = || LogError::FileNotFound {
        filename: filename.to_string(),
    };
    let canonical_dir = fs::canonicalize(log_dir).map_err(|_| not_found())?;
    let path = fs::canonicalize(log_dir.join(filename)).map_err(|_| not_found())?;
    if !path.starts_with(&canonical_dir) {
        return Err(LogError::InvalidFilename {
            filename: filename.to_string(),
            reason: "it resolves outside the log directory".to_string(),
        });
    }
    Ok(path)
}

/// The `*.jsonl` files of `dir`, newest first (by name, which starts with
/// the start time); none if the directory does not exist.
pub(crate) fn trace_files(dir: &Path) -> Result<Vec<fs::DirEntry>, LogError> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut files: Vec<_> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == EXTENSION))
        .collect();
    files.sort_by_key(|entry| std::cmp::Reverse(entry.file_name()));
    Ok(files)
}
