use std::{
    io::{
        BufRead,
        BufReader,
        Read,
        Write,
    },
    sync::{
        Arc,
        Mutex,
        atomic::Ordering,
    },
    time::Duration,
};

use super::{
    RemoteBackend,
    transport::encode_segment,
};
use crate::{
    Backend,
    Control,
    ControlReply,
    ControlResponse,
    DaemonInfo,
    ErrorKind,
    Outcome,
    PROTOCOL_VERSION,
    Request,
    Response,
    Secret,
    TenantKind,
    control::{
        ControlOutcome,
        LeaseMode,
    },
    util::sync::lock,
};

/// A request the mock server received.
#[derive(Debug, Clone)]
pub(crate) struct Seen {
    pub auth: Option<String>,
    pub body: String,
}

impl Seen {
    pub fn is_hello(&self) -> bool {
        self.body.contains(r#""control":"hello""#)
    }
}

/// What the mock server does with a request.
pub(crate) enum Reply {
    /// HTTP 200 with this JSON body.
    Json(String),
    /// Close the connection without an answer.
    Hang,
}

/// An HTTP server on `127.0.0.1` answering every request (one thread
/// per connection) with `handler`; returns its URL and what it saw.
pub(crate) fn mock_server(
    handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let (log, handler) = (log.clone(), handler.clone());
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut length, mut auth) = (0, None);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if lower.starts_with("authorization:") {
                        auth = Some(line["authorization:".len()..].trim().to_string());
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let request = Seen {
                    auth,
                    body: String::from_utf8_lossy(&body).into_owned(),
                };
                lock(&log).push(request.clone());
                if let Reply::Json(body) = handler(&request) {
                    let _ = write!(
                        &stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
        }
    });
    (url, seen)
}

pub(crate) fn hello_reply(secret: &str) -> String {
    serde_json::to_string(&ControlResponse {
        id: None,
        outcome: ControlOutcome::Ok(ControlReply::Hello {
            tenant_secret: Secret::new(secret),
            public_id: "p".into(),
            daemon: DaemonInfo {
                version: "0".into(),
                protocol: PROTOCOL_VERSION,
                pid: 1,
                started_at: 0,
                binary_replaced: false,
            },
        }),
    })
    .unwrap()
}

