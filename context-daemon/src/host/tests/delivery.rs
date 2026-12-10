use context_api::event::{
    Amount,
    ProgressPhase,
    ProgressUnit,
};
use context_api::{
    Control,
    ControlRequest,
};
use context_telemetry::{
    Interest,
    Recorder,
    Signal,
    attach,
};

use super::{
    super::delivery::RequestProgressEvent,
    *,
};

fn observer() -> (ExecOptions, mpsc::Receiver<Event>) {
    let (send, receive) = mpsc::channel();
    let opts = ExecOptions {
        on_event: Some(Arc::new(move |event| { let _ = send.send(event.clone()); })),
        ..Default::default()
    };
    (opts, receive)
}

pub(super) fn next_progress(
    events: &mpsc::Receiver<Event>,
    phase: ProgressPhase,
) -> Event {
    loop {
        let event = events.recv_timeout(Duration::from_secs(1)).expect("a progress event");
        if matches!(&event, Event::Progress { phase: found, .. } if *found == phase) {
            return event;
        }
    }
}

#[test]
fn closed_graph_loads_then_reads_chars_and_saves_bytes() {
    let f = fixture();
    f.create("g");
    f.host.close(Caller::Anonymous, "g", true, false, &ExecOptions::default()).unwrap();
    let bytes = f.host.inner.key("g").unwrap().file_size();
    let (opts, events) = observer();
    let recorder = Arc::new(Recorder::default());
    attach(f.host.span(), Interest::signal::<RequestProgressEvent>(), recorder.clone()).unwrap();
    f.host.execute(Caller::Anonymous, Request::with_id(17, read("g", &["äö€ä".into()])), &opts)
        .into_result().unwrap();
    let events: Vec<_> = events.try_iter().filter(|event| matches!(event, Event::Progress { .. })).collect();
    assert!(matches!(&events[..], [
        Event::Progress { request_id: Some(17), phase: ProgressPhase::Loading, amount: Some(Amount { done: 0, total, unit: ProgressUnit::Bytes }), .. },
        Event::Progress { phase: ProgressPhase::Reading, amount: Some(Amount { done: 0, total: 4, unit: ProgressUnit::Chars }), item: Some(item), .. },
        Event::Progress { phase: ProgressPhase::Saving, amount: Some(Amount { unit: ProgressUnit::Bytes, .. }), .. },
    ] if *total == bytes && item.index == 0 && item.count == 1), "{events:?}");
    let signals = recorder.records();
    let signals: Vec<_> = signals.iter().filter(|record| RequestProgressEvent::decode(record).is_some()).collect();
    assert!(signals.iter().all(|record| record.span.is_some() && record.span != f.host.span().id().map(|id| id.into_u64())));
}

#[test]
fn a_concurrent_request_blocks_on_the_loader_not_itself() {
    let f = fixture();
    f.create("g");
    f.host.close(Caller::Anonymous, "g", true, false, &ExecOptions::default()).unwrap();
    let (loader, events) = observer();
    let record = loader.on_event.clone().unwrap();
    let (release, latch) = mpsc::channel();
    let latch = Mutex::new(latch);
    let loader = ExecOptions {
        on_event: Some(Arc::new(move |event| {
            record(event);
            if matches!(event, Event::Progress { phase: ProgressPhase::Loading, .. }) {
                let _ = latch.lock().unwrap().recv_timeout(TIMEOUT);
            }
        })),
        ..Default::default()
    };
    thread::scope(|scope| {
        let (opts, waiting) = observer();
        let loading = scope.spawn(|| f.host.execute(Caller::Anonymous, Request::with_id(1, search("g")), &loader));
        next_progress(&events, ProgressPhase::Loading);
        let f = &f;
        let query = scope.spawn(move || f.host.execute(Caller::Anonymous, Request::with_id(2, search("g")), &opts));
        let blocked = next_progress(&waiting, ProgressPhase::Blocked);
        release.send(()).unwrap();
        assert!(loading.join().unwrap().is_ok());
        assert!(query.join().unwrap().is_ok());
        assert!(matches!(blocked, Event::Progress { blocked: Some(blocked), .. }
            if blocked.reason == WaitReason::Loading && blocked.holder.as_ref().unwrap().request == Some(1)));
        next_progress(&waiting, ProgressPhase::Running);
        assert!(events.try_iter().all(|event| !matches!(event, Event::Progress { phase: ProgressPhase::Blocked, .. })));
    });
}

