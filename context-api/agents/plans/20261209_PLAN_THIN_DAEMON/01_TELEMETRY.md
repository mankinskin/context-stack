# 01 — Telemetry: observers, macros, logging

## 1. Today

| Crate | `tracing` events/spans in `src/` (2026-12-09) | Subscriber setup |
|-------|-----------------------------------------------|------------------|
| `context-trace` | 44 events, 8 instrumented fns; owns the logging tools (`src/logging/`: formatter, config loader, capture layer, writers, panic hook, test tracing) | test tracing only |
| `context-search`, `context-insert`, `context-read` | 0 (they depend on `tracing`) | — |
| `context-api` | 3 | — |
| `context-daemon` | 2; per-graph trace capture and jq log queries in `src/logs/` | — |
| `context-http` | 43 | `src/main.rs` l. 66–90 (stderr or daemon log file) |
| `context-mcp` | 6 | `src/main.rs` l. 76 |
| `context-cli` | 0 | none |

Progress is passed as callbacks (`read_observed(graph, input, FnMut)`,
`SignalSink = Arc<dyn Fn(&ReadSignal)>`) through function parameters.

## 2. Observers

`context-telemetry/src/observe.rs`:

```rust
/// Receives events of a running algorithm or request.
pub trait Observer<E: ?Sized>: Send + Sync {
    fn observe(&self, event: &E);
}

/// Ignores every event (the default of every observed struct).
#[derive(Clone, Copy, Debug, Default)]
pub struct NoObserver;

/// Sends each event to both observers.
#[derive(Clone, Copy, Debug, Default)]
pub struct Tee<A, B>(pub A, pub B);

/// Keeps every event (tests, the `steps` option of a read).
#[derive(Debug, Default)]
pub struct Recorder<E>(Mutex<Vec<E>>);
impl<E: Clone> Recorder<E> {
    pub fn events(&self) -> Vec<E>;
    pub fn into_events(self) -> Vec<E>;
}

/// An observer from a closure.
pub fn from_fn<E: ?Sized, F: Fn(&E) + Send + Sync>(f: F) -> FromFn<F>;

// Blanket impls: `&O`, `Arc<O>`, `Option<O>` (None ignores), `Tee<A, B>`,
// `Recorder<E>` (clones), `FromFn<F>`.
```

An algorithm holds its observer in a struct and reports with the macro, so
business code has one line per event and no progress parameters:

```rust
// context-telemetry/src/macros.rs
/// Log `event` at trace level (target: the caller's module) and send it to
/// `observer`. Formatting happens only when trace is enabled.
#[macro_export]
macro_rules! observe {
    ($observer:expr, $event:expr $(,)?) => {{
        let event = $event;
        ::tracing::trace!(event = ?event);
        $crate::Observer::observe(&$observer, &event);
    }};
}
```

Use in `context-read` (02 §2):

```rust
context_telemetry::observe!(self.observer, ReadEvent::Sequence { index, chars });
```

## 3. Logging conventions

| Level | Use | Examples |
|-------|-----|----------|
| `error` | a request or the daemon failed for an internal reason | save failed, listener failed, internal `ApiError` |
| `warn` | recovered anomaly | stale lock taken over, tenant expired with leases, slow sink |
| `info` | lifecycle, once per occurrence | daemon start/stop, listener bound, tenant hello/end, graph loaded/saved/unloaded (bytes, ms), request finished (command, ms, outcome) |
| `debug` | decisions and algorithm entry points | admission (admitted/queued/blocked + reason), lease grant/release, `read_set` start/end, each sequence start/end, `lookup` query/outcome, `insert_match` |
| `trace` | per step | reader steps and every `observe!` event, work transitions |

- **Targets:** the module path (default). One extra target:
  `context::measure` for work samples (05 §1).
- **Fields:** names are constants in `context_telemetry::fields`
  (`GRAPH = "graph"`, `REQUEST = "request"`, `TENANT = "tenant"`,
  `COMMAND = "command"`, `SEQUENCE = "sequence"`, `CHARS = "chars"`,
  `BYTES = "bytes"`, `MS = "ms"`).
