//! Test dispatcher and a span guard that records one test in memory.
//!
//! The dispatcher is the `Test` profile of [`crate::init`]. A test's trace
//! is written to `<target>/test-logs/<crate>/<test>.jsonl` when the test
//! panics, or always with `CONTEXT_TRACE=1` (or a directory).

use std::{
    fs,
    io::{
        self,
        Write,
    },
    path::PathBuf,
    sync::{
        Arc,
        OnceLock,
    },
    thread,
};

use tracing::span::EnteredSpan;

use crate::{
    Interest,
    Locations,
    Overrides,
    Profile,
    Recorder,
    Telemetry,
    attach,
    layers::envelope::Encoder,
};

static TELEMETRY: OnceLock<Telemetry> = OnceLock::new();

/// Install the global `Test` dispatcher once. Panics if another subscriber
/// has already installed a global dispatcher.
pub fn init() -> &'static Telemetry {
    TELEMETRY.get_or_init(|| {
        let config = crate::load(Profile::Test, &Locations::default(), Overrides::default());
        crate::init(config).expect("could not install the telemetry test dispatcher")
    })
}

/// Enter a test span and attach an in-memory recorder until it closes.
pub fn span(name: &str) -> SpanGuard {
    let telemetry = init();
    let span = tracing::debug_span!("test", test = name);
    let recorder = Arc::new(Recorder::default());
    attach(&span, Interest::all(), recorder.clone())
        .expect("test::span requires a dispatcher with SinkLayer");
    SpanGuard {
        entered: span.entered(),
        recorder,
        name: name.to_owned(),
        dir: telemetry.config().trace.dir.clone(),
        always: telemetry.config().trace.always,
    }
}

pub struct SpanGuard {
    entered: EnteredSpan,
    recorder: Arc<Recorder>,
    name: String,
    dir: Option<PathBuf>,
    always: bool,
}

impl SpanGuard {
    pub fn recorder(&self) -> &Recorder {
        &self.recorder
    }

    pub fn span(&self) -> &tracing::Span {
        &self.entered
    }

    /// Write the trace when the test passes, too.
    pub fn keep_trace(&mut self) {
        self.always = true;
    }

    /// Where the trace of this test goes: `<dir>/<crate>/<test>.jsonl`.
    pub fn trace_file(&self) -> Option<PathBuf> {
        let krate = std::env::var("CARGO_PKG_NAME").unwrap_or_else(|_| "unknown".to_owned());
        let test: String = self
            .name
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '_' { c } else { '_' })
            .collect();
        Some(self.dir.as_ref()?.join(krate).join(format!("{test}.jsonl")))
    }

    fn write_trace(&self) -> io::Result<Option<PathBuf>> {
        let Some(path) = self.trace_file() else { return Ok(None) };
        fs::create_dir_all(path.parent().expect("a trace file has a directory"))?;
        let mut out = io::BufWriter::new(fs::File::create(&path)?);
        let mut encoder = Encoder::new();
        for record in self.recorder.records() {
            writeln!(out, "{}", encoder.encode(&record))?;
        }
        out.flush()?;
        Ok(Some(path))
    }
}