pub(crate) fn error_body(kind: &str) -> String {
    format!(r#"{{"error":{{"kind":"{kind}","message":"{kind}"}}}}"#)
}

fn error_kind(response: &Response) -> Option<ErrorKind> {
    match &response.outcome {
        Outcome::Error(error) => Some(error.kind),
        Outcome::Ok(_) => None,
    }
}

/// While one request renews the registration (its secret was rejected
/// with `UnknownTenant`), concurrent requests wait for the new secret:
/// none goes out without a credential, and one `hello` serves all.
#[test]
fn concurrent_requests_during_a_re_hello_all_carry_a_credential() {
    let valid = Arc::new(Mutex::new(String::new()));
    let hellos = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (url, seen) = {
        let (valid, hellos) = (valid.clone(), hellos.clone());
        mock_server(move |request| {
            if request.is_hello() {
                let n = hellos.fetch_add(1, Ordering::SeqCst) + 1;
                if n > 1 {
                    // A slow renewal: other requests arrive meanwhile.
                    std::thread::sleep(Duration::from_millis(400));
                }
                let secret = format!("s{n}");
                *lock(&valid) = format!("Bearer {secret}");
                return Reply::Json(hello_reply(&secret));
            }
            if request.auth.as_deref() == Some(lock(&valid).as_str()) {
                Reply::Json(error_body("not_found"))
            } else {
                Reply::Json(error_body("unknown_tenant"))
            }
        })
    };
    let backend = RemoteBackend::new(url, None);
    backend.register("t", TenantKind::Shell).unwrap();
    // The daemon restarted: it no longer knows `s1`.
    lock(&valid).clear();
    let list = |backend: RemoteBackend| std::thread::spawn(move || backend.execute(Request::new(crate::Command::List)));
    let first = list(backend.clone());
    while hellos.load(Ordering::SeqCst) < 2 {
        std::thread::sleep(Duration::from_millis(5));
    }
    let others: Vec<_> = (0..4).map(|_| list(backend.clone())).collect();
    for thread in std::iter::once(first).chain(others) {
        let response = thread.join().unwrap();
        assert_eq!(error_kind(&response), Some(ErrorKind::NotFound), "{response:?}");
    }
    let seen = lock(&seen).clone();
    for request in seen.iter().filter(|request| !request.is_hello()) {
        let auth = request.auth.as_deref().unwrap_or_default();
        assert!(auth == "Bearer s1" || auth == "Bearer s2", "sent without the tenant secret: {request:?}");
    }
    assert_eq!(hellos.load(Ordering::SeqCst), 2);
    assert_eq!(backend.take_notes().len(), 1);
}

/// Only pinned leases that the client holds are reported lost after a
/// new registration, by graph; a released one is not.
#[test]
fn a_new_registration_names_the_pinned_leases_it_lost() {
    let valid = Arc::new(Mutex::new(String::new()));
    let hellos = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (url, _) = {
        let (valid, hellos) = (valid.clone(), hellos.clone());
        mock_server(move |request| {
            if request.is_hello() {
                let secret = format!("s{}", hellos.fetch_add(1, Ordering::SeqCst) + 1);
                *lock(&valid) = format!("Bearer {secret}");
                return Reply::Json(hello_reply(&secret));
            }
            if request.auth.as_deref() != Some(lock(&valid).as_str()) {
                return Reply::Json(error_body("unknown_tenant"));
            }
            let graph = if request.body.contains(r#""graph":"g1""#) { "g1" } else { "g2" };
            let reply = if request.body.contains(r#""control":"lease""#) {
                ControlReply::Lease { graph: graph.into(), mode: LeaseMode::Shared, pinned: true, ttl_ms: None, capped: false }
            } else {
                ControlReply::Released { graph: graph.into() }
            };
            Reply::Json(serde_json::to_string(&ControlResponse { id: None, outcome: ControlOutcome::Ok(reply) }).unwrap())
        })
    };
    let backend = RemoteBackend::new(url, None);
    backend.register("t", TenantKind::Shell).unwrap();
    let control = |control: Control| backend.control(control).unwrap();
    let lease = |graph: &str| Control::Lease { graph: graph.into(), mode: LeaseMode::Shared, wait_ms: None, ttl_ms: None };
    control(lease("g1"));
    control(lease("g2"));
    control(Control::Release { graph: "g2".into() });

    lock(&valid).clear();
    control(Control::Status {});
    assert_eq!(
        backend.take_notes(),
        ["the daemon restarted or ended this client's registration; registered again; pinned leases on g1 were lost; lease them again"]
    );

    lock(&valid).clear();
    control(Control::Status {});
    assert_eq!(
        backend.take_notes(),
        ["the daemon restarted or ended this client's registration; registered again"]
    );
}

/// A write whose connection broke after it was sent is not resent,
/// and its error says that its outcome is uncertain; a refused request
/// is resent after a new `hello`.
#[test]
fn a_write_lost_in_transport_is_uncertain_and_not_retried() {
    let (url, seen) = mock_server(|request| {
        if request.is_hello() { Reply::Json(hello_reply("s")) } else { Reply::Hang }
    });
    let backend = RemoteBackend::new(url, None);
    backend.register("t", TenantKind::Shell).unwrap();
    let response = backend.execute(Request::new(crate::Command::Delete { graph: "g".into() }));
    let Outcome::Error(error) = response.outcome else {
        panic!("expected an error")
    };
    assert_eq!(error.kind, ErrorKind::Io);
    assert!(error.message.contains("outcome is uncertain"), "{error:?}");
    let query = backend.execute(Request::new(crate::Command::List));
    let Outcome::Error(error) = query.outcome else {
        panic!("expected an error")
    };
    assert!(!error.message.contains("uncertain"), "{error:?}");
    let sent = lock(&seen).iter().filter(|request| !request.is_hello()).count();
    assert_eq!(sent, 2, "each request was sent once");
}

#[test]
fn encodes_segments() {
    assert_eq!(encode_segment("corpus-1.v2_x"), "corpus-1.v2_x");
    assert_eq!(encode_segment("a/b c"), "a%2Fb%20c");
}

/// An older daemon rejects a field it does not know (requests deny
/// unknown fields); the client explains that as a version mismatch.
#[test]
fn an_unknown_field_rejection_gives_a_version_hint() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
            if line == "\r\n" {
                break;
            }
        }
        reader.read_exact(&mut vec![0; length]).unwrap();
        let body = r#"{"error":{"kind":"invalid_input","message":"invalid request: unknown field `split_mode`, expected one of `graph`, `inputs`"}}"#;
        write!(
            &stream,
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let backend = RemoteBackend::new(url, None).with_peer(DaemonInfo {
        version: "0.0.9".into(),
        protocol: PROTOCOL_VERSION,
        pid: 1,
        started_at: 0,
        binary_replaced: false,
    });
    let response = backend.execute(Request::new(crate::Command::List));
    server.join().unwrap();
    let Outcome::Error(error) = response.outcome else {
        panic!("expected an error")
    };
    assert_eq!(error.kind, ErrorKind::InvalidInput);
    assert!(error.hints[0].contains("the daemon (version 0.0.9, protocol 1) does not know a field"), "{error:?}");
    assert!(error.hints[1].contains("context-cli daemon stop"), "{error:?}");
    assert_eq!(error.hint.as_deref(), Some(error.hints[0].as_str()));
}

#[test]
fn unreachable_server_is_an_io_error_naming_the_url() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}");
    let backend = RemoteBackend::new(format!("{url}/"), None);
    assert_eq!(backend.url(), url);
    let response = backend.execute(Request::new(crate::Command::List));
    let Outcome::Error(error) = response.outcome else {
        panic!("expected an error")
    };
    assert_eq!(error.kind, ErrorKind::Io);
    assert!(error.message.contains(&url), "{}", error.message);
}
