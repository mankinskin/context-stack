use std::{
    sync::mpsc,
    thread,
    time::Duration,
};

use context_api::event::ProgressPhase;

use super::*;

fn progress(phase: ProgressPhase) -> Event {
    Event::Progress {
        request_id: None,
        graph: "g".into(),
        phase,
        elapsed_ms: 0,
        remaining_ms: 0,
        amount: None,
        item: None,
        blocked: None,
    }
}

#[test]
fn newer_progress_cannot_overtake_an_in_flight_delivery() {
    let delivery = Delivery::new(Weak::new(), None, None, 0);
    let _tracing = context_telemetry::test::span("delivery_order");
    let span = Arc::new(tracing::debug_span!("request"));
    let (entered, waiting) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    let paused = Mutex::new(paused);
    let (send, received) = mpsc::channel();
    let observer: Observer = Arc::new(move |event| {
        let Event::Progress { phase, .. } = event else { return };
        if *phase == ProgressPhase::Blocked {
            entered.send(()).unwrap();
            let _ = lock(&paused).recv();
        }
        send.send(*phase).unwrap();
    });
    let _registered = delivery.register(&span, Some(observer), None, Instant::now(), Vec::new(), false, None, None);
    let route = delivery.route(span.id().map(|id| id.into_u64())).unwrap();
    let older = route.revision();
    let newer = route.revision();
    thread::scope(|scope| {
        let resume = resume;
        scope.spawn(|| route.send_progress(older, &progress(ProgressPhase::Blocked), None));
        waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        let serialized = route.progress_delivery.try_lock().is_err();
        let (start, started) = mpsc::channel();
        let route = &route;
        scope.spawn(move || {
            start.send(()).unwrap();
            route.send_progress(newer, &progress(ProgressPhase::Running), None);
        });
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        let overtaking = (!serialized).then(|| received.recv_timeout(Duration::from_secs(2)).ok()).flatten();
        resume.send(()).unwrap();
        assert!(serialized, "a newer revision could overtake the in-flight delivery: {overtaking:?}");
    });
    assert_eq!(
        received.try_iter().collect::<Vec<_>>(),
        [ProgressPhase::Blocked, ProgressPhase::Running],
    );
}

#[test]
fn an_observer_never_gets_an_older_revision_after_a_newer_one() {
    let delivery = Delivery::new(Weak::new(), None, None, 0);
    let _tracing = context_telemetry::test::span("observer_order");
    let span = Arc::new(tracing::debug_span!("request"));
    let _registered = delivery.register(&span, None, None, Instant::now(), Vec::new(), false, None, None);
    let route = delivery.route(span.id().map(|id| id.into_u64())).unwrap();
    let (send, received) = mpsc::channel();
    let observer: Observer = Arc::new(move |event: &Event| {
        if let Event::Progress { phase, .. } = event {
            send.send(*phase).unwrap();
        }
    });
    let older = route.revision();
    let newer = route.revision();
    route.send_progress(newer, &progress(ProgressPhase::Running), Some(&observer));
    route.send_progress(older, &progress(ProgressPhase::Blocked), Some(&observer));
    assert_eq!(received.recv_timeout(Duration::from_secs(2)).unwrap(), ProgressPhase::Running);
    assert!(received.recv_timeout(Duration::from_millis(100)).is_err());
}