#[test]
fn timer_updates_blocked_estimate_without_holding_host_lock() {
    let f = fixture_with_progress(Duration::from_millis(20));
    f.create("g");
    let (entered, sampling) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    let paused = Mutex::new(Some(paused));
    attach(f.host.span(), Interest::signal::<RequestProgressEvent>(), Arc::new(context_telemetry::from_fn(move |record| {
        if record.thread.as_deref() == Some("host-progress")
            && RequestProgressEvent::decode(record).is_some_and(|signal| signal.phase == "blocked")
            && let Some(paused) = paused.lock().unwrap().take()
        {
            let _ = entered.send(());
            let _ = paused.recv_timeout(TIMEOUT);
        }
    }))).unwrap();
    let writer = stepper();
    let (opts, waiting) = observer();
    thread::scope(|scope| {
        let _release = writer.release_on_drop();
        let writing = scope.spawn(|| f.host.execute(Caller::Anonymous, Request::with_id(1, read("g", &["abc".repeat(12)])), &writer.opts()));
        writer.next();
        let f = &f;
        let queued = scope.spawn(move || f.host.execute(Caller::Anonymous, Request::with_id(2, read("g", &["other".into()])), &opts));
        let initial = next_progress(&waiting, ProgressPhase::Blocked);
        f.clock.advance(Duration::from_millis(2));
        sampling.recv_timeout(Duration::from_secs(1)).expect("timer independently sampled a blocked request");
        let (state_read, status) = mpsc::channel();
        scope.spawn(move || { let _ = state_read.send(f.host.graph_status()); });
        let available = status.recv_timeout(Duration::from_millis(100));
        resume.send(()).unwrap();
        assert!(available.is_ok(), "the timer emitted while holding the host mutex");
        let elapsed = |event| match event {
            Event::Progress { elapsed_ms, remaining_ms, .. } => (elapsed_ms, remaining_ms),
            _ => unreachable!(),
        };
        let (start, remaining) = elapsed(initial);
        let later = loop {
            let (elapsed, remaining) = elapsed(next_progress(&waiting, ProgressPhase::Blocked));
            if elapsed > start {
                break remaining;
            }
        };
        assert!(later < remaining, "{later} < {remaining}");
        writer.finish();
        assert!(writing.join().unwrap().is_ok());
        assert!(queued.join().unwrap().is_ok());
        next_progress(&waiting, ProgressPhase::Reading);
    });
}

#[test]
fn hosts_and_graph_routes_are_isolated() {
    let a = fixture();
    let b = a.host.span().in_scope(fixture);
    for f in [&a, &b] {
        f.create("g");
    }
    let (ta, _) = a.tenant("a");
    let (tb, _) = b.tenant("b");
    a.lease(ta, LeaseMode::Shared);
    b.lease(tb, LeaseMode::Shared);
    let (a_sink, a_events) = observer();
    let (b_sink, b_events) = observer();
    a.host.open_channel(ta, a_sink.on_event.unwrap()).unwrap();
    b.host.open_channel(tb, b_sink.on_event.unwrap()).unwrap();
    assert_eq!(
        b.run(Caller::Tenant(ta), search("g")).unwrap_err().kind,
        ErrorKind::UnknownTenant,
    );
    b.host.execute(Caller::Tenant(tb), Request::with_id(7, read("g", &["xyz".into()])), &ExecOptions::default())
        .into_result().unwrap();
    assert!(matches!(next_progress(&b_events, ProgressPhase::Reading), Event::Progress { request_id: Some(7), .. }));
    while !matches!(b_events.recv_timeout(TIMEOUT).unwrap(), Event::Saved { .. }) {}
    let path = a.host.inner.key("g").unwrap().location.path;
    b.host.span().in_scope(|| context_telemetry::emit!(crate::host::GraphSaved {
        graph: "g".to_owned(),
        path: path.to_str().map(str::to_owned),
        generation: 1,
    }));
    assert!(a_events.recv_timeout(Duration::from_millis(40)).is_err());
}

