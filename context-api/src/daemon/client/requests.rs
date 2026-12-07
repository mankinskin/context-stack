//! Controls, streamed reads and health checks.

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
    Response,
    types::Split,
    util::sync::lock,
};

impl RemoteBackend {
    /// Run a control of the daemon (as the registered tenant, else
    /// anonymously).
    pub fn control(
        &self,
        control: Control,
    ) -> Result<ControlReply, ErrorResponse> {
        if matches!(control, Control::Hello { .. }) {
            return self.control_once(control, self.token.as_deref());
        }
        let reply = self.send(|credential| self.control_once(control.clone(), credential))?;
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
        let write = !matches!(control, Control::Status {} | Control::Hello { .. } | Control::TokenList {});
        let body = serde_json::to_string(&ControlRequest::new(control)).map_err(|err| {
            error(ErrorKind::Internal, format!("cannot encode the control: {err}"), None)
        })?;
        let result = self
            .post(&self.agent, "/v1/execute", credential)
            .header("Content-Type", "application/json")
            .send(&body);
        let (status, body) = self.read_reply(result, write)?;
        let response = serde_json::from_str::<ControlResponse>(&body)
            .map_err(|err| self.foreign(status, &body, err))?;
        response.into_result().map_err(|mut err| {
            self.explain(&mut err);
            err
        })
    }

    /// Read one text through the streamed `POST /v1/graphs/{g}/read`
    /// route (no JSON encoding of the text; for large inputs). `id` tags
    /// the request (its progress events and the response).
    pub fn read_text(
        &self,
        graph: &str,
        label: Option<&str>,
        text: &str,
        split: Split,
        create: bool,
        id: Option<u64>,
    ) -> Response {
        self.send_request(id, |credential| {
            self.read_text_once(graph, label, text, split, create, id, credential)
        })
    }

    fn read_text_once(
        &self,
        graph: &str,
        label: Option<&str>,
        text: &str,
        split: Split,
        create: bool,
        id: Option<u64>,
        credential: Option<&str>,
    ) -> Response {
        let split = match split {
            Split::None => "none",
            Split::Lines => "lines",
            Split::Paragraphs => "paragraphs",
        };
        let mut request = self
            .post(
                &self.agent,
                &format!("/v1/graphs/{}/read", encode_segment(graph)),
                credential,
            )
            .header("Content-Type", "text/plain; charset=utf-8")
            .query("split", split)
            .query("create", if create { "true" } else { "false" });
        if let Some(label) = label {
            request = request.query("label", label);
        }
        if let Some(id) = id {
            request = request.query("id", &id.to_string());
        }
        self.reply(id, request.send(text), true)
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
    ) -> Response {
        let path = match self.wait_ms {
            Some(wait_ms) => format!("/v1/execute?wait_ms={wait_ms}"),
            None => "/v1/execute".into(),
        };
        let result = self
            .post(&self.agent, &path, credential)
            .header("Content-Type", "application/json")
            .send(body);
        self.reply(id, result, write)
    }
}
