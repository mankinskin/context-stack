# 01 — Telemetry: one mechanism (`tracing`), many destinations

Revised 2026-12-09 (T3, T11, T12, T20–T22 replaced by T23–T31): every
log line, progress signal, recorded step, client event and viewer trace
is a `tracing` event or span at its site. Purposes differ only in where
the events are captured.

## 1. Today

| Crate | `tracing` events/spans in `src/` (2026-12-09) | Subscriber setup |
|-------|-----------------------------------------------|------------------|
| `context-trace` | 44 events, 8 instrumented fns; owns the logging tools (`src/logging/`: JSON writer, pretty formatter, config loader, capture layer, panic hook, test tracing) | test tracing only, per test file in `target/test-logs/` |
| `context-search`, `context-insert`, `context-read` | 0 | — |
| `context-api` | 3 | — |
| `context-daemon` | 2; trace capture and log queries in `src/logs/` (capture has no caller, F9) | — |
| `context-http` | 43 | `src/main.rs` l. 66–90 |
| `context-mcp` | 6 | `src/main.rs` l. 76 |
| `context-cli` | 0 | none |

At the plan's original baseline, parallel mechanisms besides `tracing`
included reader callbacks (`read_observed(.., FnMut)`),
`ReadSignal`/`SignalSink`, a legacy `ReadProgress` adapter, and
`EventSink`s for client events (`Session::emit`,
`Inner::deliver`/`broadcast`). C1 and E3 removed the reader callbacks and
legacy progress feed; E1 routes client delivery through typed signals.
`EventSink` remains only at the protocol boundary.

The original configuration also had legacy `LOG_FILTER`/`LOG_STDOUT*`/
`TRACING_CONFIG` variables alongside `RUST_LOG`; E3 removed support for the
old filter and config-path variables. `KEEP_SUCCESS_LOGS` remains a
deprecated alias for `CONTEXT_TRACE=on`.

The legacy crates had a viewer pipeline on `tracing`: `GraphOpEvent`
with a `graph-replay/v1` envelope serialized into one JSON string field
(`context-trace-legacy/src/graph/visualization.rs` l. 650–750),
correlated by `path_id` strings, with a full path snapshot per event.
Its TS types are still exported (`packages/context-types/src/generated/{GraphOpEvent,GraphReplayEnvelope,…}.ts`).
Kept as lessons: the viewer replays a stream of transitions. Not kept:
JSON in a string field, string correlation ids, per-event snapshots.

## 2. The model

```text
 event site (algorithm, host, graphs, clients)
   emit!(ReadStep { .. })            tracing::debug!(..)            spans: request › read_set › sequence
          │                                   │                              │
          └──────────────── one tracing dispatcher (per process) ─────────────┘
                                          │
        ┌───────────────── global layers (configured per profile, §5) ─────────────────┐
        │ console: human text, filter `CONTEXT_LOG`        (operators)                  │
        │ trace:   trace/v1 JSONL, unfiltered = maximal     (debugging, viewer replay)   │
        │ measure: target context::measure → measurements.jsonl (estimator fitting)      │
        └────────────────────────────────────────────────────────────────────────────────┘
        ┌───────────────── span sinks (attached to a span, see its subtree only) ────────┐
        │ host span:     client delivery (graph_changed, saved, busy, progress) → tenants │
        │ request span:  RequestProgress (estimates), steps Recorder (`steps: true`),     │
        │                request trace file (<graph>.ctx.logs/, §6), live `trace` topic   │
        │ test span:     in-memory Recorder, dumped as trace/v1 on failure                │
        └────────────────────────────────────────────────────────────────────────────────┘
```

- **One recording mechanism (T23).** Event sites only call `tracing`
  (plain macros for diagnostics, `emit!` for typed signals, `#[instrument]`
  or `*_span!` for spans). No callbacks, observer parameters or
  `EventSink` calls remain in algorithm, graph or host code.
- **Routing by the span tree (T24).** A *sink* is attached to a span and
  receives the events of that span's subtree, on any thread that entered
  it. Isolation between requests, hosts and parallel tests follows from
  the span tree, not from global registries.
- **The maximal trace contains everything (T25):** every event of every
  level and target, and every span's `new`, `enter`, `exit`, `close`
  with ids, parents and fields. Other destinations are filtered views.
- **Functional results stay return values (T26).** `Reader::read_set`
  returns tokens; reports are built from return values. Sinks feed
  progress, step recording, delivery, files — things the caller may
  attach or not.

## 3. Typed signals

Events that a program consumes (progress, client events, the viewer)
are typed. `context-telemetry/src/signal.rs`:

