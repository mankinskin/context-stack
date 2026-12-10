# 04 — Daemon: inputs, terms, thin ops, request progress, queries

## 1. Inputs in `context-api` (A3)

`context-api/src/input/mod.rs` (new; `util/split.rs` moves to
`input/split.rs`, `pub use` at the old path until E3):

```rust
/// One sequence for the reader: a label for the input log and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sequence {
    pub label: String,
    pub text: String,
}

/// Client side: replace every `Input::File` by its text, labelled with the
/// path. Files must lie below `root` (canonicalized); `None` refuses all.
pub fn resolve_files(inputs: Vec<Input>, root: Option<&Path>) -> Result<Vec<Input>, ApiError>;

/// Split text inputs into sequences (`name:line` labels as today).
/// `Input::File` is `InvalidInput`: files are resolved by clients.
pub fn split(inputs: Vec<Input>, split: Split) -> Result<Vec<Sequence>, ApiError>;

/// The canonical form of `read`/`create` (T14): one `Input::Text` per
/// sequence, `split: None`; the host applies it at admission.
pub fn normalize(command: Command) -> Result<Command, ApiError>;

/// A file's text, UTF-8 checked and labelled (the CLI; no root check).
pub fn read_text(path: &Path, label: &str) -> Result<Input, ApiError>;
```

| Change | Where |
|--------|-------|
| `resolve_files` takes over the path check (`check_file`) and UTF-8 check | from `context-daemon/src/ops/read.rs` l. 157–186; used by `tools/mcp/context-mcp/src/server/files.rs` (`read_files`, `read_file`) and `tools/cli/context-cli/src/input.rs` (`read_file`, `text_input`; directory walk and glob stay in the CLI) |
| The host normalizes the command once at admission (`input::normalize`, T14), so `Work` counts exact chars per sequence; `Graphs::run` calls `input::split` (identity on the normalized form) | `host/work_context.rs` (`input_file_sizes` removed), `host/admission.rs`, `host/execute.rs`; `graphs/run.rs` (`resolve_read_inputs` removed); direct users of `Graphs::execute` (tests, acceptance) split with the same function |
| Removed: file reading, splitting and resolution progress in the daemon | `ops/read.rs` (`resolve_inputs*`, `check_file`, `file_input_size`, `split_into`), `ops/read/resolution.rs`, `ops/read/resolution_tests.rs` |
| Removed from the work model: `Kind::Resolve`, `Active::Resolving`, `ReadSignal::{Resolving, ResolutionProgress, Resolved}`, `ReadInputSize::FileByteUpperBound`, the save-size revision on `Resolved` (sizes are exact at admission) | `work/{model,transition,defaults}.rs`; tests `work/tests/{resolution,live_resolution}.rs`, `host/tests/resolution.rs`, `session/tests/resolution.rs` removed; `work/tests/new_graph.rs` adapted |

Tests:
- `context-api/src/input/tests.rs`: `split` labels for `None`, `Lines`,
  `Paragraphs` (moved from `ops/read.rs` `splitting`), CRLF lines, an
  empty `None` input stays one empty sequence; `resolve_files` refuses
  without a root, outside the root and non-UTF-8 (moved `file_access`).
- `host/tests/inputs.rs`: a read with an `Input::File` is `InvalidInput`
  and leaves the graph unchanged; a read's `Work` lists the exact chars of
  its sequences at admission.

## 2. Terms and ownership (A2, rename only)

