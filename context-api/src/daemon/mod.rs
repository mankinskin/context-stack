//! The daemon side of the API and the ways to reach it: the files of a
//! store daemon (`paths/`), its control protocol ([`control`]), the framed
//! body of multi-input reads ([`framed`]), and the clients that start and
//! reach it ([`connect`], [`client`]). The host the
//! daemon drives is `context_daemon::Host`.

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "client")]
pub mod connect;
pub mod control;
pub mod framed;
mod paths;

pub use self::paths::{
    BinaryIdentity,
    DaemonPaths,
    EXIT_ALREADY_RUNNING,
    LOCK_FILE,
    LOG_FILE,
    MEASUREMENTS_FILE,
    SOCKET_FILE,
    START_LOCK_FILE,
    SUN_PATH_LEN,
    check_private_dir,
    create_store,
    daemon_candidates,
    daemon_candidates_with,
    daemon_paths,
    newest_log,
    socket_candidates,
    socket_path,
    socket_path_in,
    socket_path_with,
    sockets,
};
