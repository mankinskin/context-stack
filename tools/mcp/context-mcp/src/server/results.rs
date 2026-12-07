//! Tool results: the response as MCP content within the output budget, and
//! the errors the server itself reports.

use context_api::{
    ErrorKind,
    ErrorResponse,
    Outcome,
    Response,
};
use rmcp::model::{
    CallToolResult,
    ContentBlock,
};

use super::ContextServer;
use crate::budget;

impl ContextServer {
    /// Replace CLI-oriented hints by tool-oriented ones.
    pub(super) fn rewrite_hint(
        &self,
        response: &mut Response,
    ) {
        let Outcome::Error(error) = &mut response.outcome else {
            return;
        };
        let hint = match error.kind {
            ErrorKind::TooLarge => Some(format!(
                "render a subgraph: pass root (\"#index\" or a vertex text) and a small depth (1-2){}",
                self.config
                    .render_cap
                    .map(|cap| format!("; this server renders at most {cap} vertices"))
                    .unwrap_or_default()
            )),
            ErrorKind::NotFound if error.message.starts_with("graph '") => Some(
                "create it with context_create_graph, or call context_read with create: true"
                    .into(),
            ),
            ErrorKind::NotFound if error.message.contains("is not a vertex") => Some(
                "use context_search to find where the text occurs, or pass \"#index\"".into(),
            ),
            ErrorKind::Locked if error.hints.is_empty() =>
                Some("another process holds this graph".into()),
            _ => return,
        };
        match (hint, error.hints.first_mut()) {
            (Some(hint), Some(first)) => {
                *first = hint;
                error.hint = None;
            },
            (hint, None) => error.hint = hint,
            (None, Some(_)) => {},
        }
    }

    /// The response JSON as text content, within the output budget.
    pub(super) fn result(
        &self,
        mut response: Response,
    ) -> CallToolResult {
        // `hint` is the wire's compatibility copy of `hints[0]`; the model
        // needs it once.
        if let Outcome::Error(error) = &mut response.outcome
            && error.hints.first().is_some_and(|first| error.hint.as_ref() == Some(first))
        {
            error.hint = None;
        }
        let ok = response.is_ok();
        let text =
            serde_json::to_string(&response).expect("responses serialize");
        // Within budget: the exact `Response` serialization (field order as
        // in context-api, identical to every other transport).
        let fitted = if text.len() <= self.config.max_output {
            budget::Fitted {
                text,
                overflow: false,
            }
        } else {
            let value =
                serde_json::to_value(&response).expect("responses serialize");
            budget::fit(value, self.config.max_output)
        };
        let mut content = vec![ContentBlock::text(fitted.text)];
        if let Some(controls) = &self.controls {
            content.extend(
                controls
                    .take_notes()
                    .into_iter()
                    .map(|note| ContentBlock::text(format!("note: {note}"))),
            );
        }
        if ok && !fitted.overflow {
            CallToolResult::success(content)
        } else {
            CallToolResult::error(content)
        }
    }
}

pub(super) fn error_response(
    id: Option<u64>,
    kind: ErrorKind,
    message: String,
    hint: Option<String>,
) -> Response {
    Response::error(id, ErrorResponse::new(kind, message).with_hint(hint))
}

pub(super) fn error_text(
    kind: ErrorKind,
    message: String,
) -> ErrorResponse {
    ErrorResponse::new(kind, message)
}

/// Graphs are store names, not paths.
pub(super) fn plain_graph(graph: &str) -> Result<(), Box<Response>> {
    if graph.contains(['/', '\\']) || graph.ends_with(".ctx") {
        return Err(Box::new(error_response(
            None,
            ErrorKind::Forbidden,
            format!(
                "graph '{graph}': the MCP server only addresses graphs by name in its store"
            ),
            Some("use a plain name (letters, digits, '.', '_', '-')".into()),
        )));
    }
    Ok(())
}

pub(super) fn no_daemon() -> Response {
    error_response(
        None,
        ErrorKind::Unsupported,
        "this server has no store daemon to ask".into(),
        None,
    )
}

pub(super) fn join_error(err: tokio::task::JoinError) -> ErrorResponse {
    error_text(ErrorKind::Internal, format!("tool task failed: {err}"))
}