| Today | New | Where |
|-------|-----|-------|
| module `context_daemon::session` | `context_daemon::graphs` | `context-daemon/src/session/**` → `graphs/**` |
| `Session` | `Graphs` | `graphs/mod.rs`; users: `host/**`, `tools/http/context-http/src/state/mod.rs` l. 44, 274 (`session()` → `graphs()`), tests, `tests/acceptance/**` |
| `SessionConfig` | `GraphsConfig` | `graphs/config.rs` |
| `GraphSlot` | `LoadedGraph` | `graphs/mod.rs` l. 64, `graphs/slots.rs` → `graphs/loaded.rs` |
| `Writer<'a>` | `WriteAccess<'a>` | `graphs/mod.rs` l. 105 |
| `host::state::Graph` | `GraphAccess` | `host/state.rs` l. 180 |
| `State::graphs` | `State::access` | `host/**` |
| `Tenant` | `TenantSession` | `host/state.rs` l. 40 |
| `host/tenants.rs`, `State::tenants` | `host/sessions.rs`, `State::sessions` | `host/**` |
| `Inner::session` | `Inner::graphs` | `host/mod.rs`, `host/**` |

- Wire names stay (`tenant`, `TenantId`, `Control::Hello`,
  `too_many_tenants`).
- Docs: `context-daemon/README.md`, `src/lib.rs` diagram, `host/mod.rs`
  (§5 terms), `graphs/mod.rs` (fix the "commits per step" sentence: the
  reader adds atoms and commits finished sequences), root README map.
- After the step the coordinator updates the repository memories that
  name `Session::execute`.

Verification: moved-lines check; test names equal modulo
`session::`→`graphs::`; `rg '\bSession\b|GraphSlot|\bTenant\b' context-daemon/src tools`
has no code hits.

## 3. Thin `ops` (C1)

Final `context-daemon/src/ops/read.rs` (mapping only, ~80 lines):

```rust
pub(crate) fn read(
    graph: &PositionedGraphRef,
    meta: &mut GraphMeta,
    sequences: Vec<Sequence>,
    steps: bool,
) -> ReadOutcome {
    // Runs inside the request span; progress, request trace and live
    // viewers are sinks on that span, attached by the host (T24).
    let recorder = steps.then(|| context_telemetry::record_current(Interest::signal::<ReadStep>()));
    let texts: Vec<&str> = sequences.iter().map(|s| s.text.as_str()).collect();
    let tokens = Reader::new(graph).read_set(&texts);
    reports(graph, meta, sequences, tokens, recorder)   // InputRecord, ReadInputReport (steps from decoded ReadStep), skipped
}
```

- `search.rs`, `info.rs`, render/export/import: one call each into
  `context-search`/`context-render`/`context-format` (B3 already moved
  them; T16).
- `ReadSignal`, `SignalSink`, `Emitter`, the `signals`/`observed`
  parameters of `graphs/{run,read,exec}.rs` are removed without a
  replacement parameter: the command thread is started with
  `context_telemetry::spawn_in(request_span, ..)`, and graph code emits
  `request.created` and `request.saving` signals (target
  `context::request`) where it sends `ReadSignal::{Created, Saving}`
  today (T21, T23). Reads take a `ReadJob`. `impl Backend for Graphs` is
  removed (T19). Site-by-site list: 07 C1.
- Guard (`context-daemon/tests/guard.rs`): `src/` contains none of
  `read_observed`, `read_traced`, `read_steps`, `find_ancestor`,
  `insert_match`, `split_each`, `to_interchange`, `from_interchange`,
  `ascii_dag`; `Cargo.toml` has no `ascii_dag`. Fails on today's code.

## 4. Request-local progress (C2)

`context-daemon/src/host/progress.rs` (new):

```rust
/// The progress of one running request, shared by `Running` and a sink
/// on the request span. Lock order: host state, then a request.
#[derive(Clone)]
pub(super) struct RequestProgress {
    tracker: Arc<Mutex<WorkTracker>>,
    clock: Arc<dyn Clock>,
}

impl RequestProgress {
    pub(super) fn new(work: Work, models: Arc<Models>, clock: Arc<dyn Clock>) -> Self;
    /// Request lock only; returns the new phase if it changed (E1 emits it).
    pub(super) fn apply(&self, event: Event) -> Option<Phase>;
    pub(super) fn remaining(&self) -> Duration;
    pub(super) fn finish(&self, success: bool) -> Vec<Sample>;
}

/// Attached to the request span with interest in `context::read` and
/// `context::request` signals; decodes them into work events.
impl Sink for RequestProgress {
    fn record(&self, record: &Record) {
        if let Some(event) = work::Event::decode(record) {
            self.apply(event);
        }
    }
}
```

