//! Progress notifications of tool calls: one per `progress` event of the
//! daemon, with the times counted by the clock of this process.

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
    ErrorKind,
    EventSink,
    ProgressView,
    Request,
    Response,
    display::progress_text,
    util::sync::lock,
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
/// all of them forward their progress.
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

/// The latest `progress` event of one request, until it is sent.
#[derive(Default)]
struct Observed {
    latest: Option<ProgressView>,
}

/// Execute `request` on `backend` in a blocking task while forwarding its
/// progress through `send` (see [`observe_blocking`]).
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
    let id = request.id;
    observe_blocking(
        move |sink| backend.execute_observed(request, sink),
        token,
        interval,
        send,
    )
    .await
    .unwrap_or_else(|err| {
        error_response(
            id,
            ErrorKind::Internal,
            format!("tool task failed: {err}"),
            None,
        )
    })
}

/// Run `run` in a blocking task, giving it the sink of the daemon's
/// `progress` events, and forward them through `send`. Returns only after
/// the forwarder finished, so `send` is never called afterwards.
pub(super) async fn observe_blocking<T, S, Fut>(
    run: impl FnOnce(EventSink) -> T + Send + 'static,
    token: ProgressToken,
    interval: Duration,
    send: S,
) -> Result<T, tokio::task::JoinError>
where
    T: Send + 'static,
    S: FnMut(ProgressNotificationParam) -> Fut,
    Fut: Future<Output = ()>,
{
    let observed = Arc::new(Mutex::new(Observed::default()));
    let (changed, changes) = tokio::sync::watch::channel(());
    let sink: EventSink = {
        let observed = observed.clone();
        Arc::new(move |event| {
            let Some(view) = ProgressView::new(event, Instant::now()) else {
                return;
            };
            lock(&observed).latest = Some(view);
            changed.send_modify(|_| ());
        })
    };
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let execute = async move {
        let result = tokio::task::spawn_blocking(move || run(sink)).await;
        let _ = stop.send(());
        result
    };
    let forward =
        forward_progress(observed, changes, stopped, token, interval, send);
    let (result, ()) = tokio::join!(execute, forward);
    result
}

/// Send the latest event whenever `changes` signals an update, at most once
/// per `interval` (updates in between are coalesced). On `stop` the latest
/// event is sent once more if it is new, then the function returns.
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
        let view = lock(&observed).latest.take();
        if let Some(view) = view {
            let param = notification(&view, &token, last, Instant::now());
            last = Some(param.progress);
            send(param).await;
            sent_at = Some(tokio::time::Instant::now());
        }
        if stopping {
            return;
        }
    }
}

/// The notification for `view` at `now`: `progress` is the elapsed seconds
/// (milliseconds precision) and `total` elapsed plus remaining, as the
/// daemon computed them; `progress` is kept above `last` as the MCP
/// specification requires.
pub(super) fn notification(
    view: &ProgressView,
    token: &ProgressToken,
    last: Option<f64>,
    now: Instant,
) -> ProgressNotificationParam {
    let elapsed = view.elapsed(now);
    let mut progress = elapsed.as_millis() as f64 / 1000.0;
    if let Some(last) = last
        && progress <= last
    {
        progress = last + 0.001;
    }
    let total = ((elapsed + view.remaining(now)).as_millis() as f64 / 1000.0).max(progress);
    ProgressNotificationParam::new(token.clone(), progress)
        .with_total(total)
        .with_message(progress_text(view, now))
}
