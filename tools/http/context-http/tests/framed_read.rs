//! `POST /v1/graphs/{g}/read` with a framed body
//! (`application/x-context-inputs`): all inputs of a read in one request,
//! checked while streamed.

mod common;

use std::time::Duration;

use common::*;
use context_api::framed::{
    INPUTS_CONTENT_TYPE,
    MAX_FRAMED_HEADER,
    MAX_FRAMED_INPUTS,
};
use reqwest::StatusCode;
use serde_json::{
    json,
    Value,
};
use tokio::io::{
    AsyncReadExt,
    AsyncWriteExt,
};

/// The header line `header` and then `body`.
fn framed(
    header: &Value,
    body: &[u8],
) -> Vec<u8> {
    let mut bytes = header.to_string().into_bytes();
    bytes.push(b'\n');
    bytes.extend_from_slice(body);
    bytes
}

async fn post_framed(
    server: &TestServer,
    path: &str,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    let response = server
        .client
        .post(server.url(path))
        .header("content-type", INPUTS_CONTENT_TYPE)
        .body(body)
        .send()
        .await
        .unwrap();
    decode(response).await
}

fn input(
    label: &str,
    text: &str,
) -> Value {
    json!({ "label": label, "chars": text.chars().count(), "bytes": text.len() })
}

/// The inputs of a framed body run as one `read`, with the report of the
/// same read through `/v1/execute`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_framed_body_is_one_read() {
    let server = TestServer::start().await;
    let texts = [("a", "the quick brown fox\njumps"), ("empty", ""), ("b", "äöü fox dog\n\nlazy dog ß")];
    let header = json!({
        "id": 42,
        "split": "lines",
        "create": true,
        "inputs": texts.iter().map(|(label, text)| input(label, text)).collect::<Vec<_>>(),
    });
    let body: String = texts.iter().map(|(_, text)| *text).collect();
    let (status, read) = post_framed(&server, "/v1/graphs/g/read", framed(&header, body.as_bytes())).await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["id"], 42);

    let inputs: Vec<Value> = texts
        .iter()
        .map(|(label, text)| json!({ "kind": "text", "text": text, "label": label }))
        .collect();
    let (status, execute) = server
        .execute(json!({ "command": "read", "graph": "h", "create": true, "split": "lines", "inputs": inputs }))
        .await;
    assert_eq!(status, StatusCode::OK, "{execute}");
    let (framed_report, execute_report) = (ok(&read, "read"), ok(&execute, "read"));
    for key in ["inputs", "skipped", "vertex_count_after"] {
        assert_eq!(framed_report[key], execute_report[key], "{key}");
    }
    assert_eq!(framed_report["inputs"].as_array().unwrap().len(), 4, "{framed_report}");
    server.stop().await;
}

/// Every mismatch between header and body is a `bad_request`, and
/// nothing is read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn framed_body_errors_are_bad_requests() {
    let server = TestServer::start().await;
    let one = |chars: usize, bytes: usize| json!({ "create": true, "inputs": [{ "chars": chars, "bytes": bytes }] });
    let cases: Vec<(&str, &str, Vec<u8>)> = vec![
        ("short body", "ended after 3 of the 5 bytes of input 0", framed(&one(5, 5), b"abc")),
        ("long body", "bytes after its last input", framed(&one(3, 3), b"abcde")),
        ("invalid UTF-8", "input 0 is not valid UTF-8", framed(&one(1, 2), &[0xc3, 0x28])),
        (
            "a char split between inputs",
            "input 0 is not valid UTF-8",
            framed(
                &json!({ "create": true, "inputs": [{ "chars": 1, "bytes": 1 }, { "chars": 1, "bytes": 1 }] }),
                "ä".as_bytes(),
            ),
        ),
        ("wrong chars", "input 0 has 1 chars, the header says 2", framed(&one(2, 2), "ä".as_bytes())),
        (
            "trailing bytes",
            "bytes after its last input",
            framed(&json!({ "create": true, "inputs": [input("a", "ab"), input("b", "c")] }), b"abcx"),
        ),
        ("malformed header", "invalid header", b"{\"inputs\": [\nabc".to_vec()),
        ("not JSON", "invalid header", b"abc\n".to_vec()),
        ("unknown header field", "invalid header", framed(&json!({ "inputs": [], "steps": true }), b"")),
        ("no header line end", "before the end of its header line", b"{\"inputs\": []}".to_vec()),
    ];
    for (case, message, body) in cases {
        let (status, refused) = post_framed(&server, "/v1/graphs/g/read", body).await;
        assert_eq!((status, error_kind(&refused)), (StatusCode::BAD_REQUEST, "invalid_input"), "{case}: {refused}");
        let text = refused["error"]["message"].as_str().unwrap();
        assert!(text.contains(message), "{case}: {text}");
    }
    let (status, refused) = post_framed(&server, "/v1/graphs/g/read?split=lines", framed(&one(1, 1), b"a")).await;
    assert_eq!((status, error_kind(&refused)), (StatusCode::BAD_REQUEST, "invalid_input"), "{refused}");
    let (status, _) = server.get("/v1/graphs/g").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nothing was read");
    server.stop().await;
}