| Change | Where |
|--------|-------|
| `Running::work_tracker` → `Running::progress: RequestProgress` | `host/state.rs`, users in `host/**` |
| `WorkTracker` → `work/tracker.rs` (pure, T18); `Inner::with_running` and its 13 calls removed: admission returns `Admitted { run, progress }` | `host/{work_tracker,state,execute,leases,admission,guards}.rs` |
| Signal path without the host mutex; no `changed.notify_all()` per signal (waiters poll `HostTiming::poll`; E1 adds the timer) | `host/execute.rs` `observer` (l. 166) removed |
| `State::models: HashMap<ModelKey, Arc<Models>>`; admission clones the `Arc`; training uses `Arc::make_mut` | `host/{state,admission,guards,lifecycle,list}.rs` |
| `work/reading.rs` consumes the read signals (`ReadSequence` → item start, `ReadStep` → chars of the item, `ReadDone` → item end; sizes are known from `Work` since A3); `ReadSignal::{Items, Item, Chars}` removed; `request.created`/`request.saving` decode to `Event` variants; `work::Event::decode` is the one mapping from signals | `work/{transition,reading}.rs`, `work/tests/**` |
| Debug lock-order check: a thread-local flag set while a request lock is held; `Inner::lock()` asserts it is clear (like `assert_not_in_sink`) | `host/progress.rs`, `host/state.rs` |

Tests (`host/tests/progress.rs`):
- `signals_do_not_take_the_host_lock`: the test holds `inner.lock()`; an
  `emit!(ReadStep { .. })` inside a running read's request span on
  another thread returns within 100 ms and advances its progress. Fails
  today (blocks).
- `progress_of_one_request_ignores_another`: two reads on two graphs in
  parallel; each `RequestProgress` sees only its own `read.step` signals.
- `taking_the_host_lock_inside_a_request_lock_panics` (debug only,
  `#[should_panic]`).
- `admission_shares_the_models_snapshot`: two admitted requests hold
  `Arc::ptr_eq` models until one trains.
- Existing training, estimate and queue tests stay green.

## 5. Queries during reads (C3)

Already allowed (queries take the graph's read lock per call, the read
holds only its write slot). Consistent because the reader's stage is
private until a sequence ends.

Tests:
- `context-daemon/src/host/tests/concurrent.rs`
  `queries_during_a_read_see_a_valid_graph`: tenant A reads 300 lines of
  the corpus (`Split::Lines`, < 1 s); tenant B loops `Command::Validate`
  and `Command::Search` for line 1 until A ends. Every report has no
  errors and no retention violations; once line 1 is found as a vertex,
  every later search finds it again.
- Pending inputs (C4): `RequestProgress` keeps the `read.done` tokens of
  its read; queries and `list` get a `PendingInputs` snapshot from the host
  (`Graphs::execute_with`), retention counts them as inputs, and reports
  list them (`ValidationReport.pending_inputs`, `InputList.pending`,
  `GraphSummary.pending_inputs`). They end with the request, after the
  inputs are recorded. `concurrent.rs`
  `concurrent_real_fixture_lines_expose_unpublished_inputs` validates while
  the read is held after line 1;
  `validate_after_a_read_sees_the_pending_inputs_as_recorded` compares them
  with the recorded inputs.
- `context-read/src/tests/reader.rs`
  `the_committed_graph_changes_only_at_done`: single-threaded, a
  `from_fn` sink records `graph.read().generation()` at every read
  signal; it changes only before a `read.step` of kind `unknown` (a new
  atom) or at `read.done`.
