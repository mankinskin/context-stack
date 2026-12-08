//! Progress notifications of tool calls: read progress and waits.

use std::{
    future::Future,
    sync::{
        Arc,
        Mutex,
    },
    time::{
        Duration,
        Instant,
    },
};

use context_api::{
    Command,
    ErrorKind,
    Eta,
    Event,
    EventSink,
    ProgressPhase,
    ProgressSnapshot,
    ProgressTracker,
    Request,
    Response,
    util::{
        sync::lock,
        time::approx,
    },
    wait_text,
};
use rmcp::{
    ErrorData as McpError,
    Peer,
    RoleServer,
    handler::server::common::{
        AsRequestContext,
        FromContextPart,
    },
    model::{
        ProgressNotificationParam,
        ProgressToken,
    },
};

use super::{
    SharedBackend,
    results::error_response,
};

/// Minimum time between two progress notifications of one request.
pub(super) const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// Where the progress of a tool call goes: the client's progress token.
pub(super) struct ProgressTarget {
    pub(super) token: ProgressToken,
    pub(super) peer: Peer<RoleServer>,
}

/// The progress target of a tool call, if the client sent a progress
/// token: a parameter of every tool that sends a graph request, so that
/// all of them forward their waits.
pub(super) struct Progress(pub(super) Option<ProgressTarget>);

impl<C: AsRequestContext> FromContextPart<C> for Progress {
    fn from_context_part(context: &mut C) -> Result<Self, McpError> {
        let context = context.as_request_context();
        Ok(Self(context.meta.get_progress_token().map(|token| {
            ProgressTarget {
                token,
                peer: context.peer.clone(),
            }
        })))
    }
}

/// Commands with read progress.
fn reads(command: &Command) -> bool {
    matches!(command, Command::Read { .. } | Command::Create { .. })
}

/// What the events of one request amount to.
struct Observed {
    tracker: ProgressTracker,
    /// Reads send progress even before their first event.
    reading: bool,
    /// The latest wait, until it is sent.
    wait: Option<String>,
}

/// Execute `request` on `backend` in a blocking task while forwarding its
/// read progress and waits through `send` (see [`forward_progress`]).
/// Returns only after the forwarder finished, so `send` is never called
/// afterwards.
pub(super) async fn observe<S, Fut>(
    backend: SharedBackend,
    request: Request,
    token: ProgressToken,
    interval: Duration,
    send: S,
) -> Response
where
    S: FnMut(ProgressNotificationParam) -> Fut,
    Fut: Future<Output = ()>,
{
    let observed = Arc::new(Mutex::new(Observed {
        tracker: ProgressTracker::new(Instant::now()),
        reading: reads(&request.command),
        wait: None,
    }));
    let (changed, changes) = tokio::sync::watch::channel(());
    let sink: EventSink = {
        let observed = observed.clone();
        Arc::new(move |event| {
            {
                let mut observed = lock(&observed);
                match event {
                    Event::ReadProgress { .. } => {
                        observed.reading = true;
                        observed.tracker.update(event, Instant::now());
                    },
                    Event::Wait { .. } => observed.wait = wait_text(event),
                    Event::WaitEnd { .. } => observed.wait = None,
                    _ => return,
                }
            }
            changed.send_modify(|_| ());
        })
    };
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let id = request.id;
    let execute = async move {
        let response = tokio::task::spawn_blocking(move || {
            backend.execute_observed(request, sink)
        })
        .await
        .unwrap_or_else(|err| {
            error_response(
                id,
                ErrorKind::Internal,
                format!("tool task failed: {err}"),
                None,
            )
        });
        let _ = stop.send(());
        response
    };
    let forward =
        forward_progress(observed, changes, stopped, token, interval, send);
    let (response, ()) = tokio::join!(execute, forward);
    response
}

/// Send the observed state whenever `changes` signals an update, at most
/// once per `interval` (updates in between are coalesced into the latest
/// state). A wait is sent as a message with the number of waits sent so far
/// as its progress (no total); read progress follows, counted after them, so
/// the values only increase. Read progress is sent only when it increased.
/// On `stop` the latest state is sent once more if it is new, then the
/// function returns.
async fn forward_progress<S, Fut>(
    observed: Arc<Mutex<Observed>>,
    mut changes: tokio::sync::watch::Receiver<()>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
    token: ProgressToken,
    interval: Duration,
    mut send: S,
) where
    S: FnMut(ProgressNotificationParam) -> Fut,
    Fut: Future<Output = ()>,
{
    let mut last: Option<f64> = None;
    let mut waits = 0usize;
    let mut sent_at: Option<tokio::time::Instant> = None;
    loop {
        let mut stopping = tokio::select! {
            biased;
            _ = &mut stop => true,
            changed = changes.changed() => changed.is_err(),
        };
        if !stopping && let Some(at) = sent_at {
            tokio::select! {
                biased;
                _ = &mut stop => stopping = true,
                () = tokio::time::sleep_until(at + interval) => {},
            }
        }
        let (wait, snapshot, reading) = {
            let mut observed = lock(&observed);
            (
                observed.wait.take(),
                observed.tracker.snapshot(Instant::now()),
                observed.reading,
            )
        };
        if let Some(text) = wait {
            let param = ProgressNotificationParam::new(
                token.clone(),
                waits as f64,
            )
            .with_message(text);
            waits += 1;
            send(param).await;
            sent_at = Some(tokio::time::Instant::now());
        }
        if reading
            && let Some(param) =
                notification(&snapshot, &token, last, waits as f64)
        {
            last = Some(param.progress);
            send(param).await;
            sent_at = Some(tokio::time::Instant::now());
        }
        if stopping {
            return;
        }
    }
}

/// The notification for `snapshot`, unless its progress is not above
/// `last`. Units are chars plus one final unit for saving the graph, after
/// `offset` units for the waits sent before.
pub(super) fn notification(
    snapshot: &ProgressSnapshot,
    token: &ProgressToken,
    last: Option<f64>,
    offset: f64,
) -> Option<ProgressNotificationParam> {
    let progress = offset
        + match snapshot.phase {
            ProgressPhase::Saving => snapshot.total + 1,
            ProgressPhase::Reading | ProgressPhase::Finishing => snapshot.done,
        } as f64;
    if last.is_some_and(|last| progress <= last) {
        return None;
    }
    Some(
        ProgressNotificationParam::new(token.clone(), progress)
            .with_total(offset + (snapshot.total + 1) as f64)
            .with_message(progress_message(snapshot)),
    )
}

/// `input 2/5 chapter-02.txt · ETA ~4m 10s`, `saving graph` or `finishing`.
pub(super) fn progress_message(snapshot: &ProgressSnapshot) -> String {
    match snapshot.phase {
        ProgressPhase::Saving => "saving graph".into(),
        ProgressPhase::Finishing => "finishing".into(),
        ProgressPhase::Reading => {
            let mut message = String::from("input");
            if snapshot.inputs > 1
                && let Some(input) = snapshot.input
            {
                message += &format!(" {}/{}", input + 1, snapshot.inputs);
            }
            if let Some(label) = &snapshot.label {
                message += " ";
                message += label;
            }
            message += " · ETA ";
            message += &eta_text(snapshot.eta);
            message
        },
    }
}

fn eta_text(eta: Eta) -> String {
    match eta {
        Eta::Estimating => "estimating…".into(),
        Eta::Stalled => "?".into(),
        Eta::Remaining(remaining) => approx(remaining),
    }
}
