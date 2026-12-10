//! The daemon log, the lock and the private socket of the store.

use context_telemetry::fields;
use std::{
    fs::{
        File,
        OpenOptions,
    },
    io,
    os::unix::fs::{
        FileTypeExt,
        OpenOptionsExt,
        PermissionsExt,
    },
    path::Path,
    time::Duration,
};

use context_api::{
    daemon::{
        check_private_dir,
        BinaryIdentity,
        create_store,
        daemon_candidates,
        daemon_candidates_with,
        DaemonPaths,
    },
    util::unix::current_uid,
    ErrorResponse,
};
use fs2::FileExt;
use tokio::net::{
    unix::SocketAddr as UnixAddr,
    UnixListener,
    UnixStream,
};

use super::{
    Daemon,
    DaemonConfig,
};
use crate::{
    state::{
        AppState,
        DaemonSetup,
    },
    Error,
};

/// Where the daemon of `store` logs and traces (see [`open_log`]): creates
/// the store and, when the files are outside it, their private directory.
pub fn daemon_locations(store: &Path) -> io::Result<context_telemetry::Locations> {
    create_store(store)?;
    let paths = daemon_candidates(store)
        .map_err(|err| io::Error::other(err.to_string()))?
        .swap_remove(0);
    paths.prepare()?;
    Ok(paths.locations())
}

/// Open the daemon log of `store` (see [`daemon_candidates_with`]) for
/// appending (mode 0600), creating the store and, when the log is outside
/// it, its private directory if needed.
pub fn open_log(store: &Path) -> io::Result<File> {
    create_store(store)?;
    open_paths_log(daemon_candidates(store))
}

/// [`open_log`] with an explicit `runtime` directory and base `tmp` of the
/// fallback directory.
pub fn open_log_with(
    store: &Path,
    runtime: Option<&Path>,
    tmp: &Path,
) -> io::Result<File> {
    create_store(store)?;
    open_paths_log(daemon_candidates_with(store, runtime, tmp))
}

fn open_paths_log(candidates: Result<Vec<DaemonPaths>, context_api::ApiError>) -> io::Result<File> {
    let paths = candidates
        .map_err(|err| io::Error::other(err.to_string()))?
        .swap_remove(0);
    paths.prepare()?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&paths.log)
}

/// Whether a daemon of `store` runs now (holds a lock of one of its places).
/// A snapshot: `serve` uses it to decide whether it attaches.
pub fn daemon_running(store: &Path) -> bool {
    daemon_candidates(store)
        .map(|places| places.iter().any(|paths| matches!(other_lock_held(&paths.lock), Ok(true))))
        .unwrap_or(false)
}

/// Whether another daemon holds the lock at `path`, which is never created
/// and never followed (a symlink there counts as no lock).
fn other_lock_held(path: &Path) -> Result<bool, Error> {
    let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        // A symlink is no lock of ours: someone planted it.
        Err(err) if err.raw_os_error() == Some(libc::ELOOP) => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    match FileExt::try_lock_shared(&file) {
        Ok(()) => Ok(false),
        Err(err) if err.kind() == fs2::lock_contended_error().kind() => Ok(true),
        Err(err) => Err(err.into()),
    }
}

/// Bind `socket` with mode 0600: umask 0077 during `bind`, so the socket is
/// never briefly accessible to others.
fn bind_private(socket: &Path) -> io::Result<UnixListener> {
    // SAFETY: umask only swaps the process file mode mask.
    let previous = unsafe { libc::umask(0o077) };
    let bound = UnixListener::bind(socket);
    // SAFETY: as above, restoring the previous mask.
    unsafe { libc::umask(previous) };
    let listener = bound?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// The store socket, accepting only connections of the daemon's user.
pub(super) struct PeerChecked {
    listener: UnixListener,
    uid: u32,
    forge: Option<u32>,
}

impl axum::serve::Listener for PeerChecked {
    type Io = UnixStream;
    type Addr = UnixAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, addr) = match self.listener.accept().await {
                Ok(accepted) => accepted,
                Err(err) => {
                    tracing::warn!(%err, "accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                },
            };
            let peer = match self.forge {
                Some(uid) => Ok(uid),
                None => stream.peer_cred().map(|cred| cred.uid()),
            };
            match peer {
                Ok(uid) if uid == self.uid => return (stream, addr),
                Ok(uid) => tracing::warn!(uid, "refused a connection of another user"),
                Err(err) => tracing::warn!(%err, "refused a connection without peer credentials"),
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

impl Daemon {
    /// Take the store's daemon lock (and check that no daemon holds the
    /// lock of the other place), check the daemon directory, remove a stale
    /// socket and bind a new one.
    pub async fn bind(config: DaemonConfig) -> Result<Self, Error> {
        create_store(&config.store_dir)?;
        let store = config.store_dir.canonicalize()?;
        // Before the lock file: a store whose socket path cannot work
        // leaves no lock file behind.
        let tmp = config.fallback_dir.as_deref().unwrap_or(Path::new("/tmp"));
        let mut candidates = daemon_candidates_with(&store, config.runtime_dir.as_deref(), tmp)
            .map_err(|err| Error::Daemon(ErrorResponse::from(&err)))?;
        let paths = candidates.remove(0);
        paths.prepare().map_err(|err| Error::Config(err.to_string()))?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&paths.lock)?;
        if lock.try_lock_exclusive().is_err() {
            return Err(Error::AlreadyRunning(store, paths.lock));
        }
        // A `chmod` of the store since another daemon started moved the
        // primary place: that daemon holds the lock of the other one.
        for other in &candidates {
            if other_lock_held(&other.lock)? {
                return Err(Error::AlreadyRunning(store, other.lock.clone()));
            }
        }
        let socket = paths.socket.clone();
        if let Some(dir) = socket.parent().filter(|dir| *dir != store) {
            create_store(dir)?;
            check_private_dir(dir).map_err(|err| Error::Config(err.to_string()))?;
        }
        match std::fs::symlink_metadata(&socket) {
            Ok(meta) if meta.file_type().is_socket() => {
                // Its daemon is gone: we hold the lock.
                tracing::info!({ fields::SOCKET } = %socket.display(), "removing a stale socket");
                std::fs::remove_file(&socket)?;
            },
            Ok(_) => {
                return Err(Error::Config(format!(
                    "{} exists and is not a socket; remove it",
                    socket.display()
                )));
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => {},
            Err(err) => return Err(err.into()),
        }
        let mut server = config.server_config();
        server.store_dir = store;
        let state = AppState::build(server, DaemonSetup {
            socket: socket.clone(),
            log: paths.log,
            timing: config.timing.clone(),
            idle_exit: config.idle_exit,
            max_queued_per_tenant: config.max_queued_per_tenant,
            max_tenants_per_token: config.max_tenants_per_token,
            report_protocol: config.report_protocol,
            binary: config.binary.clone().or_else(|| BinaryIdentity::current().ok()),
        })?;
        let listener = PeerChecked {
            listener: bind_private(&socket)?,
            uid: current_uid(),
            forge: config.forge_peer_uid,
        };
        tracing::info!(
            { fields::SOCKET } = %socket.display(),
            { fields::PID } = std::process::id(),
            { fields::VERSION } = %state.info().version,
            "daemon listening"
        );
        Ok(Self {
            state,
            listener,
            socket,
            lock,
        })
    }
}
