//! The test harness: the store socket client and a daemon with a public listener.

use super::*;

/// HTTP client of the store socket.
#[derive(Clone)]
pub(crate) struct Sock(pub(crate) PathBuf);

impl Sock {
    pub(crate) async fn send(
        &self,
        method: &str,
        path: &str,
        body: Value,
    ) -> (u16, Value) {
        let stream = UnixStream::connect(&self.0).await.unwrap();
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.unwrap();
        tokio::spawn(connection);
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let request = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(body)))
            .unwrap();
        let response = sender.send_request(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    pub(crate) async fn status(&self) -> Value {
        let (status, reply) = self.send("GET", "/v1/status", Value::Null).await;
        assert_eq!(status, 200, "{reply}");
        reply["ok"]["status"].clone()
    }

    /// Poll `status` until `done` holds (panics after `within`).
    pub(crate) async fn status_until(
        &self,
        within: Duration,
        done: impl Fn(&Value) -> bool,
    ) -> Value {
        let start = Instant::now();
        loop {
            let status = self.status().await;
            if done(&status) {
                return status;
            }
            assert!(start.elapsed() < within, "status never matched: {status:#}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub(crate) async fn issue(
        &self,
        name: &str,
        permissions: &[&str],
    ) -> String {
        let (status, reply) = self
            .send("POST", "/v1/daemon/tokens", json!({ "name": name, "permissions": permissions }))
            .await;
        assert_eq!(status, 200, "{reply}");
        reply["ok"]["token"].as_str().unwrap().to_string()
    }
}

pub(crate) struct Harness {
    pub(crate) _dir: TempDir,
    pub(crate) store: PathBuf,
    pub(crate) sock: Sock,
    /// `host:port` of the public listener.
    pub(crate) addr: String,
    pub(crate) stop: Option<oneshot::Sender<()>>,
    pub(crate) task: JoinHandle<Result<(), Error>>,
}

impl Harness {
    pub(crate) async fn start() -> Self {
        Self::start_with(HostTiming::default()).await
    }

    pub(crate) async fn start_with(timing: HostTiming) -> Self {
        Self::start_config(|config| config.timing = timing).await
    }

    pub(crate) async fn start_config(configure: impl FnOnce(&mut DaemonConfig)) -> Self {
        let (dir, store) = private_store();
        let mut config = DaemonConfig::new(&store);
        config.runtime_dir = None;
        configure(&mut config);
        context_telemetry::test::init();
        let daemon = Daemon::bind(config).await.expect("daemon binds");
        let sock = Sock(daemon.socket().to_path_buf());
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(daemon.run(async move {
            let _ = stopped.await;
        }));
        let start = Instant::now();
        while sock.0.metadata().is_err() {
            assert!(start.elapsed() < WAIT, "socket never appeared");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (status, reply) = sock.send("POST", "/v1/daemon/listen", json!({ "addr": "127.0.0.1:0" })).await;
        assert_eq!(status, 200, "{reply}");
        let addr = reply["ok"]["addr"].as_str().unwrap().to_string();
        Self {
            _dir: dir,
            store,
            sock,
            addr,
            stop: Some(stop),
            task,
        }
    }

    pub(crate) fn url(&self) -> String {
        format!("http://{}/v1/mcp", self.addr)
    }

    pub(crate) async fn stop(mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        tokio::time::timeout(WAIT, self.task)
            .await
            .expect("daemon exits")
            .unwrap()
            .expect("clean exit");
    }
}

pub(crate) fn short_lease_idle() -> HostTiming {
    HostTiming {
        lease_idle: Duration::from_millis(400),
        ..HostTiming::default()
    }
}

pub(crate) fn mcp_tenants(status: &Value) -> Vec<&Value> {
    tenants_of_kind(status, Some("mcp-http"))
}

/// The holder texts of the `/v1/mcp` tenants in `status`, as `daemon status`
/// and wait messages show them (`<kind>:<name>`).
pub(crate) fn mcp_holder_texts(status: &Value) -> Vec<String> {
    mcp_tenants(status)
        .into_iter()
        .map(|tenant| {
            context_api::holder_text(&context_api::WaitHolder {
                tenant: Some(tenant["name"].as_str().unwrap().to_string()),
                kind: serde_json::from_value(tenant["kind"].clone()).unwrap(),
                ..Default::default()
            })
        })
        .collect()
}

pub(crate) async fn tcp_client(
    harness: &Harness,
    token: &str,
) -> rmcp::service::RunningService<RoleClient, ()> {
    let config = StreamableHttpClientTransportConfig::with_uri(harness.url()).auth_header(token);
    ().serve(StreamableHttpClientTransport::from_config(config))
        .await
        .expect("client connects over HTTP")
}

pub(crate) fn text_of(result: &rmcp::model::CallToolResult) -> Value {
    let text = result.content[0].as_text().expect("text content").text.clone();
    serde_json::from_str(&text).unwrap_or(Value::String(text))
}
