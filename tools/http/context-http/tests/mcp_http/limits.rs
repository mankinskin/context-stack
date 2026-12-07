//! The tenant limit per token (F3).

use super::*;

impl Harness {
    async fn start_limited(
        limit: u32,
        timing: HostTiming,
    ) -> Self {
        Self::start_config(|config| {
            config.timing = timing;
            config.max_tenants_per_token = limit;
        })
        .await
    }

    /// `hello` over the public listener (`token`) or the socket (`None`).
    async fn hello(
        &self,
        token: Option<&str>,
    ) -> (u16, Value) {
        let body = json!({ "name": "c", "kind": "cli", "pid": 1, "protocol": 1 });
        let Some(token) = token else {
            return self.sock.send("POST", "/v1/hello", body).await;
        };
        let response = reqwest::Client::new()
            .post(format!("http://{}/v1/hello", self.addr))
            .header("authorization", format!("Bearer {token}"))
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or(Value::Null))
    }
}

fn assert_too_many(
    status: u16,
    reply: &Value,
) {
    assert_eq!(status, 429, "{reply}");
    let error = &reply["error"];
    assert_eq!(error["kind"], "too_many_tenants", "{reply}");
    assert!(error["hints"].as_array().is_some_and(|hints| hints.len() >= 2), "{reply}");
    assert!(error["hint"].as_str().unwrap().contains("DELETE /v1/mcp"), "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hello_over_the_limit_is_429_and_tokens_and_the_socket_are_separate() {
    let harness = Harness::start_limited(3, HostTiming::default()).await;
    let a = harness.sock.issue("a", &["query"]).await;
    let b = harness.sock.issue("b", &["query"]).await;
    for _ in 0..3 {
        assert_eq!(harness.hello(Some(&a)).await.0, 200);
    }
    let (status, reply) = harness.hello(Some(&a)).await;
    assert_too_many(status, &reply);
    // Another token is unaffected, and the socket is not limited.
    assert_eq!(harness.hello(Some(&b)).await.0, 200);
    for _ in 0..5 {
        assert_eq!(harness.hello(None).await.0, 200);
    }

    // Revoking the token ends its tenants: a token of the same name has
    // all its slots.
    let (status, _) = harness.sock.send("DELETE", "/v1/daemon/tokens/a", Value::Null).await;
    assert_eq!(status, 200);
    let a = harness.sock.issue("a", &["query"]).await;
    for _ in 0..3 {
        assert_eq!(harness.hello(Some(&a)).await.0, 200);
    }
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tenants_that_end_idle_free_their_slots() {
    let harness = Harness::start_limited(2, short_lease_idle()).await;
    let token = harness.sock.issue("a", &["query"]).await;
    assert_eq!(harness.hello(Some(&token)).await.0, 200);
    assert_eq!(harness.hello(Some(&token)).await.0, 200);
    // The limit holds until they end.
    let (status, reply) = harness.hello(Some(&token)).await;
    assert_too_many(status, &reply);
    let deadline = Instant::now() + WAIT;
    loop {
        let (status, reply) = harness.hello(Some(&token)).await;
        if status == 200 {
            break;
        }
        assert_too_many(status, &reply);
        assert!(Instant::now() < deadline, "the idle tenants never freed their slots");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn initialize_over_the_limit_is_429_and_delete_frees_a_slot() {
    let harness = Harness::start_limited(2, HostTiming::default()).await;
    let token = harness.sock.issue("agent", &["query", "write", "delete"]).await;
    let other = harness.sock.issue("other", &["query"]).await;
    let mut first = Raw::new(harness.url(), Some(&token));
    let mut second = Raw::new(harness.url(), Some(&token));
    let mut third = Raw::new(harness.url(), Some(&token));
    assert_eq!(first.initialize().await.status, StatusCode::OK);
    assert_eq!(second.initialize().await.status, StatusCode::OK);
    let refused = third.initialize().await;
    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS, "{}", refused.text);
    let reply: Value = serde_json::from_str(&refused.text).unwrap();
    assert_too_many(429, &reply);
    assert_eq!(mcp_tenants(&harness.sock.status().await).len(), 2);

    // Another token is unaffected; hello shares the token's slots.
    assert_eq!(Raw::new(harness.url(), Some(&other)).initialize().await.status, StatusCode::OK);
    let (status, reply) = harness.hello(Some(&token)).await;
    assert_too_many(status, &reply);

    assert_eq!(first.delete().await, StatusCode::ACCEPTED);
    assert_eq!(third.initialize().await.status, StatusCode::OK);
    assert_eq!(first.initialize().await.status, StatusCode::TOO_MANY_REQUESTS);

    // The socket is not limited.
    let mut socket = Raw::new("http://localhost/v1/mcp".into(), None);
    socket.http = reqwest::Client::builder().unix_socket(harness.sock.0.clone()).build().unwrap();
    for _ in 0..4 {
        assert_eq!(socket.initialize().await.status, StatusCode::OK);
    }
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_registrations_never_exceed_the_limit() {
    let harness = Arc::new(Harness::start_limited(7, HostTiming::default()).await);
    let token = harness.sock.issue("a", &["query"]).await;
    let tasks: Vec<_> = (0..100)
        .map(|_| {
            let harness = harness.clone();
            let token = token.clone();
            tokio::spawn(async move { harness.hello(Some(&token)).await })
        })
        .collect();
    let mut granted = 0;
    for task in tasks {
        let (status, reply) = task.await.unwrap();
        match status {
            200 => granted += 1,
            _ => assert_too_many(status, &reply),
        }
    }
    assert_eq!(granted, 7);
    let status = harness.sock.status().await;
    let live = status["tenants"].as_array().unwrap().len();
    assert_eq!(live, 7, "{status}");
    Arc::into_inner(harness).unwrap().stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_default_limit_is_64_and_configure_changes_it() {
    let harness = Harness::start().await;
    let token = harness.sock.issue("a", &["query"]).await;
    assert_eq!(harness.sock.status().await["settings"]["max_tenants_per_token"], 64);
    for _ in 0..64 {
        assert_eq!(harness.hello(Some(&token)).await.0, 200);
    }
    let (status, reply) = harness.hello(Some(&token)).await;
    assert_too_many(status, &reply);

    let (status, reply) = harness
        .sock
        .send("POST", "/v1/daemon/configure", json!({ "max_tenants_per_token": 66 }))
        .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["ok"]["settings"]["max_tenants_per_token"], 66);
    assert_eq!(harness.sock.status().await["settings"]["max_tenants_per_token"], 66);
    assert_eq!(harness.hello(Some(&token)).await.0, 200);
    assert_eq!(harness.hello(Some(&token)).await.0, 200);
    let (status, reply) = harness.hello(Some(&token)).await;
    assert_too_many(status, &reply);

    // Lowering keeps the live tenants; new ones wait for slots.
    let (status, _) = harness.sock.send("POST", "/v1/daemon/configure", json!({ "max_tenants_per_token": 1 })).await;
    assert_eq!(status, 200);
    let (status, reply) = harness.hello(Some(&token)).await;
    assert_too_many(status, &reply);
    let (status, reply) = harness.sock.send("POST", "/v1/daemon/configure", json!({ "max_tenants_per_token": 0 })).await;
    assert_eq!(status, 400, "{reply}");
    harness.stop().await;
}
