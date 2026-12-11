//! Keep the dispatcher ordering isolated from other tests.

use std::{
    sync::{
        Mutex,
        mpsc,
    },
    thread,
    time::Duration,
};

use context_telemetry::{
    Interest,
    SinkLayer,
    record_current,
};
use tracing::{
    Dispatch,
    Metadata,
    Subscriber,
    callsite::rebuild_interest_cache,
    debug_span,
    dispatcher,
    subscriber::Interest as CallsiteInterest,
    trace,
};
use tracing_subscriber::{
    Layer,
    layer::SubscriberExt,
};

const EVENT: &str = "telemetry.racing_event";
const WAIT: Duration = Duration::from_secs(10);

struct Pause {
    reached: mpsc::Sender<()>,
    resume: mpsc::Receiver<()>,
}

#[derive(Default)]
struct PauseRegistration(Mutex<Option<Pause>>);

impl<S: Subscriber> Layer<S> for PauseRegistration {
    fn register_callsite(
        &self,
        metadata: &'static Metadata<'static>,
    ) -> CallsiteInterest {
        if metadata.name() == EVENT {
            let pause = self.0.lock().unwrap().take();
            if let Some(pause) = pause {
                pause.reached.send(()).unwrap();
                pause.resume.recv_timeout(WAIT).unwrap();
            }
        }
        CallsiteInterest::never()
    }
}

fn event() {
    trace!(name: EVENT, marker = true);
}

fn captured_events(
    dispatch: &Dispatch,
    pause: &PauseRegistration,
    update_interest: impl FnOnce() + Send,
) -> usize {
    let (reached, interest_read) = mpsc::channel();
    let (resume_update, resume) = mpsc::channel();
    *pause.0.lock().unwrap() = Some(Pause { reached, resume });

    dispatcher::with_default(dispatch, || {
        debug_span!("request").in_scope(|| {
            thread::scope(|scope| {
                // The second dispatcher pauses the update after the first
                // has answered, but before tracing writes the combined interest.
                let updating =
                    scope.spawn(|| dispatcher::with_default(dispatch, update_interest));
                interest_read.recv_timeout(WAIT).unwrap();
                let recorder = record_current(Interest {
                    spans: false,
                    ..Interest::all()
                });
                resume_update.send(()).unwrap();
                updating.join().unwrap();

                event();
                recorder.records().len()
            })
        })
    })
}

#[test]
fn attachment_survives_concurrent_callsite_interest_updates() {
    let dispatch = Dispatch::new(tracing_subscriber::registry().with(SinkLayer::new()));
    let other = Dispatch::new(
        tracing_subscriber::registry().with(PauseRegistration::default()),
    );
    let pause = other.downcast_ref::<PauseRegistration>().unwrap();

    let first_registration = captured_events(&dispatch, pause, event);
    let rebuild = captured_events(&dispatch, pause, rebuild_interest_cache);
    assert_eq!(
        (first_registration, rebuild),
        (1, 1),
        "events captured after (initial registration, cache rebuild)",
    );
}
