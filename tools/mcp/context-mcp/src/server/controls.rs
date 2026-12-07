//! The lease, close and daemon controls behind their tools.

use context_api::{
    Control,
    ErrorKind,
    ErrorResponse,
    Outcome,
    Response,
};
use rmcp::model::{
    CallToolResult,
    ContentBlock,
};

use super::{
    ContextServer,
    results::{
        error_text,
        join_error,
        no_daemon,
    },
};

impl ContextServer {
    /// A lease or close control of this server's tenant.
    pub(super) async fn control_call(
        &self,
        control: Control,
    ) -> CallToolResult {
        let Some(controls) = self.controls.clone() else {
            return self.result(no_daemon());
        };
        let result =
            tokio::task::spawn_blocking(move || controls.control(control))
                .await;
        let result = result.map_err(join_error).and_then(|r| r).and_then(
            |reply| {
                serde_json::to_value(&reply)
                    .map(|reply| serde_json::json!({ "ok": reply }))
                    .map_err(|err| {
                        error_text(ErrorKind::Internal, err.to_string())
                    })
            },
        );
        self.control_result(result)
    }

    /// The JSON of a control (`{"ok": …}`), or its error with hints.
    pub(super) fn control_result(
        &self,
        result: Result<serde_json::Value, ErrorResponse>,
    ) -> CallToolResult {
        match result {
            Ok(value) => {
                let mut content = vec![ContentBlock::text(value.to_string())];
                if let Some(controls) = &self.controls {
                    content.extend(controls.take_notes().into_iter().map(
                        |note| ContentBlock::text(format!("note: {note}")),
                    ));
                }
                CallToolResult::success(content)
            },
            Err(error) => self.result(Response {
                id: None,
                outcome: Outcome::Error(error),
            }),
        }
    }
}
