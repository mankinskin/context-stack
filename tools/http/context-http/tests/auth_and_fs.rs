//! Bearer token auth on public listeners and refused file inputs.

mod common;

use common::*;
use reqwest::StatusCode;
use serde_json::json;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn token_required() {
    let server = TestServer::start_with(|config| {
        config.addr = "0.0.0.0:0".parse().unwrap();
        config.token = Some("s3cret".into());
    })
    .await;
    let url = server.url.replace("0.0.0.0", "127.0.0.1");
    // `server.client` sends the token itself.
    let plain = reqwest::Client::new();

    let get = |token: Option<&str>| {
        let mut request = plain.get(format!("{url}/v1/graphs"));
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        request.send()
    };
    let missing = get(None).await.unwrap();
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(missing.headers()["www-authenticate"], "Bearer");
    let (_, body) = decode(missing).await;
    assert!(body["error"]["message"].as_str().unwrap().contains("token"));
    assert_eq!(
        get(Some("wrong")).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(get(Some("s3cret")).await.unwrap().status(), StatusCode::OK);
    let execute = plain
        .post(format!("{url}/v1/execute"))
        .json(&json!({ "command": "new", "graph": "g" }))
        .send()
        .await
        .unwrap();
    assert_eq!(execute.status(), StatusCode::UNAUTHORIZED);
    let health = plain
        .get(format!("{url}/v1/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);

    // WebSocket: the header (see public_listener tests for the
    // subprotocol and the deprecated ?token=)
    let ws_url = format!("{}/v1/ws", url.replacen("http", "ws", 1));
    assert!(tokio_tungstenite::connect_async(ws_url.as_str())
        .await
        .is_err());
    assert!(
        tokio_tungstenite::connect_async(format!("{ws_url}?token=wrong"))
            .await
            .is_err()
    );
    let mut request = ws_url.as_str().into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer s3cret".parse().unwrap());
    assert!(tokio_tungstenite::connect_async(request).await.is_ok());

    // no discovery file announces the server
    assert!(!server.store().join("g.ctx.server.json").exists());
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_inputs_are_refused() {
    let files = tempfile::tempdir().unwrap();
    let inside = files.path().join("a.txt");
    std::fs::write(&inside, "abcabc").unwrap();
    let server = TestServer::start().await;
    let (status, refused) = server
        .execute(json!({ "command": "read", "graph": "g", "create": true,
                "inputs": [{ "kind": "file", "path": inside }] }))
        .await;
    assert_eq!(
        (status, error_kind(&refused)),
        (StatusCode::FORBIDDEN, "forbidden")
    );
    server.stop().await;
}
