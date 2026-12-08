//! Errors and messages about an unavailable or incompatible daemon.

use std::{
    fs::File,
    io::{
        self,
        BufRead,
    },
};

use super::{
    LOG_TAIL,
    candidates,
};
use crate::{
    ApiError,
    ErrorResponse,
    PROTOCOL_VERSION,
    connect::{
        ConnectOptions,
        HOST_BINARY,
        response,
    },
    control::DaemonInfo,
    daemon::{
        LOCK_FILE,
        LOG_FILE,
        newest_log,
    },
};

/// The daemon lock of the store, for messages.
pub(super) fn lock_text(options: &ConnectOptions) -> String {
    match candidates(options) {
        Ok(paths) => paths[0].lock.display().to_string(),
        Err(_) => options.store.join(LOCK_FILE).display().to_string(),
    }
}

fn store_text(options: &ConnectOptions) -> String {
    options
        .store
        .canonicalize()
        .unwrap_or_else(|_| options.store.clone())
        .display()
        .to_string()
}

/// The daemon log (in either place, the one that was written last; else
/// where a new daemon writes it), for messages.
pub(super) fn log_text(options: &ConnectOptions) -> String {
    let paths = candidates(options).ok();
    let path = paths
        .clone()
        .and_then(newest_log)
        .or_else(|| paths.and_then(|paths| paths.into_iter().next()).map(|paths| paths.log))
        .unwrap_or_else(|| options.store.join(LOG_FILE));
    path.display().to_string()
}

/// The last lines of the daemon log (in either place, the one that was
/// written last), indented, if there are any.
fn log_tail(options: &ConnectOptions) -> Option<String> {
    let path = newest_log(candidates(options).ok()?)?;
    let file = File::open(&path).ok()?;
    let lines: Vec<String> = io::BufReader::new(file).lines().map_while(Result::ok).collect();
    let tail = &lines[lines.len().saturating_sub(LOG_TAIL)..];
    (!tail.is_empty()).then(|| {
        let mut text = format!("last lines of {}:", path.display());
        for line in tail {
            text.push_str("\n    ");
            text.push_str(line);
        }
        text
    })
}

/// `DaemonUnavailable` with `details`, the log tail (if `log`) and the
/// instructions.
pub(super) fn unavailable(
    options: &ConnectOptions,
    reason: impl Into<String>,
    details: Vec<String>,
    log: bool,
) -> ErrorResponse {
    let store = store_text(options);
    let program = &options.program;
    let mut hints = details;
    match log.then(|| log_tail(options)).flatten() {
        Some(tail) => hints.push(tail),
        None => hints.push(format!("the daemon log: {}", log_text(options))),
    }
    hints.push(format!(
        "to troubleshoot: {HOST_BINARY} daemon run --store {store} --foreground; {program} daemon status"
    ));
    response(ApiError::DaemonUnavailable {
        store,
        reason: reason.into(),
        hints,
    })
}

/// `DaemonUnavailable`: a daemon held the lock and stopped while this
/// client connected (§5.7: a connection error, not a fallback).
pub(super) fn stopped(
    options: &ConnectOptions,
    last: Option<String>,
) -> ErrorResponse {
    unavailable(
        options,
        format!(
            "the daemon held {} and stopped before it answered",
            lock_text(options)
        ),
        last.into_iter()
            .chain([format!("to start it again: {} daemon start, or use --daemon start", options.program)])
            .collect(),
        true,
    )
}

pub(super) fn incompatible(
    options: &ConnectOptions,
    daemon: &DaemonInfo,
    busy: Option<String>,
) -> ErrorResponse {
    let program = &options.program;
    let mut hints: Vec<String> = busy.into_iter().collect();
    hints.extend([
        format!(
            "to wait: rerun when `{program} daemon status` shows it idle (with --daemon start it is then replaced automatically)"
        ),
        format!("to replace it now: {program} daemon stop --force   (drops the other tenants' leases)"),
        format!("the daemon log: {}", log_text(options)),
    ]);
    response(ApiError::DaemonIncompatible {
        daemon: format!("{} (protocol {}, pid {})", daemon.version, daemon.protocol, daemon.pid),
        client: format!("{} (protocol {PROTOCOL_VERSION})", env!("CARGO_PKG_VERSION")),
        hints,
    })
}