- **Spans:** `request{request, tenant, graph, command}` around a request in
  the host (`context_telemetry::request_span(..)` helper);
  `read_set{sequences, chars}` and `sequence{sequence, chars}` in
  `context-read`; `lookup{chars}` in `context-search`;
  `insert_match{width}` in `context-insert`. Entry points use
  `#[tracing::instrument(level = "debug", skip_all, fields(..))]`.
- **No `println!`/`eprintln!` in library code**; binaries print user
  output only.

## 4. Logging setup and the move from `context-trace`

`context-telemetry/src/init.rs`:

```rust
pub struct LogConfig {
    /// Used when neither `CONTEXT_LOG` nor `RUST_LOG` is set.
    pub default_filter: &'static str,
    pub output: Output,
}
pub enum Output {
    Stderr,
    /// Plain text without ANSI colours (the daemon log).
    File(PathBuf),
}
/// Install the global subscriber; debug builds of the daemon add the
/// measurement layer (05 §1).
pub fn init(config: LogConfig) -> Result<(), InitError>;
/// The filter text: `CONTEXT_LOG`, else `RUST_LOG`, else the default
/// (pure; unit-tested).
pub fn filter_text(context_log: Option<&str>, rust_log: Option<&str>, default: &str) -> String;
```

| Binary | Output | Default filter |
|--------|--------|----------------|
| `context-http serve`, `daemon run --foreground` | `Stderr` | `info` |
| `context-http daemon run` | `File(<store>/daemon log)` (path from `context_http::open_log`) | `info` |
| `context-mcp` | `Stderr` | `context_mcp=info,warn` |
| `context-cli` | `Stderr` | `warn` |

**Move (D1):** files of `context-trace/src/logging/` that do not use
`context-trace` graph types move to `context-telemetry/src/`
(candidates: `compact_format.rs`, `format_utils.rs`,
`tracing_utils/{capture, config/*, formatter/*, field_visitor, panic,
span_fields, special_fields, syntax, timer, writers}`). The rule decides,
not the list: `rg 'crate::' <file>` naming only logging modules → moves.
Graph-specific files (`graph_ref.rs`, `typed_debug.rs`, `path.rs`, …) stay
and use `context-telemetry`. `context_trace::logging::*` re-exports the
moved items, so test tracing in the algorithm crates is unchanged. The
daemon's per-graph capture (`context-daemon/src/logs/tracing_capture.rs`)
uses the moved capture layer.

## 5. Coverage to add (D3)

| Crate | Where | What |
|-------|-------|------|
| `context-search` | `src/search/mod.rs` `find_ancestor` (l. 63), `src/lookup.rs` (B2) | `debug` spans with query chars; outcome event |
| `context-insert` | `src/insert/mod.rs` `insert_match` (l. 77), `insert` (l. 123) | `debug` span with width |
| `context-read` | `src/reader.rs` (B1) | `read_set`/`sequence` spans; `observe!` for every event |
| `context-daemon` | `host/execute.rs` (request span), `host/admission.rs` (decision events), `host/lifecycle.rs` and `graphs/lifecycle.rs` (load/save/unload info), `host/tenants.rs`→`sessions.rs` (hello/end info), `work/transition.rs` (trace) | conventions §3 |
| `context-api` | `src/daemon/connect/**` | `debug`: connect, start, retry |
| `context-cli`, `context-mcp`, `context-http` | `main.rs` | `context_telemetry::init`; field constants in existing events |

## 6. Tests

- `context-telemetry` units: `Tee` reaches both; `Option::None` and
  `NoObserver` ignore; `Recorder` keeps order; `observe!` emits one trace
  event whose target is the caller's module (collecting test layer);
  `filter_text` prefers `CONTEXT_LOG`, then `RUST_LOG`, then the default.
- Coverage (`context-daemon/tests/telemetry.rs`, D3): a read of two
  sequences and a search through `Host` under a collecting subscriber at
  `debug`: spans nest `request{command="read"}` → `read_set` →
  `sequence` (twice); events at `debug` from the targets `context_read`,
  `context_search`, `context_insert`, `context_daemon::host`; `info`
  events for graph load and request finish. Fails without D3.
- Guard (`context-telemetry/tests/guard.rs`): no `tracing_subscriber::fmt()`
  outside `context-telemetry`; no `println!`/`eprintln!` in `src/` of the
  library crates outside `bin/` and `main.rs`.
