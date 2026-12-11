//! Transport: endpoints, agents, sending requests, and the streams under
//! WebSockets.

use std::{
    io::{
        self,
        Read,
        Write,
    },
    net::TcpStream,
    time::Duration,
};
#[cfg(unix)]
use std::{
    os::unix::net::UnixStream,
    path::PathBuf,
};

use super::{
    RemoteBackend,
    auth::Renew,
};
#[cfg(unix)]
use super::unix;
use crate::{
    ErrorKind,
    ErrorResponse,
    Outcome,
    Response,
    util::sync::lock,
};

/// Percent-encode a path segment.
pub(super) fn encode_segment(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~')
        {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Where a [`RemoteBackend`] connects.
#[derive(Debug, Clone)]
pub(super) enum Endpoint {
    Tcp,
    /// The store daemon's socket, which must belong to `uid` and be served
    /// by a process of `uid`.
    #[cfg(unix)]
    Unix { socket: PathBuf, uid: u32 },
}

/// Builds an agent that returns non-2xx replies as responses and ignores
/// proxy environment variables; on a socket it connects through
/// [`unix::Connector`], a fresh connection per request.
pub(super) fn build_agent(
    endpoint: &Endpoint,
    config: ureq::config::ConfigBuilder<ureq::typestate::AgentScope>,
) -> ureq::Agent {
    let config = config.http_status_as_error(false).proxy(None);
    match endpoint {
        Endpoint::Tcp => config.build().into(),
        #[cfg(unix)]
        // No pooled connections on the socket: a connection is cheap, and a
        // kept one may have been closed by the daemon (a restart, a refused
        // request), which would make a sent request's outcome uncertain.
        Endpoint::Unix { socket, uid } => ureq::Agent::with_parts(
            config.max_idle_connections(0).max_idle_connections_per_host(0).build(),
            unix::Connector {
                socket: socket.clone(),
                uid: *uid,
            },
            unix::Resolver,
        ),
    }
}

impl RemoteBackend {
    /// Send a request with the current credential. If the daemon rejects
    /// the tenant's secret (`UnknownTenant`, before the request ran), send
    /// `hello` once more (or wait for a concurrent one) and resend; other
    /// failures are not retried.
    pub(super) fn send<T>(
        &self,
        mut attempt: impl FnMut(Option<&str>) -> Result<T, ErrorResponse>,
    ) -> Result<T, ErrorResponse> {
        let credential = self.credential()?;
        let result = attempt(credential.value.as_deref());
        let generation = match (&result, credential.generation) {
            (Err(err), Some(generation)) if err.kind == ErrorKind::UnknownTenant => generation,
            _ => return result,
        };
        let Some((name, kind)) = lock(&self.tenant.state)
            .registration
            .as_ref()
            .map(|tenant| (tenant.name.clone(), tenant.kind))
        else {
            return result;
        };
        match self.hello(&name, kind, Renew::IfStill(generation)) {
            Ok(renewed) => {
                if renewed.is_some() {
                    let lost = self.take_pinned_lost().map(|lost| format!("; {lost}")).unwrap_or_default();
                    lock(&self.notes).push(format!(
                        "the daemon restarted or ended this client's registration; registered again{lost}"
                    ));
                }
                let credential = self.credential()?;
                attempt(credential.value.as_deref())
            },
            Err(_) => result,
        }
    }

    /// [`Self::send`] for requests answered by a [`Response`].
    pub(super) fn send_request(
        &self,
        id: Option<u64>,
        mut attempt: impl FnMut(Option<&str>) -> Response,
    ) -> Response {
        let result = self.send(|credential| {
            let response = attempt(credential);
            match &response.outcome {
                Outcome::Error(error) if error.kind == ErrorKind::UnknownTenant => Err(error.clone()),
                _ => Ok(response),
            }
        });
        result.unwrap_or_else(|error| Response::error(id, error))
    }

    pub(super) fn post(
        &self,
        agent: &ureq::Agent,
        path: &str,
        credential: Option<&str>,
    ) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
        Self::authorize(agent.post(format!("{}{path}", self.base)), credential)
    }

    pub(super) fn get(
        &self,
        agent: &ureq::Agent,
        path: &str,
        credential: Option<&str>,
    ) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        Self::authorize(agent.get(format!("{}{path}", self.base)), credential)
    }

    /// Tags the request with the token naming its `progress` stream.
    pub(super) fn observing<B>(
        request: ureq::RequestBuilder<B>,
        observe: Option<&crate::ObserveToken>,
    ) -> ureq::RequestBuilder<B> {
        match observe {
            Some(token) => request.header(crate::OBSERVE_HEADER, token.as_str()),
            None => request,
        }
    }

    fn authorize<B>(
        request: ureq::RequestBuilder<B>,
        credential: Option<&str>,
    ) -> ureq::RequestBuilder<B> {
        match credential {
            Some(credential) =>
                request.header("Authorization", format!("Bearer {credential}")),
            None => request,
        }
    }
}

/// The connection under a WebSocket.
pub(super) enum Stream {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(UnixStream),
}

impl Stream {
    pub(super) fn set_read_timeout(
        &self,
        timeout: Option<Duration>,
    ) -> io::Result<()> {
        match self {
            Stream::Tcp(stream) => stream.set_read_timeout(timeout),
            #[cfg(unix)]
            Stream::Unix(stream) => stream.set_read_timeout(timeout),
        }
    }
}

impl Read for Stream {
    fn read(
        &mut self,
        buf: &mut [u8],
    ) -> io::Result<usize> {
        match self {
            Stream::Tcp(stream) => stream.read(buf),
            #[cfg(unix)]
            Stream::Unix(stream) => stream.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(
        &mut self,
        buf: &[u8],
    ) -> io::Result<usize> {
        match self {
            Stream::Tcp(stream) => stream.write(buf),
            #[cfg(unix)]
            Stream::Unix(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Tcp(stream) => stream.flush(),
            #[cfg(unix)]
            Stream::Unix(stream) => stream.flush(),
        }
    }
}
