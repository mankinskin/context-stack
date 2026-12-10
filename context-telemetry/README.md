# context-telemetry

Event sites use one mechanism: `tracing`. Use `emit!` for typed signals
that code consumes and ordinary `tracing` macros for diagnostics. Put
signals in the crate that emits them; keep functional results in return
values, not in telemetry.

```text
 emit!(ReadStep { … })       tracing::debug!(…)       request › read_set › sequence
           │                         │                            │
           └────────── one tracing dispatcher per process ────────┘
                                     │
             ┌───────────────────────┴─────────────────────┐
       global layers                                  span sinks
       console (filtered text)                        host (client delivery)
       trace (complete replay)                        request (progress and steps)
       measurements (selected target)                 test (in-memory recording)
```

Global layers select events independently. Filter their output per
layer (e.g. `fmt::layer().with_filter(...)`) so they don't veto events
needed elsewhere. An unfiltered maximal trace admits every callsite.
File destinations are separate from the core.

Install one `SinkLayer` on a `tracing_subscriber` registry. Attach a
`Sink` to an enabled span with `attach`, or use `record_current` for an
in-memory `Recorder`. Events route to matching sinks in their parent
chain, including an explicit `parent:` outside the emitting thread's
current scope. With no attached sinks, the layer marks event callsites
uninterested. While sinks are attached, the layer admits candidate events
and checks the parent chain before visiting any fields. Use `spawn_in`
to carry the dispatcher and enter the span on a worker. Sinks run on the emitting thread;
keep callbacks bounded and avoid re-entering tracing.

`signals!` gives each signal a stable name, target, level, and named
fields. Use flat primitives and owned `String` for decoded text. An
`Option<T>` field is omitted at `None`; an absent required field or an
invalid present field fails decoding. Enums can implement `FieldValue`
by encoding and parsing a string. Enable
`ts` to derive TypeScript types; use `ts_rs::TS` to export them.

```
use std::sync::Arc;
use context_telemetry::{
    Interest,
    Recorder,
    attach,
    emit,
    signals,
    spawn_in,
};

signals! {
    /// A committed step.
    #[signal(name = "read.step", target = "context::read", level = TRACE)]
    #[derive(Debug, PartialEq)]
    struct ReadStep {
        count: usize,
    }
}

context_telemetry::test::init();
let request = tracing::debug_span!("request");
let recorder = Arc::new(Recorder::default());
attach(&request, Interest::signal::<ReadStep>(), recorder.clone()).unwrap();
spawn_in(request, "worker", 1 << 20, || emit!(ReadStep { count: 1 }))
    .unwrap()
    .join()
    .unwrap();
assert_eq!(recorder.signals::<ReadStep>(), [ReadStep { count: 1 }]);
```

For tests, `test::init` installs a global dispatcher once, with a
stderr console and `SinkLayer`; `test::span` enters a dedicated span,
attaches a recorder, and dumps its records on panic.
