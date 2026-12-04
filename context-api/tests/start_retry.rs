//! `connect` in mode `start` runs the daemon host again only when it exits
//! because the daemon lock is taken. This test binary spawns processes, so
//! it stays apart from the library tests whose file locks a forked child
//! would copy.

#![cfg(unix)]

use std::{
    os::unix::fs::PermissionsExt,
    time::Duration,
};

use context_api::{
    connect::{
        connect,
        ConnectOptions,
        DaemonMode,
    },
    daemon::EXIT_ALREADY_RUNNING,
    ErrorKind,
    TenantKind,
};

/// A host that exits with a configuration error is started once; one that
/// exits because the lock is taken, twice.
#[test]
fn only_a_taken_lock_starts_the_host_again() {
    for (code, starts) in [(1, 1), (EXIT_ALREADY_RUNNING, 2)] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        // `sh daemon run --store S` in the store: the host is `/bin/sh` and
        // the script a file of the store.
        std::fs::write(dir.path().join("daemon"), format!("echo started >> starts\nexit {code}\n")).unwrap();
        let mut options = ConnectOptions::new(dir.path(), "test", TenantKind::Cli);
        options.daemon = DaemonMode::Start;
        options.host = Some("/bin/sh".into());
        options.start_timeout = Duration::from_secs(20);
        let err = connect(options).err().expect("the host never serves");
        assert_eq!(err.kind, ErrorKind::DaemonUnavailable, "{err}");
        let count = std::fs::read_to_string(dir.path().join("starts")).unwrap().lines().count();
        assert_eq!(count, starts, "exit code {code}");
    }
}
