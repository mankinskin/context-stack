//! Helpers of the public TCP listeners.

use super::*;

/// Open a public listener through the socket; its address.
pub(crate) async fn listen(sock: &Sock) -> String {
    let (code, reply) = sock.send("POST", "/v1/daemon/listen", None, json!({ "addr": "127.0.0.1:0" })).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(reply["ok"]["reply"], "listening", "{reply}");
    reply["ok"]["addr"].as_str().unwrap().into()
}

/// Issue a token through the socket; its value.
pub(crate) async fn issue(
    sock: &Sock,
    name: &str,
    permissions: &[&str],
) -> String {
    let (code, reply) =
        sock.send("POST", "/v1/daemon/tokens", None, json!({ "name": name, "permissions": permissions })).await;
    assert_eq!(code, 200, "{reply}");
    reply["ok"]["token"].as_str().unwrap().into()
}

/// A request to a public listener with `credential` (a token or a tenant
/// secret).
pub(crate) async fn tcp(
    method: reqwest::Method,
    url: &str,
    credential: Option<&str>,
    body: Value,
) -> (u16, Value) {
    let mut request = reqwest::Client::new().request(method, url);
    if let Some(credential) = credential {
        request = request.bearer_auth(credential);
    }
    if !body.is_null() {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

pub(crate) async fn post(
    addr: &str,
    path: &str,
    credential: Option<&str>,
    body: Value,
) -> (u16, Value) {
    tcp(reqwest::Method::POST, &format!("http://{addr}{path}"), credential, body).await
}

pub(crate) async fn get(
    addr: &str,
    path: &str,
    credential: Option<&str>,
) -> (u16, Value) {
    tcp(reqwest::Method::GET, &format!("http://{addr}{path}"), credential, Value::Null).await
}

/// Register a tenant on a public listener: (secret, public id).
pub(crate) async fn hello_tcp(
    addr: &str,
    token: &str,
    name: &str,
    kind: &str,
) -> (String, String) {
    let (code, reply) =
        post(addr, "/v1/hello", Some(token), json!({ "name": name, "kind": kind, "pid": 1, "protocol": 1 })).await;
    assert_eq!(code, 200, "{reply}");
    (reply["ok"]["tenant_secret"].as_str().unwrap().into(), reply["ok"]["public_id"].as_str().unwrap().into())
}

/// `curl` with the given arguments: (HTTP status, body).
pub(crate) async fn curl(args: Vec<String>) -> (u16, Value) {
    tokio::task::spawn_blocking(move || {
        let output = Command::new("curl")
            .args(["-s", "-w", "\n%{http_code}"])
            .args(&args)
            .output()
            .expect("curl runs");
        let text = String::from_utf8(output.stdout).unwrap();
        let (body, code) = text.rsplit_once('\n').unwrap();
        (code.parse().unwrap(), serde_json::from_str(body).unwrap_or(Value::String(body.into())))
    })
    .await
    .unwrap()
}
