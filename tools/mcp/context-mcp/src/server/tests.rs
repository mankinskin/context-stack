//! Tests of the server.

use std::{
    sync::{
        Arc,
        Mutex,
    },
    time::Duration,
};

use context_api::{
    Backend,
    Command,
    CommandResult,
    ErrorKind,
    Event,
    EventSink,
    Outcome,
    Request,
    Response,
    WaitHolder,
    WaitReason,
    event::{
        Blocked,
        ProgressPhase,
    },
    types::SavePolicy,
};
use rmcp::model::{
    NumberOrString,
    ProgressToken,
};

use super::{
    ContextServer,
    SharedBackend,
    files::text_inputs,
    progress::observe,
    results::error_text,
};
use crate::McpConfig;

fn read(text: &str) -> Request {
    Request::new(Command::Read {
        graph: "g".into(),
        inputs: text_inputs(vec![text.into()]).collect(),
        split: Default::default(),
        create: true,
        save: SavePolicy::Auto,
        steps: false,
    })
}

#[tokio::test]
async fn observe_forwards_progress_before_returning() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = context_daemon::GraphsConfig::new(dir.path());
    config.keep_open = true;
    context_telemetry::test::init();
    let host = context_daemon::Host::new(config, context_daemon::HostConfig::this_process());
    let backend: SharedBackend = Arc::new(host.backend(context_daemon::Caller::Anonymous));
    let text = "the quick brown fox jumps over the lazy dog. ".repeat(100);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let recorder = sent.clone();
    let token = ProgressToken(NumberOrString::Number(7));
    let response = observe(
        backend,
        read(&text),
        token.clone(),
        Duration::from_millis(10),
        move |param| {
            let recorder = recorder.clone();
            // A slow client: sends must still finish before the result.
            async move {
                tokio::time::sleep(Duration::from_millis(30)).await;
                recorder.lock().unwrap().push(param);
            }
        },
    )
    .await;
    assert!(response.is_ok(), "{response:?}");
    assert_eq!(response.id, None);
    let count = sent.lock().unwrap().len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), count, "no notification after the result");
    assert!(!sent.is_empty());
    for pair in sent.windows(2) {
        assert!(pair[0].progress < pair[1].progress, "{sent:?}");
    }
    let last = sent.last().unwrap();
    assert_eq!(last.progress_token, token);
    assert!(last.total.unwrap() >= last.progress, "{last:?}");
    assert!(last.message.as_deref().is_some_and(|message| message.contains(" g")), "{last:?}");
}

/// A tool-specific hint replaces `hints[0]` (and `hint` is left out of
/// the result) when the error has hints, else it is the `hint`.
#[test]
fn a_rewritten_hint_is_not_repeated_beside_hints() {
    let dir = tempfile::tempdir().unwrap();
    context_telemetry::test::init();
    let host = context_daemon::Host::new(
        context_daemon::GraphsConfig::new(dir.path()),
        context_daemon::HostConfig::this_process(),
    );
    let backend: SharedBackend = Arc::new(host.backend(context_daemon::Caller::Anonymous));
    let server = ContextServer::with_backend(backend, McpConfig::new(dir.path()));
    let missing = |hints: Vec<String>| {
        let mut error = error_text(ErrorKind::NotFound, "graph 'g' not found".into());
        error.hint = hints.first().cloned();
        error.hints = hints;
        Response {
            id: None,
            outcome: Outcome::Error(error),
        }
    };
    let text = |response: Response| {
        let result = server.result(response);
        let content = serde_json::to_value(&result.content[0]).unwrap();
        serde_json::from_str::<serde_json::Value>(content["text"].as_str().unwrap()).unwrap()["error"].clone()
    };
    let mut with_hints = missing(vec!["cli hint".into(), "second".into()]);
    server.rewrite_hint(&mut with_hints);
    let error = text(with_hints);
    assert!(error.get("hint").is_none(), "{error}");
    assert!(error["hints"][0].as_str().unwrap().contains("context_create_graph"), "{error}");
    assert_eq!(error["hints"][1], "second");

    let mut without = missing(Vec::new());
    server.rewrite_hint(&mut without);
    let error = text(without);
    assert!(error["hint"].as_str().unwrap().contains("context_create_graph"), "{error}");
    assert!(error.get("hints").is_none(), "{error}");
}

