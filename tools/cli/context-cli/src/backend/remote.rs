use context_api::{
    Backend,
    Command,
    CommandResult,
    Outcome,
    Request,
    Response,
    client::{
        EventWatcher,
        RemoteBackend,
    },
    plan_read,
    types::{
        Input,
        ReadReport,
        Split,
    },
    unique_request_id,
};

use super::STREAM_THRESHOLD;
use crate::progress::ProgressDisplay;

/// Run a command on a remote backend. A `read` with texts larger than
/// [`STREAM_THRESHOLD`] sends each of them through the streamed read
/// route (consecutive small inputs together through `/v1/execute`), in
/// order, and merges the reports into one.
///
/// With a `display`, every group runs under its own fresh request id
/// whose progress events are mapped onto the whole read; a failed event
/// subscription is reported in `warnings` (the command still runs). The
/// response carries the caller's id.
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

/// Watch the progress of request `wire` on `graph` as a group starting
/// at item `items` and char `chars` of the read.
fn watch_group(
    remote: &RemoteBackend,
    graph: &str,
    wire: u64,
    display: &ProgressDisplay,
    (items, chars): (usize, usize),
    warnings: &mut Vec<String>,
) -> Option<EventWatcher> {
    let sink = display.offset_sink(items, chars);
    remote
        .watch_request(graph, wire, move |event| sink(&event))
        .map_err(|err| {
            if !warnings.contains(&err.message) {
                warnings.push(err.message);
            }
        })
        .ok()
}

pub(super) fn execute_remote_with(
    remote: &RemoteBackend,
    request: Request,
    threshold: usize,
    display: Option<&ProgressDisplay>,
    warnings: &mut Vec<String>,
) -> Response {
    let id = request.id;
    let large = |input: &Input| matches!(input, Input::Text { text, .. } if text.len() > threshold);
    let Command::Read {
        graph,
        inputs,
        split,
        create,
        save,
        steps: false,
    } = &request.command
    else {
        return execute_single(remote, request, display, warnings);
    };
    if !inputs.iter().any(large) {
        return execute_single(remote, request, display, warnings);
    }
    let mut merged: Option<ReadReport> = None;
    let mut batch: Vec<Input> = Vec::new();
    let mut groups: Vec<Vec<Input>> = Vec::new();
    for input in inputs {
        if large(input) {
            if !batch.is_empty() {
                groups.push(std::mem::take(&mut batch));
            }
            groups.push(vec![input.clone()]);
        } else {
            batch.push(input.clone());
        }
    }
    if !batch.is_empty() {
        groups.push(batch);
    }
    // Items and chars of the groups before the current one.
    let mut offset = (0, 0);
    for group in groups {
        let wire = display.map(|_| unique_request_id());
        let watcher = display.zip(wire).and_then(|(display, wire)| {
            watch_group(remote, graph, wire, display, offset, warnings)
        });
        let group_plan = plan_read(&group, *split).unwrap_or_default();
        let response = match group.as_slice() {
            [Input::Text { text, label }] if text.len() > threshold =>
                remote.read_text(graph, label.as_deref(), text, *split, *create, wire),
            _ => remote.execute(Request {
                id: wire.or(id),
                command: Command::Read {
                    graph: graph.clone(),
                    inputs: group,
                    split: *split,
                    create: *create,
                    save: *save,
                    steps: false,
                },
            }),
        };
        // Late events of a finished group are never mapped onto the next.
        drop(watcher);
        let report = match response.outcome {
            Outcome::Ok(CommandResult::Read(report)) => report,
            outcome => return Response { id, outcome },
        };
        offset = (offset.0 + group_plan.len(), offset.1 + group_plan.total_chars());
        if let Some(display) = display {
            display.reconcile(offset.0, offset.1);
        }
        merged = Some(match merged {
            None => report,
            Some(mut merged) => {
                merged.inputs.extend(report.inputs);
                merged.skipped.extend(report.skipped);
                merged.vertex_count_after = report.vertex_count_after;
                merged.saved = report.saved;
                merged
            },
        });
    }
    Response {
        id,
        outcome: Outcome::Ok(CommandResult::Read(
            merged.expect("at least one large input"),
        )),
    }
}

/// One request through `/v1/execute`; with a `display` and a mutating
/// command under a fresh id whose progress and waits are shown.
fn execute_single(
    remote: &RemoteBackend,
    request: Request,
    display: Option<&ProgressDisplay>,
    warnings: &mut Vec<String>,
) -> Response {
    let (Some(display), Some(graph), true) = (
        display,
        request.command.graph(),
        request.command.is_mutation(),
    ) else {
        return remote.execute(request);
    };
    let plan = read_inputs(&request.command)
        .and_then(|(inputs, split)| plan_read(inputs, split))
        .unwrap_or_default();
    let graph = graph.to_string();
    let Request { id, command } = request;
    let wire = unique_request_id();
    let watcher = watch_group(remote, &graph, wire, display, (0, 0), warnings);
    let mut response = remote.execute(Request {
        id: Some(wire),
        command,
    });
    drop(watcher);
    if response.is_ok() {
        display.reconcile(plan.len(), plan.total_chars());
    }
    response.id = id;
    response
}