/// The header line and the number of inputs are bounded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn header_limits() {
    let server = TestServer::start().await;
    // A header line without its end, one byte longer than allowed.
    let long = vec![b' '; MAX_FRAMED_HEADER + 1];
    let (status, refused) = post_framed(&server, "/v1/graphs/g/read", long).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(refused["error"]["message"].as_str().unwrap().contains("header line"), "{refused}");

    let inputs = vec![json!({ "chars": 0, "bytes": 0 }); MAX_FRAMED_INPUTS + 1];
    let body = framed(&json!({ "create": true, "inputs": inputs }), b"");
    assert!(body.len() <= MAX_FRAMED_HEADER);
    let (status, refused) = post_framed(&server, "/v1/graphs/g/read", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(refused["error"]["message"].as_str().unwrap().contains("at most 10000"), "{refused}");
    server.stop().await;
}

/// The reply to a framed read of `header` with `credential`, received
/// while the body (`body_len` more bytes) is still unsent.
async fn reply_before_the_body(
    server: &TestServer,
    credential: &str,
    header: &[u8],
    body_len: usize,
) -> String {
    let length = header.len() + body_len;
    let addr = server.url.trim_start_matches("http://").to_string();
    let mut stream = tokio::net::TcpStream::connect(&addr).await.unwrap();
    let head = format!(
        "POST /v1/graphs/g/read HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {credential}\r\n\
         Content-Type: {INPUTS_CONTENT_TYPE}\r\nContent-Length: {length}\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(header).await.unwrap();
    stream.flush().await.unwrap();

    let mut reply = Vec::new();
    let mut buf = [0u8; 4096];
    let read = tokio::time::timeout(Duration::from_secs(20), async {
        // The status line, the headers and a JSON body.
        while !String::from_utf8_lossy(&reply).trim_end().ends_with('}') {
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0, "closed: {}", String::from_utf8_lossy(&reply));
            reply.extend_from_slice(&buf[..n]);
        }
    })
    .await;
    let reply = String::from_utf8_lossy(&reply).into_owned();
    assert!(read.is_ok(), "no reply without the body: {reply}");
    reply
}

/// An input above `max_body` is refused with `413` from the header alone:
/// the reply arrives while the body is still unsent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_input_above_max_body_is_refused_before_the_body() {
    let server = TestServer::start_with(|config| config.max_body = 1024).await;
    let header = framed(&json!({ "create": true, "inputs": [input("small", "ab"), { "chars": 2048, "bytes": 2048 }] }), b"");
    let reply = reply_before_the_body(&server, TOKEN, &header, 2 + 2048).await;
    assert!(reply.starts_with("HTTP/1.1 413"), "{reply}");
    assert!(reply.contains("too_large") && reply.contains("input 1 has 2048 bytes"), "{reply}");
    assert!(reply.contains("--max-body"), "{reply}");
    server.stop().await;
}

/// Inputs above `max_read_total` together are refused with `413` from the
/// header alone, each within `max_body`; sizes that overflow a sum too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inputs_above_the_total_are_refused_before_the_body() {
    let server = TestServer::start_with(|config| {
        config.max_body = 1024;
        config.max_read_total = 3000;
    })
    .await;
    let inputs = vec![json!({ "chars": 1000, "bytes": 1000 }); 4];
    let header = framed(&json!({ "create": true, "inputs": inputs }), b"");
    let reply = reply_before_the_body(&server, TOKEN, &header, 4000).await;
    assert!(reply.starts_with("HTTP/1.1 413"), "{reply}");
    assert!(reply.contains("too_large") && reply.contains("--max-read-total"), "{reply}");

    let server = {
        server.stop().await;
        TestServer::start_with(|config| config.max_body = usize::MAX).await
    };
    let inputs = vec![json!({ "chars": 1, "bytes": u64::MAX }); 2];
    let header = framed(&json!({ "create": true, "inputs": inputs }), b"");
    let reply = reply_before_the_body(&server, TOKEN, &header, 0).await;
    assert!(reply.starts_with("HTTP/1.1 413"), "{reply}");
    assert!(reply.contains("--max-read-total"), "{reply}");
    server.stop().await;
}

/// A token without `write` is refused before the body is read, so it
/// cannot make the daemon buffer inputs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_without_write_is_refused_before_the_body() {
    let server = TestServer::start().await;
    let query = issue_token(&server, "reader", &["query"]).await;
    let header = framed(&json!({ "create": true, "inputs": [{ "chars": 1000, "bytes": 1000 }] }), b"");
    let reply = reply_before_the_body(&server, &query, &header, 1000).await;
    assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
    assert!(reply.contains("forbidden"), "{reply}");
    server.stop().await;
}

/// A token `name` with `permissions`, issued on the store socket.
async fn issue_token(
    server: &TestServer,
    name: &str,
    permissions: &[&str],
) -> String {
    let body = json!({ "name": name, "permissions": permissions }).to_string();
    let mut stream = tokio::net::UnixStream::connect(server.store().join(".daemon.sock")).await.unwrap();
    let request = format!(
        "POST /v1/daemon/tokens HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    let json = &reply[reply.find("\r\n\r\n").expect("a reply") + 4..];
    let reply: Value = serde_json::from_str(json).unwrap_or_else(|err| panic!("{err}: {reply}"));
    reply["ok"]["token"].as_str().unwrap_or_else(|| panic!("{reply}")).to_string()
}
