//! [`EventStream`]: a WebSocket connection receiving events.

use std::{
    collections::VecDeque,
    io,
    net::{
        TcpStream,
        ToSocketAddrs,
    },
    time::Duration,
};
#[cfg(unix)]
use std::path::Path;

use serde_json::{
    Value,
    json,
};
use tungstenite::{
    Message,
    WebSocket,
    client::IntoClientRequest,
};

use super::{
    CONNECT_TIMEOUT,
    reply::error,
    transport::Stream,
};
#[cfg(unix)]
use super::unix;
use crate::{
    ErrorKind,
    ErrorResponse,
    Event,
    ObserveToken,
    Topic,
};

/// A WebSocket connection receiving events (`GET /v1/ws`).
pub struct EventStream {
    socket: WebSocket<Stream>,
    pub(super) url: String,
    next_id: u64,
    pending: VecDeque<Event>,
}

impl EventStream {
    /// Connect to the server at `url` (`http://HOST:PORT[/prefix]`).
    pub fn connect(
        url: &str,
        token: Option<&str>,
    ) -> Result<Self, ErrorResponse> {
        let base = url.trim_end_matches('/');
        let unreachable = |err: &dyn std::fmt::Display| {
            error(
                ErrorKind::Io,
                format!("cannot open a WebSocket to {base}: {err}"),
                None,
            )
        };
        let rest = base.strip_prefix("http://").ok_or_else(|| {
            error(
                ErrorKind::Unsupported,
                format!(
                    "unsupported server URL '{base}': only http:// is supported"
                ),
                None,
            )
        })?;
        let (authority, prefix) =
            rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let host_port = if authority
            .rsplit_once(':')
            .is_some_and(|(_, port)| port.parse::<u16>().is_ok())
        {
            authority.to_string()
        } else {
            format!("{authority}:80")
        };
        let addr = host_port
            .to_socket_addrs()
            .map_err(|err| unreachable(&err))?
            .next()
            .ok_or_else(|| unreachable(&"address resolves to nothing"))?;
        let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
            .map_err(|err| unreachable(&err))?;
        Self::handshake(
            Stream::Tcp(stream),
            &format!("ws://{authority}{prefix}/v1/ws"),
            base,
            token,
        )
    }

    /// Connect to the store daemon at `socket` (owner and peer checked
    /// against `uid`), authenticated by `credential` (a tenant secret).
    #[cfg(unix)]
    pub fn connect_unix(
        socket: &Path,
        uid: u32,
        credential: Option<&str>,
    ) -> Result<Self, ErrorResponse> {
        let label = format!("unix:{}", socket.display());
        let stream = unix::connect_checked(socket, uid).map_err(|err| {
            error(
                ErrorKind::Io,
                format!("cannot open a WebSocket to the store daemon at {}: {err}", socket.display()),
                None,
            )
        })?;
        Self::handshake(Stream::Unix(stream), "ws://localhost/v1/ws", &label, credential)
    }

    fn handshake(
        stream: Stream,
        uri: &str,
        base: &str,
        token: Option<&str>,
    ) -> Result<Self, ErrorResponse> {
        let unreachable = |err: &dyn std::fmt::Display| {
            error(
                ErrorKind::Io,
                format!("cannot open a WebSocket to {base}: {err}"),
                None,
            )
        };
        stream
            .set_read_timeout(Some(CONNECT_TIMEOUT))
            .map_err(|err| unreachable(&err))?;
        let mut request = uri
            .into_client_request()
            .map_err(|err| unreachable(&err))?;
        if let Some(token) = token.filter(|token| !token.is_empty()) {
            let value = format!("Bearer {token}").parse().map_err(|_| {
                error(ErrorKind::InvalidInput, "invalid token", None)
            })?;
            request.headers_mut().insert("Authorization", value);
        }
        let (socket, _) =
            tungstenite::client(request, stream).map_err(|err| match err {
                tungstenite::HandshakeError::Failure(
                    tungstenite::Error::Http(response),
                ) if response.status() == 401 => error(
                    ErrorKind::Forbidden,
                    format!("{base}: missing or invalid bearer token"),
                    Some("pass --token or set CONTEXT_TOKEN".into()),
                ),
                tungstenite::HandshakeError::Failure(
                    tungstenite::Error::Http(response),
                ) if response.status() == 404 => error(
                    ErrorKind::UnknownTenant,
                    format!("{base}: unknown tenant"),
                    None,
                ),
                err => unreachable(&err),
            })?;
        Ok(Self {
            socket,
            url: base.to_string(),
            next_id: 1,
            pending: VecDeque::new(),
        })
    }

