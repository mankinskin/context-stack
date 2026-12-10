//! Starting a daemon, and replacing one of another protocol.

use std::{
    fs::{
        File,
        OpenOptions,
    },
    io,
    os::unix::{
        fs::{
            OpenOptionsExt,
            PermissionsExt,
        },
        process::CommandExt,
    },
    path::{
        Path,
        PathBuf,
    },
    process::{
        Child,
        Stdio,
    },
    time::Instant,
};

use context_telemetry::fields;
use fs2::FileExt;

use super::{
    POLL,
    Probe,
    StartWait,
    candidates,
    probe::{
        answer,
        probe,
    },
    report::{
        incompatible,
        unavailable,
    },
    running,
};
use crate::{
    Control,
    ControlReply,
    ErrorResponse,
    client::{
        Health,
        RemoteBackend,
    },
    connect::{
        ConnectOptions,
        HOST_BINARY,
        SPAWN_ENV,
        response,
    },
    control::DaemonInfo,
    display::duration_text,
    daemon::{
        DaemonPaths,
        EXIT_ALREADY_RUNNING,
        create_store,
    },
};

/// The binary that runs `daemon run`: [`ConnectOptions::host`] if set,
/// else `context-http` next to the caller, else on `PATH`.
fn host(options: &ConnectOptions) -> Result<PathBuf, ErrorResponse> {
    if let Some(host) = &options.host {
        return Ok(host.clone());
    }
    let exe = std::env::current_exe().ok();
    let executable = |path: &Path| {
        std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    if let Some(dir) = exe.as_deref().and_then(Path::parent) {
        let candidate = dir.join(HOST_BINARY);
        if executable(&candidate) {
            return Ok(candidate);
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(HOST_BINARY);
            if executable(&candidate) {
                // Absolute: the daemon runs in the store directory.
                return Ok(candidate.canonicalize().unwrap_or(candidate));
            }
        }
    }
    Err(unavailable(
        options,
        format!("no daemon host found: no {HOST_BINARY} next to {} or on PATH", options.program),
        vec![format!(
            "install {HOST_BINARY} (cargo install --path tools/http/context-http) next to {} or on PATH",
            exe.as_deref().map_or_else(|| options.program.clone(), |exe| exe.display().to_string())
        )],
        false,
    ))
}

/// `<host> daemon run --store <store>`: a new session, stdin and stdout
/// on `/dev/null`, stderr appended to the daemon log, working directory
/// the store, and only [`SPAWN_ENV`] in its environment.
fn spawn(
    host: &Path,
    store: &Path,
    paths: &DaemonPaths,
    options: &ConnectOptions,
) -> io::Result<Child> {
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&paths.log)?;
    let mut command = std::process::Command::new(host);
    command
        .args(["daemon", "run", "--store"])
        .arg(store)
        .args(&options.daemon_args)
        .env_clear()
        .current_dir(store)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log));
    forward_env(&mut command, |key| std::env::var_os(key));
    // SAFETY: setsid is async-signal-safe and touches no memory of the
    // parent.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()
}

/// Take the start lock (other clients may start the daemon meanwhile).
fn start_lock(
    options: &ConnectOptions,
    path: &Path,
    deadline: Instant,
    wait: &mut StartWait,
) -> Result<File, ErrorResponse> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(|err| unavailable(options, format!("cannot open {}: {err}", path.display()), Vec::new(), false))?;
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(file),
            Err(err) if err.kind() == fs2::lock_contended_error().kind() => {},
            Err(err) =>
                return Err(unavailable(options, format!("cannot lock {}: {err}", path.display()), Vec::new(), false)),
        }
        if Instant::now() >= deadline {
            return Err(unavailable(
                options,
                format!("another client is starting the daemon and did not finish within {}", duration_text(options.start_timeout)),
                Vec::new(),
                true,
            ));
        }
        wait.tick();
        std::thread::sleep(POLL);
    }
}

