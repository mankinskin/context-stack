use super::*;
use crate::signals::{
    RequestCreated,
    RequestSaving,
};

type Recorded = Arc<StdMutex<Vec<Event>>>;

pub(super) fn recorder() -> (Recorded, EventSink) {
    let events: Recorded = Arc::default();
    let sink = events.clone();
    (events, Arc::new(move |event: &Event| sink.lock().unwrap().push(event.clone())))
}

#[test]
fn request_signals_report_creation_and_saving_only_when_they_happen() {
    let span = context_telemetry::test::span("request_signals");
    let counts = || {
        let recorder = span.recorder();
        (
            recorder.signals::<RequestCreated>().len(),
            recorder.signals::<RequestSaving>().len(),
        )
    };
    let (_dir, session) = session(true);
    run(&session, Command::New { graph: "g".into(), overwrite: false }).unwrap();
    for (graph, save, expected) in [
        ("g", SavePolicy::Defer, (0, 0)),
        ("g", SavePolicy::Now, (0, 1)),
        ("n", SavePolicy::Defer, (1, 1)),
    ] {
        let mut command = read(graph, vec![text("x"), text("")]);
        if let Command::Read { save: policy, create, .. } = &mut command {
            *policy = save;
            *create = true;
        }
        run(&session, command).unwrap();
        assert_eq!(counts(), expected, "{graph} {save:?}");
    }
}
