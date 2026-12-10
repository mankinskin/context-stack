//! Keep the process-wide callsite cache isolated from other test dispatchers.

use std::{
    fmt,
    sync::atomic::{
        AtomicUsize,
        Ordering,
    },
};

use context_telemetry::{
    Interest,
    SinkLayer,
    record_current,
};
use tracing::{
    debug_span,
    subscriber,
    trace,
};
use tracing_subscriber::layer::SubscriberExt;

#[test]
fn idle_sink_layer_does_not_visit_event_fields() {
    struct Probe<'a>(&'a AtomicUsize);

    impl fmt::Debug for Probe<'_> {
        fn fmt(
            &self,
            f: &mut fmt::Formatter<'_>,
        ) -> fmt::Result {
            self.0.fetch_add(1, Ordering::Relaxed);
            f.write_str("probe")
        }
    }

    let subscriber = tracing_subscriber::registry().with(SinkLayer::new());
    subscriber::with_default(subscriber, || {
        let visited = AtomicUsize::new(0);
        let event = || trace!(probe = ?Probe(&visited));

        event();
        assert_eq!(visited.load(Ordering::Relaxed), 0);

        debug_span!("request").in_scope(|| {
            let recorder = record_current(Interest::all());
            event();
            assert_eq!(visited.load(Ordering::Relaxed), 1);
            assert_eq!(recorder.records().len(), 1);
        });

        event();
        assert_eq!(visited.load(Ordering::Relaxed), 1);
    });
}
