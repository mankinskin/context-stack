//! The lease, close and daemon controls behind their tools.

use std::sync::Arc;

use context_api::{
    Control,
    ErrorKind,
    ErrorResponse,
    Event,
    Outcome,
    Response,
    event::ProgressPhase,
};
use rmcp::model::{
    CallToolResult,
    ContentBlock,
    ProgressNotificationParam,
};

use super::{
    ContextServer,
    progress::Progress,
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
        progress: Progress,
    ) -> CallToolResult {
        let Some(controls) = self.controls.clone() else {
            return self.result(no_daemon());
        };
        let result = if let Some(target) = progress.0 {
            let (events, mut queued) = tokio::sync::mpsc::channel(16);
            let call = tokio::task::spawn_blocking(move || {
                controls.control_observed(control, Arc::new(move |event| {
                    if let Event::Progress { phase, elapsed_ms, remaining_ms, .. } = event {
                        let _ = events.try_send((*phase, *elapsed_ms, *remaining_ms));
                    }
                }))
            });
            let forward = async {
                while let Some((phase, elapsed, remaining)) = queued.recv().await {
                    let message = match phase {
                        ProgressPhase::Starting => "starting",
                        ProgressPhase::Blocked => "blocked",
                        ProgressPhase::Loading => "loading graph",
                        ProgressPhase::Reading => "reading",
                        ProgressPhase::Running => "running",
                        ProgressPhase::Saving => "saving graph",
                    };
                    let notification = ProgressNotificationParam::new(target.token.clone(), elapsed as f64)
                        .with_total(elapsed.saturating_add(remaining) as f64)
                        .with_message(message);
                    let _ = target.peer.notify_progress(notification).await;
                }
            };
            tokio::join!(call, forward).0
        } else {
            tokio::task::spawn_blocking(move || controls.control(control)).await
        };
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
