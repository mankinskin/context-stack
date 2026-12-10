//! Controls, framed reads and health checks.

use std::{
    io::Read,
    time::Duration,
};

use super::{
    CONNECT_TIMEOUT,
    Health,
    RemoteBackend,
    reply::error,
    transport::{
        build_agent,
        encode_segment,
    },
};
use crate::{
    Control,
    ControlReply,
    ControlRequest,
    ControlResponse,
    ErrorKind,
    ErrorResponse,
    EventSink,
    Request,
    Response,
    framed::{
        INPUTS_CONTENT_TYPE,
        InputsHeader,
    },
    ObserveToken,
    util::sync::lock,
};

impl RemoteBackend {
    /// Run a control of the daemon (as the registered tenant, else
    /// anonymously).
    pub fn control(
        &self,
        control: Control,
    ) -> Result<ControlReply, ErrorResponse> {
        self.control_with_token(control, None)
    }

    /// Observe the events of this control through the tenant's event channel.
    pub fn control_observed(
        &self,
        control: Control,
        on_event: EventSink,
    ) -> Result<ControlReply, ErrorResponse> {
        if !matches!(control, Control::Lease { .. } | Control::Load { .. } | Control::Close { .. }) {
            return self.control(control);
        }
        let token = ObserveToken::generate();
        let _watcher = self.watch_request(&token, move |event| on_event(&event))
            .map_err(|error| tracing::warn!("no control progress from {}: {}", self.url, error.message))
            .ok();
        self.control_with_token(control, Some(&token))
    }

    fn control_with_token(
        &self,
        control: Control,
        observe: Option<&ObserveToken>,
    ) -> Result<ControlReply, ErrorResponse> {
        if matches!(control, Control::Hello { .. }) {
            return self.control_once(control, self.token.as_deref());
        }
        let reply = self.send(|credential| {
            self.send_control(ControlRequest::new(control.clone()), credential, observe)
        })?;
        match &reply {
            ControlReply::Lease {
                graph,
                pinned: true,
                ..
            } => {
                lock(&self.pinned).insert(graph.clone());
            },
            ControlReply::Released {
                graph,
            } => {
                lock(&self.pinned).remove(graph);
            },
            _ => {},
        }
        Ok(reply)
    }

    /// The graphs with pinned leases that a new registration loses, and
    /// forget them: the note for the user, `None` if there are none.
    pub fn take_pinned_lost(&self) -> Option<String> {
        let lost = std::mem::take(&mut *lock(&self.pinned));
        (!lost.is_empty()).then(|| {
            format!("pinned leases on {} were lost; lease them again", lost.into_iter().collect::<Vec<_>>().join(", "))
        })
    }

    pub(super) fn control_once(
        &self,
        control: Control,
        credential: Option<&str>,
    ) -> Result<ControlReply, ErrorResponse> {
        self.send_control(ControlRequest::new(control), credential, None)
    }

    fn send_control(
        &self,
        request: ControlRequest,
        credential: Option<&str>,
        observe: Option<&ObserveToken>,
    ) -> Result<ControlReply, ErrorResponse> {
        let write = !matches!(request.control, Control::Status {} | Control::Hello { .. } | Control::TokenList {});
        let body = serde_json::to_string(&request).map_err(|err| {
            error(ErrorKind::Internal, format!("cannot encode the control: {err}"), None)
        })?;
        let result = Self::observing(self.post(&self.agent, "/v1/execute", credential), observe)
            .header("Content-Type", "application/json")
            .send(&body);
        let (status, body) = self.read_reply(result, write)?;
        let response = serde_json::from_str::<ControlResponse>(&body)
            .map_err(|err| self.foreign(status, &body, err))?;
        response.into_result().map_err(|mut err| {
            self.token_hint(status, &mut err);
            self.explain(&mut err);
            err
        })
    }

