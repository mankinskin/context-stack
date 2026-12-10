//! A raw MCP client over `POST`, `GET` and `DELETE`.

use std::path::Path;

use super::*;

/// A raw MCP client: JSON-RPC over `POST`, `GET` and `DELETE`.
pub(crate) struct Raw {
    http: reqwest::Client,
    url: String,
    pub(crate) token: Option<String>,
    pub(crate) session: Option<String>,
    pub(crate) next: u64,
}

pub(crate) struct Reply {
    pub(crate) status: StatusCode,
    pub(crate) session: Option<String>,
    /// The JSON-RPC messages of the (SSE or JSON) body.
    pub(crate) messages: Vec<Value>,
    pub(crate) text: String,
}

impl Reply {
    pub(crate) fn result(&self) -> &Value {
        let found = self.messages.iter().find(|message| message.get("id").is_some());
        &found.unwrap_or_else(|| panic!("no response in {}", self.text))["result"]
    }

    /// The JSON text of a tool result, and whether it is an error result.
    pub(crate) fn tool(&self) -> (Value, bool) {
        let result = self.result();
        let text = result["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{result}"));
        (
            serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.into())),
            result["isError"] == true,
        )
    }
}

pub(crate) fn messages(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str(data.trim()).ok())
        .collect()
}

impl Raw {
    pub(crate) fn new(
        url: String,
        token: Option<&str>,
    ) -> Self {
        Self::with_client(url, token, Self::client_builder())
    }

    pub(crate) fn unix(socket: &Path) -> Self {
        Self::with_client(
            "http://localhost/v1/mcp".into(),
            None,
            Self::client_builder().unix_socket(socket.to_path_buf()),
        )
    }

    fn client_builder() -> reqwest::ClientBuilder {
        // Reusing an HTTP/1 connection while a response body is still held can
        // stall the next request. These protocol tests don't need connection reuse.
        reqwest::Client::builder().pool_max_idle_per_host(0)
    }

    fn with_client(
        url: String,
        token: Option<&str>,
        builder: reqwest::ClientBuilder,
    ) -> Self {
        Self {
            http: builder.build().unwrap(),
            url,
            token: token.map(String::from),
            session: None,
            next: 1,
        }
    }

    pub(crate) fn request(
        &self,
        method: reqwest::Method,
    ) -> reqwest::RequestBuilder {
        let mut request = self.http.request(method, &self.url);
        if let Some(token) = &self.token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        if let Some(session) = &self.session {
            request = request.header("mcp-session-id", session);
        }
        request
    }

    pub(crate) async fn post(
        &mut self,
        body: Value,
    ) -> Reply {
        let response = self
            .request(reqwest::Method::POST)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let status = response.status();
        let session = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .map(String::from);
        let text = response.text().await.unwrap();
        Reply {
            status,
            session,
            messages: messages(&text),
            text,
        }
    }

    pub(crate) async fn rpc(
        &mut self,
        method: &str,
        params: Value,
    ) -> Reply {
        let id = self.next;
        self.next += 1;
        self.post(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await
    }

    /// `initialize` and `notifications/initialized`; the session id is
    /// kept. Returns the reply of `initialize`.
    pub(crate) async fn initialize(&mut self) -> Reply {
        self.initialize_as(json!("raw")).await
    }

    /// `initialize` with `name` as `clientInfo.name`.
    pub(crate) async fn initialize_as(
        &mut self,
        name: Value,
    ) -> Reply {
        self.session = None;
        let reply = self
            .rpc(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": name, "version": "0" },
                }),
            )
            .await;
        if reply.status == StatusCode::OK {
            self.session = reply.session.clone();
            let ack = self.post(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
            assert_eq!(ack.status, StatusCode::ACCEPTED, "{}", ack.text);
        }
        reply
    }

    pub(crate) async fn call(
        &mut self,
        tool: &str,
        arguments: Value,
    ) -> Reply {
        self.rpc("tools/call", json!({ "name": tool, "arguments": arguments })).await
    }

    /// A tool call that must be answered: (JSON of the result, is error).
    pub(crate) async fn tool(
        &mut self,
        tool: &str,
        arguments: Value,
    ) -> (Value, bool) {
        let reply = self.call(tool, arguments).await;
        assert_eq!(reply.status, StatusCode::OK, "{tool}: {}", reply.text);
        reply.tool()
    }

    /// Open the session's event stream.
    pub(crate) async fn stream(&self) -> reqwest::Response {
        let response = self
            .request(reqwest::Method::GET)
            .header("accept", "text/event-stream")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response
    }

    /// Reconnect the session's event stream with `Last-Event-ID`.
    pub(crate) async fn resume(
        &self,
        last_event_id: &str,
    ) -> reqwest::Response {
        let response = self
            .request(reqwest::Method::GET)
            .header("accept", "text/event-stream")
            .header("last-event-id", last_event_id)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response
    }

    pub(crate) async fn delete(&self) -> StatusCode {
        self.request(reqwest::Method::DELETE).send().await.unwrap().status()
    }
}
