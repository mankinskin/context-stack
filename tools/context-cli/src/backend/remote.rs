use context_api::{
    Command,
    Request,
    Response,
    client::RemoteBackend,
    types::Input,
    ObserveToken,
};

use super::STREAM_THRESHOLD;
use crate::progress::ProgressDisplay;

/// Run a command on a remote backend as one request. A `read` whose texts
/// together are larger than [`STREAM_THRESHOLD`] is sent with a framed
/// body to the read route (the texts streamed, not JSON-encoded), anything
/// else through `/v1/execute`.
///
/// With a `display`, a mutating command carries a fresh observe token whose
/// `progress` events are shown (the daemon sends them to this subscriber
/// only, whatever the request id); a failed event subscription is reported
/// in `warnings` (the command still runs).
pub fn execute_remote(
    remote: &RemoteBackend,
    request: Request,
    display: Option<&ProgressDisplay>,
    warnings: &mut Vec<String>,
) -> Response {
    execute_remote_with(remote, request, STREAM_THRESHOLD, display, warnings)
}

/// Whether `command` is a `read` of texts larger than `threshold` bytes
/// together, sent with a framed body.
fn framed(
    command: &Command,
    threshold: usize,
) -> bool {
    let Command::Read {
        inputs,
        steps: false,
        ..
    } = command
    else {
        return false;
    };
    let mut bytes = 0;
    for input in inputs {
        match input {
            Input::Text { text, .. } => bytes += text.len(),
            Input::File { .. } => return false,
        }
    }
    bytes > threshold
}

fn send(
    remote: &RemoteBackend,
    request: Request,
    threshold: usize,
    observe: Option<&ObserveToken>,
) -> Response {
    if framed(&request.command, threshold) {
        remote.read_framed_with(&request, observe)
    } else {
        remote.execute_with(request, observe)
    }
}

pub(super) fn execute_remote_with(
    remote: &RemoteBackend,
    request: Request,
    threshold: usize,
    display: Option<&ProgressDisplay>,
    warnings: &mut Vec<String>,
) -> Response {
    let (Some(display), true) = (display, request.command.graph().is_some() && request.command.is_mutation()) else {
        return send(remote, request, threshold, None);
    };
    let token = ObserveToken::generate();
    let sink = display.sink();
    let watcher = remote
        .watch_request(&token, move |event| sink(&event))
        .map_err(|err| warnings.push(err.message))
        .ok();
    let response = send(remote, request, threshold, Some(&token));
    drop(watcher);
    response
}
