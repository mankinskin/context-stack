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

#[test]
fn filtered_sink_skips_unsubscribed_targets_and_names() {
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
        let other_target = AtomicUsize::new(0);
        let other_name = AtomicUsize::new(0);
        let matched = AtomicUsize::new(0);

        debug_span!("request").in_scope(|| {
            let recorder = record_current(Interest {
                targets: &["context::read"],
                names: &["read.step"],
                level: tracing::Level::TRACE,
                spans: false,
            });
            trace!(name: "search.compare", target: "context::search", p = ?Probe(&other_target));
            trace!(name: "read.expand", target: "context::read", p = ?Probe(&other_name));
            trace!(name: "read.step", target: "context::read", p = ?Probe(&matched));

            assert_eq!(other_target.load(Ordering::Relaxed), 0);
            assert_eq!(other_name.load(Ordering::Relaxed), 0);
            assert_eq!(matched.load(Ordering::Relaxed), 1);
            assert_eq!(recorder.records().len(), 1);
        });
    });
}