impl Drop for SpanGuard {
    fn drop(&mut self) {
        let panicking = thread::panicking();
        if !(panicking || self.always) {
            return;
        }
        match self.write_trace() {
            Ok(Some(path)) => tracing::warn!(test = %self.name, path = %path.display(), "trace written"),
            Ok(None) if panicking => tracing::warn!(test = %self.name, "no trace directory"),
            Ok(None) => {},
            Err(err) => tracing::warn!(test = %self.name, %err, "cannot write the trace"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            Barrier,
            atomic::{
                AtomicUsize,
                Ordering,
            },
        },
        thread,
    };

    use tracing::{
        Dispatch,
        Event,
        Subscriber,
        debug_span,
        dispatcher,
        trace,
    };
    use tracing_subscriber::{
        Layer,
        layer::{
            Context,
            SubscriberExt,
        },
    };

    use crate::{
        Field,
        FieldValue,
        Interest,
        RecordKind,
        Recorder,
        Signal,
        SinkLayer,
        TelemetryError,
        attach,
        emit,
        from_fn,
        record_current,
        signals,
        sinks_available,
        spawn_in,
    };

    signals! {
        #[cfg(any())]
        #[signal(name = "disabled", target = "context::test", level = TRACE)]
        struct Disabled {}

        #[signal(name = "ping", target = "context::test", level = TRACE)]
        #[derive(Debug, PartialEq)]
        struct Ping {
            n: usize,
        }

        /// Fields should retain their primitive values.
        #[signal(name = "typed", target = "context::test", level = DEBUG)]
        #[derive(Debug, PartialEq)]
        struct Typed {
            #[cfg(any())]
            disabled: u8,
            #[cfg(not(any()))]
            n: u8,
            flag: bool,
            text: String,
        }
    }

    fn dispatch() -> Dispatch {
        Dispatch::new(tracing_subscriber::registry().with(SinkLayer::new()))
    }

    #[test]
    fn sibling_subtrees_are_isolated_on_two_threads() {
        let dispatch = dispatch();
        dispatcher::with_default(&dispatch, || {
            let parent = debug_span!("parent");
            let a = debug_span!(parent: &parent, "a");
            let b = debug_span!(parent: &parent, "b");
            let barrier = Barrier::new(2);
            let recorder = Arc::new(Recorder::default());
            attach(&a, Interest::signal::<Ping>(), recorder.clone()).unwrap();

            thread::scope(|scope| {
                scope.spawn(|| {
                    dispatcher::with_default(&dispatch, || {
                        b.in_scope(|| {
                            barrier.wait();
                            emit!(Ping { n: 2 });
                        });
                    });
                });
                a.in_scope(|| {
                    barrier.wait();
                    debug_span!("a_child").in_scope(|| emit!(Ping { n: 1 }));
                    trace!(target: "context::test", parent: &b, n = 3_u64);
                });
            });

            let records = recorder.records();
            assert_eq!(records.len(), 1);
            assert_eq!(Ping::decode(&records[0]), Some(Ping { n: 1 }));
            assert_ne!(records[0].span, a.id().map(|id| id.into_u64()));
        });
    }

    #[test]
    fn worker_enters_span_using_its_dispatcher() {
        let (request, recorder) = dispatcher::with_default(&dispatch(), || {
            let request = debug_span!("request");
            let recorder = request.in_scope(|| record_current(Interest::signal::<Ping>()));
            (request, recorder)
        });
        let other = Dispatch::new(tracing_subscriber::registry());
        dispatcher::with_default(&other, || {
            let worker = spawn_in(request, "worker", 1 << 20, || emit!(Ping { n: 1 })).unwrap();
            worker.join().unwrap();
            emit!(Ping { n: 2 });

            assert_eq!(recorder.signals::<Ping>(), [Ping { n: 1 }]);
            assert_eq!(recorder.records()[0].thread.as_deref(), Some("worker"));
        });
    }

    #[test]
    fn attach_rejects_missing_layer_on_the_spans_dispatcher() {
        let plain = Dispatch::new(tracing_subscriber::registry());
        let span = dispatcher::with_default(&plain, || debug_span!("plain"));
        dispatcher::with_default(&dispatch(), || {
            assert!(sinks_available());
            assert_eq!(
                attach(&span, Interest::all(), Arc::new(Recorder::default())),
                Err(TelemetryError::MissingSinkLayer),
            );
        });
    }

    #[test]
    fn signal_round_trip_keeps_site_and_rejects_mismatches() {
        dispatcher::with_default(&dispatch(), || {
            debug_span!("request").in_scope(|| {
                let recorder = record_current(Interest::signal::<Typed>());
                let text = String::from("read");
                let site = line!() + 1;
                emit!(Typed { n: 7, flag: true, text });
                let mut record = recorder.records().pop().unwrap();
                assert_eq!(record.file, Some(file!()));
                assert_eq!(record.line, Some(site));
                assert_eq!(Typed::FIELDS, ["n", "flag", "text"]);
                assert_eq!(record.fields["text"].as_str(), Some(text.as_str()));
                assert_eq!(
                    Typed::decode(&record),
                    Some(Typed { n: 7, flag: true, text }),
                );

                record.target = "other";
                assert_eq!(Typed::decode(&record), None);
                record.target = Typed::TARGET;
                record.fields.insert("n", Field::U64(256));
                assert_eq!(Typed::decode(&record), None);
            });
        });
    }

    #[test]
    fn optional_signal_field_round_trip() {
        signals! {
            #[signal(name = "test.optional", target = "context::test", level = TRACE)]
            #[derive(Debug, PartialEq)]
            struct Optional {
                #[cfg_attr(feature = "ts", ts(optional))]
                index: Option<usize>,
            }
        }

        dispatcher::with_default(&dispatch(), || {
            debug_span!("request").in_scope(|| {
                let recorder = record_current(Interest::signal::<Optional>());
                emit!(Optional { index: None });
                emit!(Optional { index: Some(usize::MAX) });
                let mut records = recorder.records();
                assert!(!records[0].fields.contains_key("index"));
                assert_eq!(Optional::decode(&records[0]), Some(Optional { index: None }));
                assert_eq!(records[1].fields["index"], Field::U64(usize::MAX as u64));
                assert_eq!(
                    Optional::decode(&records[1]),
                    Some(Optional { index: Some(usize::MAX) }),
                );
                records[1].fields.insert("index", Field::I64(-1));
                assert_eq!(Optional::decode(&records[1]), None);
            });
        });
    }

    #[test]
    fn cross_thread_attach_routes_later_events_in_an_entered_scope() {
        dispatcher::with_default(&dispatch(), || {
            let root = debug_span!("root");
            let parent = debug_span!(parent: &root, "parent");
            let child = debug_span!(parent: &parent, "child");
            let _unrelated = root.in_scope(|| record_current(Interest::signal::<Typed>()));
            let recorder = Arc::new(Recorder::default());
            child.in_scope(|| {
                let event = |n| emit!(Ping { n });
                event(1);
                thread::scope(|scope| {
                    scope.spawn(|| attach(&parent, Interest::signal::<Ping>(), recorder.clone()))
                        .join()
                        .unwrap()
                        .unwrap();
                });
                event(2);
            });
            assert_eq!(recorder.signals::<Ping>(), [Ping { n: 2 }]);
        });
    }

    #[test]
    fn an_unfiltered_destination_sees_events_without_a_sink() {
        struct Console(Arc<AtomicUsize>);

        impl<S: Subscriber> Layer<S> for Console {
            fn on_event(
                &self,
                _: &Event<'_>,
                _: Context<'_, S>,
            ) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let count = Arc::new(AtomicUsize::new(0));
        let dispatch = Dispatch::new(
            tracing_subscriber::registry()
                .with(SinkLayer::new())
                .with(Console(count.clone())),
        );
        dispatcher::with_default(&dispatch, || {
            trace!("global only");
        });
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn explicit_parent_routes_from_an_unrelated_thread_scope() {
        let dispatch = dispatch();
        dispatcher::with_default(&dispatch, || {
            let request = debug_span!("request");
            let unrelated = debug_span!("unrelated");
            let recorder = Arc::new(Recorder::default());
            attach(&request, Interest::signal::<Ping>(), recorder.clone()).unwrap();

            thread::scope(|scope| {
                scope.spawn(|| {
                    dispatcher::with_default(&dispatch, || {
                        unrelated.in_scope(|| {
                            trace!(target: "context::test", parent: &request, n = 3_u64);
                        });
                    });
                });
            });

            let records = recorder.records();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].span, request.id().map(|id| id.into_u64()));
            assert_eq!(records[0].fields["n"], Field::U64(3));
        });
    }

    #[test]
    fn span_guard_and_callback_capture_child_lifecycle() {
        super::init();
        super::init();
        let guard = super::span("lifecycle");
        let recorder = Arc::new(Recorder::default());
        let callback = from_fn({
            let recorder = recorder.clone();
            move |record| crate::Sink::record(&*recorder, record)
        });
        attach(guard.span(), Interest::all(), Arc::new(callback)).unwrap();
        debug_span!("child", n = 7_u64).in_scope(|| emit!(Ping { n: 2 }));

        let records = recorder.records();
        assert_eq!(
            records.iter().map(|record| record.kind).collect::<Vec<_>>(),
            [
                RecordKind::SpanNew,
                RecordKind::Enter,
                RecordKind::Event,
                RecordKind::Exit,
                RecordKind::SpanClose,
            ],
        );
        assert_eq!(records[0].parent, guard.span().id().map(|id| id.into_u64()));
        assert_eq!(records[0].fields["n"], Field::U64(7));
        assert_eq!(guard.recorder().signals::<Ping>(), [Ping { n: 2 }]);
    }

    #[test]
    fn custom_field_value_encodes_and_decodes_as_a_string() {
        #[derive(Debug, PartialEq)]
        enum Direction {
            Forward,
        }

        impl FieldValue for Direction {
            fn as_value(&self) -> impl tracing::field::Value {
                "forward"
            }

            fn parse(field: &Field) -> Option<Self> {
                (field.as_str() == Some("forward")).then_some(Self::Forward)
            }
        }

        signals! {
            #[signal(name = "direction", target = "context::test", level = DEBUG)]
            #[derive(Debug, PartialEq)]
            struct Turn {
                #[cfg_attr(feature = "ts", ts(type = "string"))]
                direction: Direction,
            }
        }

        dispatcher::with_default(&dispatch(), || {
            debug_span!("request").in_scope(|| {
                let recorder = record_current(Interest::signal::<Turn>());
                emit!(Turn { direction: Direction::Forward });
                let records = recorder.records();
                assert_eq!(records[0].fields["direction"], Field::Str(String::from("forward")));
                assert_eq!(Turn::decode(&records[0]), Some(Turn { direction: Direction::Forward }));
            });
        });
    }
}
