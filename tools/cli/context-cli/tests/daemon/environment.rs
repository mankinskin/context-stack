//! The socket owner check, the spawned daemon's environment and tenants.

use super::*;

#[test]
#[cfg(debug_assertions)]
fn a_socket_of_another_uid_is_refused_before_any_request() {
    let store = Store::new();
    let lock = fs::File::create(store.path().join(LOCK_FILE)).unwrap();
    lock.lock_exclusive().unwrap();
    let listener = UnixListener::bind(store.path().join(SOCKET_FILE)).unwrap();
    listener.set_nonblocking(true).unwrap();
    // The hook makes the client expect another owner than the real one.
    let other = (fs::metadata(store.path()).unwrap().uid() + 1).to_string();
    cli(store.path())
        .env("CONTEXT_TEST_SOCKET_UID", &other)
        .args(["--daemon", "connect", "list"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains(format!("not by this user (uid {other}); refusing to use it")));
    match listener.accept() {
        Err(err) => assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock),
        Ok((mut stream, _)) => {
            let mut sent = Vec::new();
            let _ = stream.read_to_end(&mut sent);
            panic!("the client connected and sent {} bytes", sent.len());
        },
    }
}

#[test]
#[cfg(target_os = "linux")]
fn the_spawned_daemon_gets_only_the_allowed_environment() {
    let store = Store::new();
    let _stop = Stopper(store.path().into());
    cli(store.path())
        .env("CONTEXT_TEST_SECRET", "do-not-pass")
        .env("RUST_LOG", "info")
        .args(["--daemon", "start", "-q", "list"])
        .assert()
        .success();
    let pid = daemon_pid(store.path()).unwrap();
    let environ = fs::read(format!("/proc/{pid}/environ")).unwrap();
    let names: Vec<String> = environ
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| String::from_utf8_lossy(entry).split('=').next().unwrap().to_string())
        .collect();
    let allowed = ["PATH", "HOME", "XDG_RUNTIME_DIR", "RUST_LOG"];
    assert!(names.iter().all(|name| allowed.contains(&name.as_str())), "{names:?}");
    assert!(names.contains(&"RUST_LOG".to_string()) && names.contains(&"PATH".to_string()), "{names:?}");
    // Detached: its own session, in the store directory.
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields: Vec<&str> = stat.rsplit_once(')').unwrap().1.split_whitespace().collect();
    assert_eq!(fields[3], pid.to_string(), "session id (setsid): {stat}");
    assert_eq!(
        fs::read_link(format!("/proc/{pid}/cwd")).unwrap(),
        store.path().canonicalize().unwrap()
    );
    assert_eq!(fs::read_link(format!("/proc/{pid}/fd/0")).unwrap(), Path::new("/dev/null"));
    assert_eq!(fs::read_link(format!("/proc/{pid}/fd/1")).unwrap(), Path::new("/dev/null"));
    assert_eq!(
        fs::read_link(format!("/proc/{pid}/fd/2")).unwrap(),
        store.path().canonicalize().unwrap().join(LOG_FILE)
    );
}

fn tenant_names(store: &Path) -> Vec<String> {
    context_api::testing::tenant_names(&status(store)["status"], None)
}

/// A shell registers as a tenant and ends it when it exits; a one-shot
/// command leaves none.
#[test]
fn a_shell_exit_ends_its_tenant_and_a_one_shot_command_leaves_none() {
    let store = Store::new();
    let _stop = Stopper(store.path().into());
    create(store.path());
    cli(store.path()).args(["--daemon", "start", "-q", "list"]).assert().success();
    cli(store.path()).args(["search", "g", "bca"]).assert().success();
    assert_eq!(tenant_names(store.path()), Vec::<String>::new());
    cli(store.path())
        .args(["--daemon", "connect", "shell"])
        .write_stdin("search g bca\n")
        .assert()
        .success();
    assert_eq!(tenant_names(store.path()), Vec::<String>::new());
}
