use context_read::{
    Commit,
    ReadSequence,
    ReadSet,
    ReadStep,
    StepKind,
};
use context_telemetry::{
    emit,
    spawn_in,
};

use super::{
    super::{
        access::Access,
        admission::Admitted,
        request::RequestRun,
        state::{
            GraphKey,
            ModelKey,
        },
    },
    *,
};
use crate::work::{
    Event as WorkEvent,
    Fixed,
    Kind,
    Models,
    Phase,
    Work,
    WorkContext,
};

const CHARS: usize = 200;

fn admit_read(
    f: &Fixture,
    key: &GraphKey,
    tenant: Option<TenantId>,
    request: &Request,
    opts: &ExecOptions,
) -> Admitted {
    f.host.inner.queue_write(
        AdmitRequest {
            key,
            tenant,
            access: Access::Write,
            work: Work::for_command_with_context(&request.command, WorkContext::default()),
            lease: None,
            request: request.id,
        },
        opts,
    ).unwrap()
}

fn step(done: usize) {
    emit!(ReadStep {
        sequence: 0,
        kind: StepKind::Forward(done),
        commit: Commit::NewRoot,
        width: done,
        root: done,
        dissolved: 0,
        discarded: 0,
        stabilized: 0,
    });
}

fn begin() {
    emit!(ReadSet { sequences: 1, chars: CHARS });
    emit!(ReadSequence { sequence: 0, chars: CHARS });
}

#[test]
fn signals_do_not_take_the_host_lock() {
    let f = fixture();
    let inner = &f.host.inner;
    let key = inner.key("a").unwrap();
    let (tenant, _) = f.tenant("reader");
    let opts = ExecOptions::default();
    let request = Request::with_id(1, read("a", &["a".repeat(CHARS)]));
    let admitted = admit_read(&f, &key, Some(tenant), &request, &opts);
    let _guard = RunGuard::new(inner, &key, &admitted, Some(tenant));
    let span = inner.request_span(
        &RequestRun { key: &key, admitted: &admitted, tenant: Some(tenant), request: request.id, opts: &opts },
        &request,
    ).unwrap();
    let (legacy_tx, legacy_rx) = mpsc::channel();
    // Open after creating the span: the legacy sink must see new channels.
    f.host.open_channel(tenant, Arc::new(move |event| {
        if let Event::ReadProgress { chars, .. } = event {
            legacy_tx.send(*chars).unwrap();
        }
    })).unwrap();

    span.in_scope(begin);
    assert_eq!(legacy_rx.recv_timeout(TIMEOUT).unwrap(), 0);
    let (go_tx, go_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let worker = spawn_in(span, "progress-with-host-locked", 2 << 20, move || {
        go_rx.recv().unwrap();
        step(CHARS);
        done_tx.send(()).unwrap();
    }).unwrap();
    let state = inner.lock();
    go_tx.send(()).unwrap();
    let delivered = done_rx.recv_timeout(Duration::from_millis(100));
    drop(state);
    worker.join().unwrap();
    delivered.expect("a step must not wait for the host lock");
    assert_eq!(admitted.progress.remaining(), Duration::ZERO);
    assert_eq!(legacy_rx.recv_timeout(TIMEOUT).unwrap(), CHARS);
}

#[test]
fn progress_of_one_request_ignores_another() {
    let f = fixture();
    let inner = &f.host.inner;
    let opts = ExecOptions::default();
    let a = inner.key("a").unwrap();
    let b = inner.key("b").unwrap();
    let read_a = Request::with_id(1, read("a", &["a".repeat(CHARS)]));
    let read_b = Request::with_id(2, read("b", &["b".repeat(CHARS)]));
    let admitted_a = admit_read(&f, &a, None, &read_a, &opts);
    let admitted_b = admit_read(&f, &b, None, &read_b, &opts);
    let _guard_a = RunGuard::new(inner, &a, &admitted_a, None);
    let _guard_b = RunGuard::new(inner, &b, &admitted_b, None);
    let span = |key, admitted, request: &Request| inner.request_span(
        &RequestRun { key, admitted, tenant: None, request: request.id, opts: &opts },
        request,
    ).unwrap();
    let span_a = span(&a, &admitted_a, &read_a);
    let span_b = span(&b, &admitted_b, &read_b);
    for span in [&span_a, &span_b] {
        span.in_scope(begin);
    }
    let before = admitted_b.progress.remaining();

    let (go_tx, go_rx) = mpsc::channel();
    let worker_b = spawn_in(span_b, "read-b", 2 << 20, move || {
        if go_rx.recv().is_ok() {
            step(CHARS / 2);
        }
    }).unwrap();
    let worker_a = spawn_in(span_a, "read-a", 2 << 20, || step(CHARS)).unwrap();
    worker_a.join().unwrap();
    assert_eq!(admitted_a.progress.remaining(), Duration::ZERO);
    assert_eq!(admitted_b.progress.remaining(), before);
    go_tx.send(()).unwrap();
    worker_b.join().unwrap();
    let remaining = admitted_b.progress.remaining();
    assert!(remaining > Duration::ZERO && remaining < before);
    assert_eq!(admitted_a.progress.remaining(), Duration::ZERO);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "host lock inside a request lock")]