    /// Run a `read` of texts as ONE request to `POST /v1/graphs/{g}/read`
    /// with a framed body ([`crate::framed`]): the header line, then the
    /// texts streamed from `request` as they are (no JSON encoding, no
    /// copy). The request id tags its progress events and the response.
    /// Other commands are refused as `invalid_input`.
    pub fn read_framed(
        &self,
        request: &Request,
    ) -> Response {
        self.read_framed_with(request, None)
    }

    /// [`Self::read_framed`] with a token that names the request's
    /// `progress` stream for [`Self::watch_request`].
    pub fn read_framed_with(
        &self,
        request: &Request,
        observe: Option<&ObserveToken>,
    ) -> Response {
        let id = request.id;
        let Some((graph, (header, texts))) = request
            .command
            .graph()
            .zip(InputsHeader::of_read(id, &request.command))
        else {
            return Response::error(
                id,
                error(
                    ErrorKind::InvalidInput,
                    "a framed read takes a read of texts without steps",
                    None,
                ),
            );
        };
        let line = header.to_line();
        let length = line.len() + texts.iter().map(|text| text.len()).sum::<usize>();
        let path = format!("/v1/graphs/{}/read", encode_segment(graph));
        self.send_request(id, |credential| {
            let mut body = Parts::new(&line, &texts);
            let result = Self::observing(self.post(&self.agent, &path, credential), observe)
                .header("Content-Type", INPUTS_CONTENT_TYPE)
                .header("Content-Length", &length.to_string())
                .send(ureq::SendBody::from_reader(&mut body));
            self.reply(id, result, true)
        })
    }

    /// `GET /v1/health` with the default timeouts.
    pub fn health(&self) -> Result<Health, ErrorResponse> {
        self.health_within(CONNECT_TIMEOUT)
    }

    /// `GET /v1/health`, failing if the server does not answer in time.
    pub fn health_within(
        &self,
        timeout: Duration,
    ) -> Result<Health, ErrorResponse> {
        let agent = build_agent(
            &self.endpoint,
            ureq::Agent::config_builder().timeout_global(Some(timeout)),
        );
        let response = self
            .get(&agent, "/v1/health", self.token.as_deref())
            .call()
            .map_err(|err| self.unreachable(err))?;
        let mut body = String::new();
        response
            .into_body()
            .into_reader()
            .take(1 << 20)
            .read_to_string(&mut body)
            .map_err(|err| self.unreachable(err))?;
        serde_json::from_str::<Health>(&body).map_err(|err| {
            error(
                ErrorKind::Io,
                format!("unexpected health reply from {}: {err}", self.url),
                Some("is this URL a context server?".into()),
            )
        })
    }

    pub(super) fn execute_once(
        &self,
        id: Option<u64>,
        body: &str,
        write: bool,
        credential: Option<&str>,
        observe: Option<&ObserveToken>,
    ) -> Response {
        let path = match self.wait_ms {
            Some(wait_ms) => format!("/v1/execute?wait_ms={wait_ms}"),
            None => "/v1/execute".into(),
        };
        let result = Self::observing(self.post(&self.agent, &path, credential), observe)
            .header("Content-Type", "application/json")
            .send(body);
        self.reply(id, result, write)
    }
}

/// The header line and the texts of a framed body, read in order.
struct Parts<'a> {
    parts: Vec<&'a [u8]>,
    next: usize,
}

impl<'a> Parts<'a> {
    fn new(
        line: &'a [u8],
        texts: &[&'a str],
    ) -> Self {
        let mut parts = vec![line];
        parts.extend(texts.iter().map(|text| text.as_bytes()));
        Self {
            parts,
            next: 0,
        }
    }
}

impl Read for Parts<'_> {
    fn read(
        &mut self,
        buf: &mut [u8],
    ) -> std::io::Result<usize> {
        while let Some(part) = self.parts.get_mut(self.next) {
            if part.is_empty() {
                self.next += 1;
                continue;
            }
            return part.read(buf);
        }
        Ok(0)
    }
}
