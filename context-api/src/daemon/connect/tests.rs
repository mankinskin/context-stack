use super::*;

use crate::{
    Command,
    Control,
    Request,
    client::tests::{
        Reply,
        error_body,
        hello_reply,
        mock_server,
    },
    util::sync::lock,
};

/// A long-lived connection to an explicit server registers lazily:
/// nothing at `connect`, `hello` before its first request, which then
/// carries the tenant secret.
#[test]
fn a_long_lived_server_connection_registers_with_its_first_request() {
    let (url, seen) = mock_server(|request| {
        Reply::Json(if request.is_hello() { hello_reply("s") } else { error_body("not_found") })
    });
    let mut options = ConnectOptions::new("unused-store", "test", TenantKind::Shell);
    options.server = Some(url);
    options.lifetime = Lifetime::LongLived;
    let connection = connect(options).unwrap();
    assert!(lock(&seen).is_empty(), "connect sends nothing");
    connection.backend().execute(Request::new(Command::List));
    let seen = lock(&seen).clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[0].is_hello() && seen[0].auth.is_none(), "{seen:?}");
    assert_eq!(seen[1].auth.as_deref(), Some("Bearer s"), "{seen:?}");
    assert!(connection.remote().unwrap().is_registered());
}

fn ends(seen: &Mutex<Vec<crate::client::tests::Seen>>) -> usize {
    lock(seen).iter().filter(|request| request.body.contains(r#""control":"end""#)).count()
}

/// Closing a registered long-lived connection ends its tenant; an older
/// daemon rejecting the control changes nothing, and a one-shot
/// connection sends nothing.
#[test]
fn close_ends_the_tenant_of_a_long_lived_connection_and_ignores_a_rejection() {
    let (url, seen) = mock_server(|request| {
        Reply::Json(if request.is_hello() { hello_reply("s") } else { error_body("invalid_input") })
    });
    let connect_to = |lifetime| {
        let mut options = ConnectOptions::new("unused-store", "test", TenantKind::Shell);
        options.server = Some(url.clone());
        options.lifetime = lifetime;
        let connection = connect(options).unwrap();
        connection.register().unwrap();
        connection
    };
    connect_to(Lifetime::OneShot).close().unwrap();
    assert_eq!(ends(&seen), 0);
    connect_to(Lifetime::LongLived).close().unwrap();
    assert_eq!(ends(&seen), 1);
}

/// The note about a daemon of this protocol: its version, and a binary
/// replaced since it started.
#[cfg(unix)]
#[test]
fn notes_name_a_replaced_binary_and_another_version() {
    use crate::PROTOCOL_VERSION;
    let options = ConnectOptions::new("unused-store", "context-cli", TenantKind::Cli);
    let info = |version: &str, binary_replaced| DaemonInfo {
        version: version.into(),
        protocol: PROTOCOL_VERSION,
        pid: 42,
        started_at: 0,
        binary_replaced,
    };
    let version = env!("CARGO_PKG_VERSION");
    assert!(reach::attach_notes(&options, &info(version, false)).is_empty());
    assert_eq!(
        reach::attach_notes(&options, &info(version, true)),
        ["the daemon (pid 42) runs a binary that was replaced since it started; restart it with `context-cli daemon stop`"]
    );
    let notes = reach::attach_notes(&options, &info("0.0.1", false));
    assert_eq!(notes, [format!("the daemon (pid 42) runs version 0.0.1; this client is version {version}")]);
}

/// A reconnect says pinned leases were lost only when there were some.
#[test]
fn a_reconnect_note_names_pinned_leases_only_when_there_were_some() {
    let (url, _) = mock_server(|request| {
        Reply::Json(if request.is_hello() {
            hello_reply("s")
        } else if request.body.contains(r#""control":"lease""#) {
            r#"{"ok":{"reply":"lease","graph":"g","mode":"shared","pinned":true,"capped":false}}"#.into()
        } else {
            error_body("not_found")
        })
    });
    let mut options = ConnectOptions::new("unused-store", "test", TenantKind::Shell);
    options.server = Some(url);
    options.lifetime = Lifetime::LongLived;
    let mut connection = connect(options).unwrap();
    connection.register().unwrap();
    connection.reconnect().unwrap();
    assert_eq!(connection.take_notes(), ["reconnected; registered again"]);

    let remote = connection.remote().unwrap().clone();
    remote
        .control(Control::Lease { graph: "g".into(), mode: crate::control::LeaseMode::Shared, wait_ms: None, ttl_ms: None })
        .unwrap();
    connection.reconnect().unwrap();
    assert_eq!(connection.take_notes(), ["reconnected; pinned leases on g were lost; lease them again"]);
}