/// Start the daemon (unless another client did) and wait until it
/// answers.
pub(super) fn start(
    options: &ConnectOptions,
    deadline: Instant,
    wait: &mut StartWait,
) -> Result<(PathBuf, Health), ErrorResponse> {
    create_store(&options.store)
        .map_err(|err| unavailable(options, format!("cannot create the store: {err}"), Vec::new(), false))?;
    let store = options
        .store
        .canonicalize()
        .map_err(|err| unavailable(options, format!("cannot resolve the store: {err}"), Vec::new(), false))?;
    let paths = candidates(options).map_err(response)?.swap_remove(0);
    paths
        .prepare()
        .map_err(|err| unavailable(options, format!("cannot use the daemon directory: {err}"), Vec::new(), false))?;
    let _start_lock = start_lock(options, &paths.start_lock, deadline, wait)?;
    if let Probe::Running(socket, health) = probe(options, deadline, wait)? {
        return Ok((socket, health));
    }
    let socket = paths.socket.clone();
    let host = host(options)?;
    let started = format!("`{} daemon run`", host.display());
    // A daemon exits at once when its lock is taken; the lock is only
    // probed for an instant, so one retry covers that race. Any other
    // failure is a configuration error that a second start repeats.
    for attempt in 0..2u64 {
        if attempt > 0 {
            tracing::info!({ fields::ATTEMPT } = attempt, "the daemon found its lock taken; starting it again");
        }
        let mut child = spawn(&host, &store, &paths, options).map_err(|err| {
            unavailable(options, format!("cannot start {started}: {err}"), Vec::new(), false)
        })?;
        let pid = child.id();
        tracing::debug!(
            { fields::ATTEMPT } = attempt,
            { fields::PID } = pid,
            { fields::PATH } = %host.display(),
            "daemon spawned"
        );
        let mut last = None;
        let exited = loop {
            if let Ok(Some(status)) = child.try_wait() {
                break status;
            }
            if let Some(health) = answer(options, &socket, &mut last)? {
                // Reap the daemon when it exits while this client lives.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok((socket, health));
            }
            if Instant::now() >= deadline {
                tracing::warn!(
                    { fields::ATTEMPT } = attempt,
                    { fields::PID } = pid,
                    "no answer from the daemon before the deadline"
                );
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Err(unavailable(
                    options,
                    format!("no answer from the daemon within {}", duration_text(options.start_timeout)),
                    last.into_iter()
                        .chain([format!("started {started} (pid {pid})")])
                        .collect(),
                    true,
                ));
            }
            wait.tick();
            std::thread::sleep(POLL);
        };
        if let Probe::Running(socket, health) = probe(options, deadline, wait)? {
            return Ok((socket, health));
        }
        if attempt == 1 || exited.code() != Some(EXIT_ALREADY_RUNNING) || Instant::now() >= deadline {
            tracing::warn!(
                { fields::ATTEMPT } = attempt,
                { fields::PID } = pid,
                { fields::ERROR } = %exited,
                "the daemon could not start"
            );
            return Err(unavailable(
                options,
                format!("the daemon could not start: {started} (pid {pid}) exited ({exited})"),
                Vec::new(),
                true,
            ));
        }
    }
    unreachable!("the loop returns")
}

/// Why a daemon is busy, `None` when it is idle (no loaded graphs, no
/// running or queued requests).
pub(super) fn busy(remote: &RemoteBackend) -> Option<String> {
    match remote.control(Control::Status {}) {
        Ok(ControlReply::Status { status }) => {
            let loaded: Vec<&str> =
                status.graphs.iter().filter(|graph| graph.loaded).map(|graph| graph.graph.as_str()).collect();
            let active = status
                .graphs
                .iter()
                .filter(|graph| graph.running.is_some() || !graph.queue.is_empty())
                .count();
            (!loaded.is_empty() || active > 0).then(|| {
                format!(
                    "the daemon is busy: {} tenants, loaded graphs: {}, {active} graphs with running requests",
                    status.tenants.len(),
                    if loaded.is_empty() { "none".into() } else { loaded.join(", ") }
                )
            })
        },
        Ok(_) | Err(_) => Some("the daemon's status could not be read".into()),
    }
}

/// Stop an idle daemon of another protocol and wait until it is gone.
pub(super) fn replace(
    options: &ConnectOptions,
    remote: &RemoteBackend,
    daemon: &DaemonInfo,
) -> Result<(), ErrorResponse> {
    if let Err(err) = remote.control(Control::Shutdown { force: false }) {
        let mut error = incompatible(options, daemon, Some(format!("it refused to stop: {}", err.message)));
        error.hints.retain(|hint| !hint.starts_with("to wait"));
        return Err(error);
    }
    let deadline = Instant::now() + options.start_timeout;
    while running(options).unwrap_or(false) {
        if Instant::now() >= deadline {
            return Err(unavailable(
                options,
                format!("the daemon of protocol {} did not exit within {}", daemon.protocol, duration_text(options.start_timeout)),
                Vec::new(),
                true,
            ));
        }
        std::thread::sleep(POLL);
    }
    Ok(())
}

/// Gives `command` the [`SPAWN_ENV`] variables that `lookup` finds.
fn forward_env(
    command: &mut std::process::Command,
    lookup: impl Fn(&str) -> Option<std::ffi::OsString>,
) {
    for key in SPAWN_ENV {
        if let Some(value) = lookup(key) {
            command.env(key, value);
        }
    }
}

#[cfg(test)]
mod env_tests {
    use super::*;

    #[test]
    fn a_spawned_daemon_gets_the_telemetry_variables_only() {
        let mut command = std::process::Command::new("true");
        command.env_clear();
        forward_env(&mut command, |key| match key {
            "CONTEXT_LOG" | "CONTEXT_TRACE" | "CONTEXT_CAPTURE" | "CONTEXT_PROFILE" | "CONTEXT_TELEMETRY" | "PATH" =>
                Some(format!("{key}-value").into()),
            _ => Some("other".into()),
        });
        let env: std::collections::HashMap<_, _> = command
            .get_envs()
            .map(|(key, value)| (key.to_string_lossy().into_owned(), value.unwrap().to_string_lossy().into_owned()))
            .collect();
        assert_eq!(env["CONTEXT_LOG"], "CONTEXT_LOG-value");
        assert_eq!(env["CONTEXT_TELEMETRY"], "CONTEXT_TELEMETRY-value");
        assert_eq!(env.len(), SPAWN_ENV.len());
        assert!(!env.contains_key("CONTEXT_TOKEN"));
    }
}
