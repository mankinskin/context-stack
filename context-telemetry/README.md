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
current scope. The layer checks for attached sinks at each event hit
rather than caching attachment state at the callsite. Tracing may still
evaluate event field expressions when no sinks are attached, but the
layer only visits fields if a matching sink is on the parent chain. Use
`spawn_in` to carry the dispatcher and enter the span on a worker. Sinks
run on the emitting thread; keep callbacks bounded and avoid re-entering
tracing.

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

## Configuration and `init`

Every binary calls `init` exactly once with a `TelemetryConfig` from
`load(profile, &locations, overrides)`; the dispatcher always contains a
`SinkLayer`. The handle `init` returns changes the console filter and the
request-trace setting at run time (`configure`).

Loading order: profile defaults, file (`CONTEXT_TELEMETRY`, else
`<store>/.daemon.telemetry.toml`), environment, flags (`Overrides`).

| Destination | `Test` | `Dev` (debug daemon) | `Production` (release daemon) | `Client` (CLI, MCP) |
|-------------|--------|----------------------|-------------------------------|---------------------|
| console | stderr via libtest, `warn` | daemon log (stderr with `--foreground`), `info` | same | stderr, `warn` (CLI `off`, MCP `context_mcp=info,warn`) |
| maximal trace | per test in memory; file on failure | `<store>/.daemon.trace/<start>.jsonl`, 5 files × 256 MiB | off | off |
| request traces | on | on, `trace` | off | off |
| measurements (`context::measure`, debug builds) | off | `.daemon.trace/measurements.jsonl` | off | off |

Both traces are trace/v1 lines (`layers::envelope::Encoder`); a request
trace is a `layers::RequestTrace` sink on the request span (header,
the span's records, footer; spec in `08_TRACES.md`).

| Variable | Meaning |
|----------|---------|
| `CONTEXT_LOG` | console filter (`EnvFilter` directives; `RUST_LOG` is the fallback) |
| `CONTEXT_TRACE` | `off`, `on` (default directory of the profile) or a directory |
| `CONTEXT_CAPTURE` | request traces: `off`, `debug`, `trace` |
| `CONTEXT_PROFILE` | `test`, `dev`, `production` or `client` |
| `CONTEXT_TELEMETRY` | path of a telemetry TOML file |

`RUST_LOG` is the fallback console filter; the file and `CONTEXT_LOG`
override it. The old `LOG_FILTER`, `LOG_STDOUT*` and `TRACING_CONFIG`
variables are no longer read. A client that starts the daemon forwards
`RUST_LOG` and the five `CONTEXT_*` variables above to it (not credentials
such as `CONTEXT_TOKEN`). `KEEP_SUCCESS_LOGS` remains a deprecated alias for
`CONTEXT_TRACE=on`. The file has the
tables `[console]` (`filter`, `ansi`), `[trace]` (`enabled`, `dir`,
`max_files`, `max_bytes`, `enter_exit`), `[capture]` (`level`, `retention`)
and the key `measure`.

For tests, `test::init` installs the `Test` profile once; `test::span`
enters a dedicated span and attaches an in-memory recorder. The trace of a
test is written to `target/test-logs/<crate>/<test>.jsonl` if the test
panics, or always with `CONTEXT_TRACE=1`. Legacy crates retain the
`context-trace` `init_test_tracing!` helper.

`tests/guard.rs` fails on `tracing_subscriber` builders (`fmt()`,
`registry()`, …) outside this crate (legacy crates and the editor are
excluded) and on `max_level_*` features of `tracing`.