/// Plays `events` (with a pause after each) as the progress of one request.
struct Scripted(Vec<Event>);

impl Backend for Scripted {
    fn execute(
        &self,
        _request: Request,
    ) -> Response {
        Response::from_result(None, Ok(CommandResult::Deleted { graph: "g".into() }))
    }

    fn execute_observed(
        &self,
        request: Request,
        on_event: EventSink,
    ) -> Response {
        for event in &self.0 {
            on_event(event);
            std::thread::sleep(Duration::from_millis(30));
        }
        self.execute(request)
    }
}

fn progress(
    phase: ProgressPhase,
    elapsed_ms: u64,
    remaining_ms: u64,
    blocked: Option<Blocked>,
) -> Event {
    Event::Progress {
        request_id: Some(1),
        graph: "g".into(),
        phase,
        elapsed_ms,
        remaining_ms,
        amount: None,
        item: None,
        blocked,
    }
}

/// A read queued behind a writer reports `blocked` until the writer ends;
/// `progress` strictly increases (even for events with the same elapsed
/// time) and `total` is never below it.
#[tokio::test]
async fn a_blocked_read_says_blocked_until_the_writer_ends() {
    let holder = WaitHolder {
        tenant: Some("chat-2".into()),
        ..WaitHolder::default()
    };
    let blocked = |position| Blocked {
        reason: WaitReason::WriterQueue,
        holder: Some(holder.clone()),
        position,
    };
    let events = vec![
        progress(ProgressPhase::Blocked, 1_000, 40_500, Some(blocked(1))),
        progress(ProgressPhase::Blocked, 1_000, 40_500, Some(blocked(1))),
        progress(ProgressPhase::Blocked, 2_000, 30_500, Some(blocked(0))),
        progress(ProgressPhase::Running, 3_000, 20_500, None),
    ];
    let backend: SharedBackend = Arc::new(Scripted(events));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let recorder = sent.clone();
    let token = ProgressToken(NumberOrString::Number(7));
    let response = observe(backend, read("x"), token.clone(), Duration::from_millis(5), move |param| {
        recorder.lock().unwrap().push(param);
        async {}
    })
    .await;
    assert!(response.is_ok(), "{response:?}");
    let sent = sent.lock().unwrap();
    let messages: Vec<_> = sent.iter().map(|param| param.message.clone().unwrap()).collect();
    assert_eq!(messages.len(), 4, "{messages:?}");
    for message in &messages[..3] {
        assert!(message.starts_with("blocked on g: write by client:chat-2"), "{message}");
    }
    assert!(messages[3].starts_with("running on g"), "{messages:?}");
    assert!(sent.iter().all(|param| param.progress_token == token));
    for pair in sent.windows(2) {
        assert!(pair[0].progress < pair[1].progress, "{sent:?}");
    }
    for param in sent.iter() {
        assert!(param.total.unwrap() >= param.progress, "{param:?}");
    }
    assert!(sent[0].progress >= 1.0 && sent[0].total.unwrap() >= 41.5, "{:?}", sent[0]);
}

/// The message is the text the CLI draws for the event (`progress_text`).
#[test]
fn the_message_is_the_text_of_the_event() {
    let now = std::time::Instant::now();
    let holder = WaitHolder {
        tenant: Some("chat-2".into()),
        ..WaitHolder::default()
    };
    let blocked = Blocked {
        reason: WaitReason::WriterQueue,
        holder: Some(holder),
        position: 1,
    };
    let event = progress(ProgressPhase::Blocked, 0, 41_500, Some(blocked));
    let view = context_api::ProgressView::new(&event, now).unwrap();
    let param = super::progress::notification(&view, &ProgressToken(NumberOrString::Number(1)), None, now);
    assert_eq!(param.message.unwrap(), "blocked on g: write by client:chat-2 · 1 ahead · 41s left");
    // Events with the same elapsed time still increase `progress`.
    let again = super::progress::notification(&view, &ProgressToken(NumberOrString::Number(1)), Some(0.0), now);
    let next = super::progress::notification(&view, &ProgressToken(NumberOrString::Number(1)), Some(again.progress), now);
    assert!(next.progress > again.progress && next.total.unwrap() >= next.progress);
}