    fn closed(
        &self,
        err: impl std::fmt::Display,
    ) -> ErrorResponse {
        error(
            ErrorKind::Io,
            format!("WebSocket to {} failed: {err}", self.url),
            None,
        )
    }

    /// Send a control message and wait for its reply; events received in
    /// between are queued.
    fn call(
        &mut self,
        mut message: Value,
    ) -> Result<Value, ErrorResponse> {
        let id = self.next_id;
        self.next_id += 1;
        message["id"] = json!(id);
        self.socket
            .send(Message::text(message.to_string()))
            .map_err(|err| self.closed(err))?;
        self.socket
            .get_ref()
            .set_read_timeout(Some(CONNECT_TIMEOUT))
            .map_err(|err| self.closed(err))?;
        loop {
            let value = match self.read_value()? {
                Some(value) => value,
                None => return Err(self.closed("no reply")),
            };
            if value.get("event").is_some() {
                if let Ok(event) = serde_json::from_value(value) {
                    self.pending.push_back(event);
                }
                continue;
            }
            if value.get("id") != Some(&json!(id)) {
                continue;
            }
            if let Some(error) = value.get("error") {
                return Err(serde_json::from_value(error.clone())
                    .unwrap_or_else(|_| {
                        self.closed(format!("error reply {error}"))
                    }));
            }
            return Ok(value.get("ok").cloned().unwrap_or(Value::Null));
        }
    }

    /// Receive `topics` (all if empty) of `graph` from now on.
    pub fn subscribe(
        &mut self,
        graph: &str,
        topics: &[Topic],
    ) -> Result<(), ErrorResponse> {
        self.call(json!({ "subscribe": { "graph": graph, "topics": topics } }))
            .map(drop)
    }

    /// Receive the `progress` events of the request that carries `token`.
    pub fn observe(
        &mut self,
        token: &ObserveToken,
    ) -> Result<(), ErrorResponse> {
        self.call(json!({ "observe": { "token": token.as_str() } })).map(drop)
    }

    /// Stop receiving events of `graph`.
    pub fn unsubscribe(
        &mut self,
        graph: &str,
    ) -> Result<(), ErrorResponse> {
        self.call(json!({ "unsubscribe": { "graph": graph } }))
            .map(drop)
    }

    /// The next JSON message; `Ok(None)` on a read timeout.
    fn read_value(&mut self) -> Result<Option<Value>, ErrorResponse> {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) =>
                    return serde_json::from_str(text.as_str())
                        .map(Some)
                        .map_err(|err| self.closed(err)),
                Ok(Message::Close(_)) =>
                    return Err(self.closed("closed by the server")),
                Ok(_) => {},
                Err(tungstenite::Error::Io(err))
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                    return Ok(None),
                Err(err) => return Err(self.closed(err)),
            }
        }
    }

    /// The next event, waiting at most `timeout` (`None`: forever).
    /// `Ok(None)` on timeout; an error once the connection is closed.
    pub fn recv_timeout(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Option<Event>, ErrorResponse> {
        if let Some(event) = self.pending.pop_front() {
            return Ok(Some(event));
        }
        self.socket
            .get_ref()
            .set_read_timeout(timeout.map(|t| t.max(Duration::from_millis(1))))
            .map_err(|err| self.closed(err))?;
        loop {
            let Some(value) = self.read_value()? else {
                return Ok(None);
            };
            if value.get("event").is_some()
                && let Ok(event) = serde_json::from_value(value)
            {
                return Ok(Some(event));
            }
        }
    }

    /// Close the connection.
    pub fn close(mut self) {
        let _ = self.socket.close(None);
        let _ = self.socket.flush();
    }
}

impl Iterator for EventStream {
    type Item = Event;

    /// Blocks until the next event; ends when the connection closes.
    fn next(&mut self) -> Option<Event> {
        loop {
            match self.recv_timeout(None) {
                Ok(Some(event)) => return Some(event),
                Ok(None) => {},
                Err(_) => return None,
            }
        }
    }
}
