use context_api::{
    event::ProgressPhase,
    ObserveToken,
};

use super::{
    delivery::next_progress,
    *,
};

const A: &str = "aaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbb";
const GUESSED: &str = "1234567890123456";

fn token(text: &str) -> ObserveToken {
    ObserveToken::parse(text).unwrap()
}

fn queue() -> (EventSink, mpsc::Receiver<Event>) {
    let (send, receive) = mpsc::channel();
    (Arc::new(move |event: &Event| { let _ = send.send(event.clone()); }), receive)
}

fn tagged(text: &str) -> ExecOptions {
    ExecOptions { observe: Some(token(text)), ..Default::default() }
}

fn progress_graphs(events: &mpsc::Receiver<Event>) -> Vec<(Option<u64>, String)> {
    events.try_iter().filter_map(|event| match event {
        Event::Progress { request_id, graph, .. } => Some((request_id, graph)),
        _ => None,
    }).collect()
}

fn read_text(
    f: &Fixture,
    id: u64,
    graph: &str,
    opts: &ExecOptions,
) {
    f.host.execute(Caller::Anonymous, Request::with_id(id, read(graph, &["abcabd".into()])), opts)
        .into_result().unwrap();
}

#[test]
fn an_anonymous_requests_progress_reaches_only_its_observer() {
    let f = fixture();
    f.create("g");
    f.create("h");
    let (a, a_events) = queue();
    let (b, b_events) = queue();
    let (guess, guessed) = queue();
    let _a = f.host.observe_request(token(A), a).unwrap();
    let _b = f.host.observe_request(token(B), b).unwrap();
    let _guess = f.host.observe_request(token(GUESSED), guess).unwrap();

    // Two callers choose the same wire id; the tokens tell the requests apart.
    thread::scope(|scope| {
        let f = &f;
        scope.spawn(move || read_text(f, 7, "g", &tagged(A)));
        scope.spawn(move || read_text(f, 7, "h", &tagged(B)));
    });
    next_progress(&a_events, ProgressPhase::Reading);
    next_progress(&b_events, ProgressPhase::Reading);
    thread::sleep(Duration::from_millis(100));
    assert!(progress_graphs(&a_events).iter().all(|(id, graph)| *id == Some(7) && graph == "g"));
    assert!(progress_graphs(&b_events).iter().all(|(id, graph)| *id == Some(7) && graph == "h"));
    assert!(guessed.try_recv().is_err(), "a guessed token received another caller's progress");

    // Without a token, or with one nobody observes, nobody sees the request.
    read_text(&f, 7, "g", &ExecOptions::default());
    read_text(&f, 7, "g", &tagged("cccccccccccccccc"));
    thread::sleep(Duration::from_millis(100));
    assert!(guessed.try_recv().is_err() && progress_graphs(&a_events).is_empty());
}

#[test]
fn an_observed_requests_progress_skips_the_tenants_channel() {
    let f = fixture();
    f.create("g");
    let (tenant, _) = f.tenant("owner");
    let (channel, channel_events) = queue();
    f.host.open_channel(tenant, channel).unwrap();
    let (a, a_events) = queue();
    let _a = f.host.observe_request(token(A), a).unwrap();

    f.host.execute(Caller::Tenant(tenant), Request::with_id(3, read("g", &["xyz".into()])), &tagged(A))
        .into_result().unwrap();
    next_progress(&a_events, ProgressPhase::Reading);
    thread::sleep(Duration::from_millis(100));
    assert!(progress_graphs(&channel_events).is_empty());

    f.host.execute(Caller::Tenant(tenant), Request::with_id(4, read("g", &["xyz".into()])), &ExecOptions::default())
        .into_result().unwrap();
    next_progress(&channel_events, ProgressPhase::Reading);
}

#[test]
fn observers_end_with_the_request_or_the_subscriber() {
    let f = fixture();
    f.create("g");
    let (a, _a_events) = queue();
    let first = f.host.observe_request(token(A), a).unwrap();
    let (again, _) = queue();
    let error = f.host.observe_request(token(A), again).err().expect("a token is taken once");
    assert!(matches!(error, ApiError::InvalidInput(_)), "{error:?}");

    // The request's end frees the token while the first observer lives.
    read_text(&f, 1, "g", &tagged(A));
    assert!(!first.is_live(), "the finished request left its observer live");
    let (second, _) = queue();
    f.host.observe_request(token(A), second).expect("the finished request freed its token");
    drop(first);

    // A dropped observer frees its token and gets nothing more.
    let (third, third_events) = queue();
    drop(f.host.observe_request(token(B), third).unwrap());
    let (reuse, reuse_events) = queue();
    let _reuse = f.host.observe_request(token(B), reuse).expect("the dropped observer freed its token");
    read_text(&f, 3, "g", &tagged(B));
    next_progress(&reuse_events, ProgressPhase::Reading);
    thread::sleep(Duration::from_millis(100));
    assert!(third_events.try_recv().is_err());
}

#[test]
fn a_subscriber_that_arrives_late_gets_the_next_timer_event() {
    let f = fixture_with_progress(Duration::from_millis(20));
    f.create("g");
    let writer = stepper(&f.host);
    let opts = ExecOptions { observe: Some(token(A)), ..writer.opts() };
    thread::scope(|scope| {
        let _release = writer.release_on_drop();
        let f = &f;
        let writing = scope.spawn(move || {
            f.host.execute(Caller::Anonymous, Request::with_id(1, read("g", &["abc".repeat(12)])), &opts)
        });
        writer.next();
        let (a, a_events) = queue();
        let _a = f.host.observe_request(token(A), a).unwrap();
        next_progress(&a_events, ProgressPhase::Reading);
        writer.finish();
        assert!(writing.join().unwrap().is_ok());
    });
}

fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").map_or(0, Iterator::count)
}

#[test]
fn observers_start_no_threads_and_are_capped() {
    let f = fixture();
    let before = threads();
    let mut held = Vec::new();
    for n in 0..1024 {
        let (sink, _) = queue();
        held.push(f.host.observe_request(token(&format!("capped-token-{n:05}")), sink).unwrap());
    }
    // Other tests start threads too; one per observer would add 1000.
    assert!(threads() < before + 300, "{} threads after {before}", threads());
    let (sink, _) = queue();
    let error = f.host.observe_request(token(A), sink).err().expect("the host-wide cap");
    assert!(matches!(error, ApiError::InvalidInput(_)), "{error:?}");
    held.pop();
    let (sink, _) = queue();
    f.host.observe_request(token(A), sink).expect("a dropped observer frees a place");
}
