//! Tests of the server.

use std::{
    sync::{
        Arc,
        Mutex,
    },
    time::Duration,
};

use context_api::{
    Command,
    ErrorKind,
    Eta,
    Outcome,
    ProgressPhase,
    ProgressSnapshot,
    Request,
    Response,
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
    progress::{
        notification,
        observe,
        progress_message,
    },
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
    let chars = text.chars().count();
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
    assert_eq!(last.total, Some((chars + 1) as f64));
    assert_eq!(last.progress, (chars + 1) as f64);
    assert_eq!(last.message.as_deref(), Some("saving graph"));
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

#[test]
fn messages() {
    let mut snapshot = ProgressSnapshot {
        phase: ProgressPhase::Reading,
        input: Some(1),
        inputs: 5,
        label: Some("chapter-02.txt".into()),
        done: 10,
        total: 100,
        elapsed: Duration::from_secs(3),
        eta: Eta::Remaining(Duration::from_secs(250)),
    };
    assert_eq!(
        progress_message(&snapshot),
        "input 2/5 chapter-02.txt · ETA 4m 10s"
    );
    snapshot.inputs = 1;
    snapshot.eta = Eta::Estimating;
    assert_eq!(
        progress_message(&snapshot),
        "input chapter-02.txt · ETA estimating…"
    );
    snapshot.eta = Eta::Stalled;
    assert_eq!(progress_message(&snapshot), "input chapter-02.txt · ETA ?");
    let token = ProgressToken(NumberOrString::Number(1));
    assert!(notification(&snapshot, &token, Some(10.0), 0.0).is_none());
    snapshot.phase = ProgressPhase::Saving;
    let saving = notification(&snapshot, &token, Some(10.0), 0.0).unwrap();
    assert_eq!((saving.progress, saving.total), (101.0, Some(101.0)));
    assert_eq!(saving.message.as_deref(), Some("saving graph"));
}