```rust
/// A typed tracing event: stable name, target and level; flat fields.
pub trait Signal: Sized {
    const NAME: &'static str;       // "read.step"
    const TARGET: &'static str;     // "context::read"
    const LEVEL: tracing::Level;
    fn decode(record: &Record) -> Option<Self>;
}

/// Declares signal structs; generates `Signal`, field names and (feature
/// `ts`) the TS type for `packages/context-types`.
context_telemetry::signals! {
    /// A committed reader step.
    #[signal(name = "read.step", target = "context::read", level = TRACE)]
    pub struct ReadStep {
        pub sequence: usize,
        pub kind: StepKind,         // fields implement `FieldValue` (as_str / parse)
        pub width: usize,
        pub root: usize,
        pub dissolved: usize,
        pub discarded: usize,
        pub stabilized: usize,
    }
}

// At the event site: expands to one `tracing::event!` here (file and line
// of the site), skipped cheaply when nothing is interested.
emit!(ReadStep { sequence: index, kind, width, root, dissolved, discarded, stabilized });
```

- Fields are flat primitives (`u64`, `usize`, `bool`, `&str`, enums as
  `&str`); nested data becomes several signals (a path is a sequence of
  `search.parent` signals), never JSON in a string.
- Signal types live in the crate that emits them
  (`context_read::signals`, `context_search::signals`, …); a consumer
  decodes with `ReadStep::decode(&record)`.
- Diagnostic events (free text, `?debug` fields) stay plain `tracing`
  macros; they reach console and trace, never consumers.

## 4. Sinks

`context-telemetry/src/sink.rs`:

```rust
/// An owned, decoded event or span record (also the trace/v1 line).
pub struct Record { pub kind: RecordKind, pub name: &'static str, pub target: &'static str,
                    pub level: Level, pub span: Option<u64>, pub fields: Fields, pub at: SystemTime, … }

pub trait Sink: Send + Sync {
    /// Called on the emitting thread; must not block (bounded work, no
    /// waiting on locks held across sink calls).
    fn record(&self, record: &Record);
}

/// What a sink wants; checked before an event is built.
pub struct Interest { pub targets: &'static [&'static str], pub level: Level, pub spans: bool }

/// Attach `sink` to `span` (until the span closes). Errors if the current
/// dispatcher has no `SinkLayer` (every subscriber built by this crate has one).
pub fn attach(span: &Span, interest: Interest, sink: Arc<dyn Sink>) -> Result<(), TelemetryError>;

/// Run `f` on a new thread under the current dispatcher and inside `span`.
pub fn spawn_in<T: Send>(span: Span, name: &str, stack: usize, f: impl FnOnce() -> T + Send) -> io::Result<JoinHandle<T>>;

pub struct Recorder { .. }            // Sink keeping records; `signals::<S>() -> Vec<S>`
/// Attach a new `Recorder` to the current span (the daemon's `steps: true`).
pub fn record_current(interest: Interest) -> Arc<Recorder>;
impl Interest { pub fn signal<S: Signal>() -> Self; pub fn all() -> Self; }
pub fn from_fn(f: impl Fn(&Record) + Send + Sync) -> impl Sink;
```

`SinkLayer` mechanics (implementation guidance, not code):

- `attach` reaches the registry through `Span::with_subscriber` and
  stores the sink in the span's extensions.
- `enabled` is a fast check: a thread-local count of entered spans with
  sinks (kept in `on_enter`/`on_exit`) and their merged `Interest`; with
  no such span on the thread the layer is not interested, so disabled
  callsites cost one branch.
- `on_event` walks the event's span scope and calls each sink whose
  `Interest` matches.
- The layer returns `Interest::sometimes()` for callsites it may want,
  so dynamic attachment works with cached callsite interest.

Guards: the workspace never enables `tracing`'s `max_level_*`/
`release_max_level_*` features (a cargo-metadata test); `Host::new`
checks `context_telemetry::sinks_available()` and fails with a clear
error instead of silently losing progress.

## 5. Configuration and environments

One configuration type, one loading order, replacing all three
variable sets (old names accepted with a `warn` until E3):

```rust
pub enum Profile { Test, Dev, Production, Client }

pub struct TelemetryConfig {
    pub profile: Profile,
    pub console: ConsoleConfig,   // filter, output: Stderr | File(path), ansi
    pub trace: TraceConfig,       // Off | Dir(path) + rotation (max files, max bytes), enter_exit: bool
    pub requests: CaptureConfig,  // Off | On { level } — request trace files (§6), retention
    pub measure: bool,
}

/// Defaults of the profile, then the file, then the environment, then flags.
pub fn load(profile: Profile, paths: &Locations, flags: Overrides) -> TelemetryConfig;
/// Install the process dispatcher; the handle changes filters and
/// capture at run time (the daemon's `configure`).
pub fn init(config: TelemetryConfig) -> Result<Telemetry, TelemetryError>;
```