#[test]
fn open_and_close_controls_preserve_event_ids() {
    let f = fixture();
    f.create("g");
    f.host.close(Caller::Anonymous, "g", true, false, &ExecOptions::default()).unwrap();
    let (tenant, _) = f.tenant("controls");
    let (opts, events) = observer();
    let caller = Caller::Tenant(tenant);
    let open = Control::Lease { graph: "g".into(), mode: LeaseMode::Shared, wait_ms: None, ttl_ms: None };
    f.host.control(caller, ControlRequest { id: Some(21), control: open }, &opts)
        .into_result().unwrap();
    assert!(matches!(next_progress(&events, ProgressPhase::Loading), Event::Progress { request_id: Some(21), .. }));
    f.run(caller, Command::Read {
        graph: "g".into(),
        inputs: vec![Input::Text { text: "xyz".into(), label: None }],
        split: Split::None,
        create: false,
        save: SavePolicy::Defer,
        steps: false,
    }).unwrap();
    let close = Control::Close { graph: "g".into(), save: true, wait_ms: None, force: false };
    f.host.control(caller, ControlRequest { id: Some(22), control: close }, &opts)
        .into_result().unwrap();
    assert!(matches!(next_progress(&events, ProgressPhase::Saving), Event::Progress { request_id: Some(22), .. }));
}

#[test]
fn closing_a_clean_graph_with_save_does_not_report_saving() {
    let f = fixture();
    f.create("g");
    let (opts, events) = observer();
    let close = Control::Close { graph: "g".into(), save: true, wait_ms: None, force: false };
    let reply = f.host.control(Caller::Anonymous, ControlRequest { id: Some(23), control: close }, &opts)
        .into_result().unwrap();
    assert!(matches!(reply, ControlReply::Closed { saved: None, .. }));
    let phases: Vec<_> = events.try_iter().filter_map(|event| match event {
        Event::Progress { phase, .. } => Some(phase),
        _ => None,
    }).collect();
    assert_eq!(phases, [ProgressPhase::Running]);
}

#[test]
fn a_blocked_subscriber_cannot_stall_read_or_query() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = HostConfig::this_process();
    let (entered, slow) = mpsc::channel();
    let (lagged, skipped) = mpsc::channel();
    let (release, paused) = mpsc::channel();
    let paused = Mutex::new(Some(paused));
    config.events = Some(Arc::new(move |event| {
        if let Event::Lagged { skipped } = event {
            let _ = lagged.send(*skipped);
        }
        if matches!(event, Event::ReadProgress { .. })
            && let Some(paused) = paused.lock().unwrap().take()
        {
            let _ = entered.send(());
            let _ = paused.recv_timeout(TIMEOUT);
        }
    }));
    let host = Host::new(GraphsConfig::new(dir.path()), config);
    host.execute(Caller::Anonymous, Request::new(Command::New { graph: "g".into(), overwrite: false }), &ExecOptions::default())
        .into_result().unwrap();
    thread::scope(|scope| {
            let (read_done, finished) = mpsc::channel();
        let host = &host;
        scope.spawn(move || {
            let command = read_many();
            let _ = read_done.send(host.execute(Caller::Anonymous, Request::new(command), &ExecOptions::default()));
        });
        slow.recv_timeout(TIMEOUT).unwrap();
        let read = finished.recv_timeout(Duration::from_millis(500));
        let (query_done, queried) = mpsc::channel();
        scope.spawn(move || {
            let _ = query_done.send(host.execute(Caller::Anonymous, Request::new(search("g")), &ExecOptions::default()));
        });
        let query = queried.recv_timeout(Duration::from_millis(500));
        release.send(()).unwrap();
        assert!(read.expect("slow subscriber blocked the read").is_ok());
        assert!(query.expect("slow subscriber blocked the query").is_ok());
        assert!(skipped.recv_timeout(TIMEOUT).is_ok_and(|skipped| skipped > 0));
    });
}

fn read_many() -> Command {
    read("g", &(0..80).map(|_| "abc".into()).collect::<Vec<_>>())
}

#[test]
fn dropping_the_last_host_joins_its_timer() {
    let f = fixture();
    let exited = Arc::new(AtomicBool::new(false));
    let mark = exited.clone();
    attach(f.host.span(), Interest::all(), Arc::new(context_telemetry::from_fn(move |record| {
        if record.kind == context_telemetry::RecordKind::Exit
            && record.thread.as_deref() == Some("host-progress")
        {
            thread::sleep(Duration::from_millis(25));
            mark.store(true, Ordering::Release);
        }
    }))).unwrap();
    drop(f.host);
    assert!(exited.load(Ordering::Acquire));
}