fn taking_the_host_lock_inside_a_request_lock_panics() {
    let f = fixture();
    let key = f.host.inner.key("a").unwrap();
    let opts = ExecOptions::default();
    let request = Request::with_id(1, read("a", &["a".into()]));
    let admitted = admit_read(&f, &key, None, &request, &opts);
    let _guard = RunGuard::new(&f.host.inner, &key, &admitted, None);
    admitted.progress.with_tracker(|_| drop(f.host.inner.lock()));
}

#[test]
fn admission_shares_the_models_snapshot() {
    let f = fixture();
    let inner = &f.host.inner;
    let key = inner.key("g").unwrap();
    let opts = ExecOptions::default();
    let admit = || inner.admit_query(
        AdmitQuery {
            key: &key,
            tenant: None,
            action: LeaseAction::None,
            work: Some(Work::for_command_with_context(&search("g"), WorkContext::default())),
            request: None,
        },
        &opts,
    ).unwrap();
    let first = inner.queue_write(
        AdmitRequest {
            key: &key,
            tenant: None,
            access: Access::Write,
            work: Work::single(Phase::Running, Kind::New, 1.0),
            lease: None,
            request: None,
        },
        &opts,
    ).unwrap();
    let second = admit();
    let mut first_guard = RunGuard::new(inner, &key, &first, None);
    let _second_guard = RunGuard::new(inner, &key, &second, None);
    let snapshot = |admitted: &Admitted| -> Arc<Models> {
        admitted.progress.with_tracker(|tracker| tracker.models().clone())
    };
    let before = snapshot(&first);
    assert!(Arc::ptr_eq(&before, &snapshot(&second)));
    assert!(Arc::ptr_eq(&before, &inner.lock().models[&ModelKey::graph(&key.location.path)]));

    first.progress.apply(WorkEvent::BeginFixed(Fixed::Operation));
    let elapsed = Duration::from_secs(2);
    f.clock.advance(elapsed);
    first.progress.apply(WorkEvent::CompleteFixed {
        phase: Fixed::Operation,
        size: None,
        elapsed,
    });
    first_guard.success = true;
    drop(first_guard);

    let third = admit();
    let _third_guard = RunGuard::new(inner, &key, &third, None);
    let after = snapshot(&third);
    assert!(Arc::ptr_eq(&before, &snapshot(&second)));
    assert!(!Arc::ptr_eq(&before, &after));
    assert_eq!(before.sample_count(Kind::New), 0);
    assert_eq!(after.sample_count(Kind::New), 1);
}
