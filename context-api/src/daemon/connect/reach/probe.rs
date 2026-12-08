//! Finding a running daemon and checking that it answers.

use std::{
    io,
    path::Path,
    time::Instant,
};

use super::{
    HEALTH_TIMEOUT,
    POLL,
    Probe,
    StartWait,
    candidates,
    report::{
        lock_text,
        unavailable,
    },
    running,
    uid,
};
use crate::{
    ErrorResponse,
    client::{
        Health,
        RemoteBackend,
        unix,
    },
    connect::{
        ConnectOptions,
        response,
    },
    daemon::sockets,
    display::duration_text,
};

/// Whether the daemon answers on `socket`: `Ok(None)` if it does not
/// (yet), an error if the socket is not safe to use (another owner or
/// peer uid: nothing is sent then).
pub(super) fn answer(
    options: &ConnectOptions,
    socket: &Path,
    last: &mut Option<String>,
) -> Result<Option<Health>, ErrorResponse> {
    if std::fs::symlink_metadata(socket).is_err() {
        *last = Some(format!("socket {}: missing", socket.display()));
        return Ok(None);
    }
    match unix::connect_checked(socket, uid(options)) {
        Ok(_) => {},
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied =>
            return Err(unavailable(options, err.to_string(), Vec::new(), false)),
        Err(err) => {
            *last = Some(format!("socket {}: {err}", socket.display()));
            return Ok(None);
        },
    }
    match RemoteBackend::unix_as(socket, uid(options)).health_within(HEALTH_TIMEOUT) {
        Ok(health) => Ok(Some(health)),
        Err(err) => {
            *last = Some(err.message);
            Ok(None)
        },
    }
}

/// Find a running daemon; wait (up to `deadline`) while its lock is held
/// but its socket does not answer. The lock is checked first: the
/// socket path is derived (and may fail) only for a held lock.
pub(super) fn probe(
    options: &ConnectOptions,
    deadline: Instant,
    wait: &mut StartWait,
) -> Result<Probe, ErrorResponse> {
    let running = |options: &ConnectOptions| {
        running(options).map_err(|err| {
            unavailable(options, format!("cannot check {}: {err}", lock_text(options)), Vec::new(), false)
        })
    };
    // Lock free: no daemon, and a socket left there is stale.
    if !running(options)? {
        return Ok(Probe::Absent);
    }
    let sockets = sockets(candidates(options).map_err(response)?);
    let mut last = None;
    loop {
        // The lock was held: if it is free now, that daemon stopped.
        if !running(options)? {
            return Ok(Probe::Stopped(last));
        }
        // A daemon started before a `chmod` of the store sits at the
        // other candidate.
        for socket in &sockets {
            if let Some(health) = answer(options, socket, &mut last)? {
                return Ok(Probe::Running(socket.clone(), health));
            }
        }
        if Instant::now() >= deadline {
            return Err(unavailable(
                options,
                format!(
                    "the daemon holds {} but does not answer within {}",
                    lock_text(options),
                    duration_text(options.start_timeout)
                ),
                last.into_iter().collect(),
                true,
            ));
        }
        wait.tick();
        std::thread::sleep(POLL);
    }
}
