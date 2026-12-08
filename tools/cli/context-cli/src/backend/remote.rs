use context_api::{
    Backend,
    Command,
    Request,
    Response,
    client::RemoteBackend,
    plan_read,
    types::{
        Input,
        Split,
    },
    unique_request_id,
};

use super::STREAM_THRESHOLD;
use crate::progress::ProgressDisplay;

/// Run a command on a remote backend as one request. A `read` whose texts
/// together are larger than [`STREAM_THRESHOLD`] is sent with a framed
/// body to the read route (the texts streamed, not JSON-encoded), anything
/// else through `/v1/execute`.
///
/// With a `display`, a mutating command runs under a fresh request id
/// whose progress and wait events are shown; a failed event subscription
/// is reported in `warnings` (the command still runs). The response
/// carries the caller's id.
pub fn execute_remote(
    remote: &RemoteBackend,
    request: Request,
    display: Option<&ProgressDisplay>,
    warnings: &mut Vec<String>,
) -> Response {
    execute_remote_with(remote, request, STREAM_THRESHOLD, display, warnings)
}

/// The text inputs and split of a reading command.
pub(crate) fn read_inputs(command: &Command) -> Option<(&[Input], Split)> {
    match command {
        Command::Read { inputs, split, .. } | Command::Create { inputs, split, .. } =>
            Some((inputs, *split)),
        _ => None,
    }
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
) -> Response {
    if framed(&request.command, threshold) {
        remote.read_framed(&request)
    } else {
        remote.execute(request)
    }
}

pub(super) fn execute_remote_with(
    remote: &RemoteBackend,
    request: Request,
    threshold: usize,
    display: Option<&ProgressDisplay>,
    warnings: &mut Vec<String>,
) -> Response {
    let (Some(display), Some(graph), true) = (
        display,
        request.command.graph(),
        request.command.is_mutation(),
    ) else {
        return send(remote, request, threshold);
    };
    let plan = read_inputs(&request.command)
        .and_then(|(inputs, split)| plan_read(inputs, split))
        .unwrap_or_default();
    let graph = graph.to_string();
    let Request { id, command } = request;
    let wire = unique_request_id();
    let sink = display.sink();
    let watcher = remote
        .watch_request(&graph, wire, move |event| sink(&event))
        .map_err(|err| warnings.push(err.message))
        .ok();
    let mut response = send(
        remote,
        Request {
            id: Some(wire),
            command,
        },
        threshold,
    );
    drop(watcher);
    if response.is_ok() {
        display.reconcile(plan.len(), plan.total_chars());
    }
    response.id = id;
    response
}
