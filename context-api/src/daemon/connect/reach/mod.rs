//! Reaching, starting and checking the store daemon.

mod probe;
mod report;
mod start;

use std::{
    io,
    path::PathBuf,
    time::{
        Duration,
        Instant,
    },
};

use context_telemetry::fields;

use self::{
    probe::probe,
    report::{
        incompatible,
        stopped,
        unavailable,
    },
    start::{
        busy,
        replace,
        start,
    },
};
use super::{
    ConnectOptions,
    Connection,
    DaemonMode,
    Lifetime,
    Route,
    lock::any_locked,
};
use crate::{
    ApiError,
    ErrorResponse,
    Event,
    EventSink,
    PROTOCOL_VERSION,
    WaitReason,
    client::{
        Health,
        RemoteBackend,
        unix,
    },
    control::DaemonInfo,
    daemon::{
        DaemonPaths,
        daemon_candidates,
        daemon_candidates_with,
    },
};

const POLL: Duration = Duration::from_millis(50);

/// How long one health check may take.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

/// Lines of `.daemon.log` in errors.
const LOG_TAIL: usize = 8;

/// The daemon of the store, or what to do without one.
enum Probe {
    Absent,
    Running(PathBuf, Health),
    /// The lock was held, then became free before the socket answered:
    /// a daemon existed and stopped: an error unless mode `start` starts
    /// a new one.
    Stopped(Option<String>),
}

/// Reports a wait for the daemon (starting, or not answering yet) as
/// `wait` events at most once per second, ended by `wait_end`.
struct StartWait {
    sink: Option<EventSink>,
    deadline: Instant,
    since: u64,
    last: Option<Instant>,
}

impl StartWait {
    fn new(
        sink: Option<EventSink>,
        deadline: Instant,
    ) -> Self {
        Self {
            sink,
            deadline,
            since: crate::util::time::unix_ms(),
            last: None,
        }
    }

    fn tick(&mut self) {
        let Some(sink) = &self.sink else {
            return;
        };
        let now = Instant::now();
        if self.last.is_some_and(|last| now.duration_since(last) < Duration::from_secs(1)) {
            return;
        }
        self.last = Some(now);
        sink(&Event::Wait {
            request_id: None,
            graph: String::new(),
            reason: WaitReason::DaemonStart,
            holder: None,
            position: 0,
            eta_ms: Some(self.deadline.saturating_duration_since(now).as_millis() as u64),
            since: self.since,
        });
    }

    fn end(&self) {
        if let (Some(sink), Some(_)) = (&self.sink, self.last) {
            sink(&Event::WaitEnd {
                request_id: None,
                graph: String::new(),
            });
        }
    }
}

impl Drop for StartWait {
    fn drop(&mut self) {
        self.end();
    }
}

fn uid(options: &ConnectOptions) -> u32 {
    options.expect_uid.unwrap_or_else(unix::current_uid)
}

/// Both places of the store's daemon files, the primary first.
fn candidates(options: &ConnectOptions) -> Result<Vec<DaemonPaths>, ApiError> {
    match &options.socket_dirs {
        Some((runtime, tmp)) => daemon_candidates_with(&options.store, runtime.as_deref(), tmp),
        None => daemon_candidates(&options.store),
    }
}

/// Whether a daemon's lock is held in either place.
fn running(options: &ConnectOptions) -> io::Result<bool> {
    any_locked(candidates(options))
}

pub(super) fn route(options: ConnectOptions) -> Result<Connection, ErrorResponse> {
    let deadline = Instant::now() + options.start_timeout;
    let mut wait = StartWait::new(options.events.clone(), deadline);
    match probe(&options, deadline, &mut wait)? {
        Probe::Running(socket, health) => {
            tracing::debug!(
                { fields::SOCKET } = %socket.display(),
                { fields::PID } = health.daemon().pid,
                "a daemon runs; attaching"
            );
            drop(wait);
            attach(options, socket, health, false)
        },
        Probe::Stopped(last) if options.daemon != DaemonMode::Start => {
            tracing::warn!({ fields::ERROR } = last.as_deref().unwrap_or("-"), "the daemon stopped while connecting");
            Err(stopped(&options, last))
        },
        Probe::Absent | Probe::Stopped(_) => match options.daemon {
            DaemonMode::Connect => {
                tracing::debug!("no daemon runs for this store, and the mode is `connect`");
                Err(unavailable(
                    &options,
                    "no daemon runs for this store",
                    vec![format!(
                        "to start one: {} daemon start, or use --daemon start",
                        options.program
                    )],
                    false,
                ))
            },
            DaemonMode::Start => {
                tracing::debug!("no daemon runs for this store; starting one");
                let (socket, health) = start(&options, deadline, &mut wait)?;
                drop(wait);
                attach(options, socket, health, false)
            },
        },
    }
}

/// Notes on a daemon of this protocol: another version, or a binary
/// replaced since it started.
pub(super) fn attach_notes(
    options: &ConnectOptions,
    daemon: &DaemonInfo,
) -> Vec<String> {
    let mut notes = Vec::new();
    if daemon.protocol != PROTOCOL_VERSION {
        return notes;
    }
    if daemon.version != env!("CARGO_PKG_VERSION") {
        notes.push(format!(
            "the daemon (pid {}) runs version {}; this client is version {}",
            daemon.pid,
            daemon.version,
            env!("CARGO_PKG_VERSION"),
        ));
    }
    if daemon.binary_replaced {
        notes.push(format!(
            "the daemon (pid {}) runs a binary that was replaced since it started; restart it with `{} daemon stop`",
            daemon.pid, options.program
        ));
    }
    notes
}

fn attach(
    options: ConnectOptions,
    socket: PathBuf,
    health: Health,
    replaced: bool,
) -> Result<Connection, ErrorResponse> {
    let daemon = health.daemon();
    let remote = RemoteBackend::unix_as(&socket, uid(&options))
        .with_wait(options.wait)
        .with_peer(daemon.clone());
    let mut notes = Vec::new();
    if daemon.protocol != PROTOCOL_VERSION && options.accept_other_protocol {
        notes.push(format!(
            "the daemon (pid {}) speaks protocol {}, this client {PROTOCOL_VERSION}; only its controls are used",
            daemon.pid, daemon.protocol
        ));
    } else if daemon.protocol != PROTOCOL_VERSION {
        let busy = busy(&remote);
        if options.daemon == DaemonMode::Start && !replaced && busy.is_none() {
            tracing::info!(
                { fields::PID } = daemon.pid,
                { fields::VERSION } = %daemon.version,
                "replacing an idle daemon of another protocol"
            );
            replace(&options, &remote, &daemon)?;
            let deadline = Instant::now() + options.start_timeout;
            let mut wait = StartWait::new(options.events.clone(), deadline);
            let (socket, health) = start(&options, deadline, &mut wait)?;
            drop(wait);
            return attach(options, socket, health, true);
        }
        return Err(incompatible(&options, &daemon, busy));
    }
    notes.extend(attach_notes(&options, &daemon));
    if options.lifetime == Lifetime::LongLived && daemon.protocol == PROTOCOL_VERSION {
        remote.register(&options.tenant_name, options.tenant_kind)?;
    }
    Ok(Connection::new(
        Route::Daemon { socket, daemon },
        remote,
        options,
        notes,
    ))
}
