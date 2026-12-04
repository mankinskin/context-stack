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

/// In a store that others can write to, the client's start lock and the
/// log it appends the host's stderr to are in the private directory
/// outside it; a symlink planted in the store is not followed.
#[test]
fn a_shared_store_gets_no_client_files_and_no_followed_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    let store = dir.path().join("store");
    std::fs::create_dir(&store).unwrap();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o777)).unwrap();
    let victim = dir.path().join("bashrc");
    std::fs::write(&victim, "victim\n").unwrap();
    for name in [".daemon.log", ".daemon.lock", ".daemon.start.lock"] {
        std::os::unix::fs::symlink(&victim, store.join(name)).unwrap();
    }
    std::fs::write(store.join("daemon"), "echo started >&2\nexit 1\n").unwrap();
    let mut options = ConnectOptions::new(&store, "test", TenantKind::Cli);
    options.daemon = DaemonMode::Start;
    options.host = Some("/bin/sh".into());
    options.start_timeout = Duration::from_secs(20);
    options.socket_dirs = Some((Some(runtime.clone()), dir.path().join("tmp")));
    let err = connect(options).err().expect("the host never serves");
    assert_eq!(err.kind, ErrorKind::DaemonUnavailable, "{err}");

    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "victim\n");
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let outside = dir.path().join("tmp").join(format!("context-engine-{uid}"));
    let mut names: Vec<String> = std::fs::read_dir(&outside)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names[0].ends_with(".log") && names[1].ends_with(".start.lock"), "{names:?}");
    let log = std::fs::read_to_string(outside.join(&names[0])).unwrap();
    assert_eq!(log, "started\n");
}