| Destination | `Test` | `Dev` (debug daemon) | `Production` (release daemon) | `Client` (CLI, MCP stdio) |
|-------------|--------|----------------------|-------------------------------|---------------------------|
| console | stderr (captured by libtest), `warn` | `<store>/.daemon/daemon.log` (stderr with `--foreground`), `info` | same, `info` | stderr, `warn` (MCP: `context_mcp=info,warn`) |
| maximal trace | per test, in memory; written to `target/test-logs/<crate>/<test>.jsonl` on failure, always with `CONTEXT_TRACE=1` | `<store>/.daemon/trace/<start>.jsonl`, rotated (5 files × 256 MiB) | off | off |
| request traces | on (temp store) | on, level `trace` | off; on through `--capture` or `configure` | — |
| measurements | off | on | off | — |

- **Loading order:** profile defaults → file `CONTEXT_TELEMETRY`
  (else `<store>/.daemon/telemetry.toml`, else none) → environment
  (`CONTEXT_LOG` console filter, `CONTEXT_TRACE=off|on|<dir>`,
  `CONTEXT_CAPTURE=off|debug|trace`, `CONTEXT_PROFILE`) → command-line
  flags → runtime `configure` (console filter, capture on/off).
- **Profile selection:** the test helper sets `Test`; `context-http`
  picks `Dev` in debug builds and `Production` in release builds;
  `context-cli` and `context-mcp` pick `Client`; `CONTEXT_PROFILE`
  overrides.
- **Locations** (`Locations` from `context_api::daemon::paths`): the
  daemon directory, the store, `target/` for tests. All files are mode
  `0600`; the trace directory `0700`.
- **Tests:** `context_telemetry::test::init()` (idempotent, global
  `Test` dispatcher) and `test::span(name)` returning a guard that
  attaches the in-memory recorder and dumps it on panic. It replaces
  `init_test_tracing!` for thin-stack crates; legacy crates retain their
  test helper.

## 6. Request traces and the log commands

A *request trace* is the maximal trace of one request's span subtree,
one trace/v1 file per request:
`<graph>.ctx.logs/<start>-<request>-<command>.jsonl`, written by a file
sink attached to the request span. trace/v1 and the purpose of the log
commands: [08_TRACES.md](08_TRACES.md).

## 7. Conventions

| Level | Use | Examples |
|-------|-----|----------|
| `error` | a request or the daemon failed for an internal reason | save failed, listener failed |
| `warn` | recovered anomaly | stale lock taken over, slow sink, old config variable |
| `info` | lifecycle, once per occurrence | daemon start/stop, tenant hello/end, graph loaded/saved/unloaded, request finished |
| `debug` | decisions and algorithm entry points | admission, leases, `read.sequence`, `lookup`, `insert` spans |
| `trace` | per step | `read.step`, `search.*`, `graph.*` signals, work transitions |

- **Targets of signals:** `context::read`, `context::search`,
  `context::insert`, `context::graph`, `context::host`,
  `context::request`, `context::measure`. Diagnostics use module paths.
- **Spans:** `host{host}` (every thread of a `Host` runs in it),
  `request{request, tenant, graph, command}`, `read_set{sequences, chars}`,
  `sequence{sequence, chars}`, `lookup{chars}`, `insert{width}`,
  `load{graph, bytes}`, `save{graph}`.
- **Field names:** constants in `context_telemetry::fields`.
- **No `println!`/`eprintln!` in library code**; binaries print user
  output only.

## 8. Tests

- `context-telemetry`: a sink on span A does not see events of sibling
  span B (two threads); a sink sees events of a thread started with
  `spawn_in`; `attach` without `SinkLayer` errors; a signal round-trips
  `emit!` → `Record` → `decode`; with no sink and no trace, an
  uninterested callsite is not built (counting `Visit`); profile ×
  environment table of §5 (pure `load`); the trace layer writes `new`,
  `enter`, `exit`, `close` and events with parent ids.
- Coverage (`context-daemon/tests/telemetry.rs`, D3): a read of two
  sequences and a search through `Host` under a `test::span`: the span
  tree is `host › request{command="read"} › read_set › sequence` (twice);
  signals of `context::read`, `context::search`, `context::host` present.
- Guards: no `tracing_subscriber` builders outside `context-telemetry`;
  no `EventSink`/callback parameters in `context-read`, `context-search`,
  `context-insert`; no `println!` in library `src/`; no
  `max_level_*` feature of `tracing`.
- Performance: `context-read` bench `oracle_speedup` with telemetry off
  and with a progress sink attached; budget ≤ 5 % and ≤ 15 % over the
  baseline commit (recorded in the step's report).
