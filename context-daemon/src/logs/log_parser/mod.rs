//! The reader of trace/v1 files (08_TRACES.md §2): one JSON object per line.

use std::{
    fs::File,
    io::{
        BufRead,
        BufReader,
    },
    path::Path,
};

use context_api::{
    error::LogError,
    types::logs::TraceRecord,
};

/// Parse one line.
pub fn parse_line(line: &str) -> Result<TraceRecord, serde_json::Error> {
    serde_json::from_str(line)
}

fn parse_bytes(line: &[u8]) -> Result<TraceRecord, serde_json::Error> {
    serde_json::from_slice(line)
}

/// Every record of the file `path`, in order. A last line that does not
/// parse, in UTF-8 or JSON (a write cut short, even inside a character), is dropped; any other bad line is
/// an error naming it.
pub fn read_records(
    path: &Path,
    filename: &str,
) -> Result<Vec<TraceRecord>, LogError> {
    let mut lines = BufReader::new(File::open(path)?).split(b'\n').enumerate().peekable();
    let mut records = Vec::new();
    while let Some((index, line)) = lines.next() {
        let line = line?;
        if line.trim_ascii().is_empty() {
            continue;
        }
        match parse_bytes(&line) {
            Ok(record) => records.push(record),
            Err(_) if lines.peek().is_none() => {},
            Err(err) =>
                return Err(LogError::InvalidTrace {
                    filename: filename.to_string(),
                    line: index + 1,
                    reason: err.to_string(),
                }),
        }
    }
    Ok(records)
}

#[cfg(test)]
mod tests;
