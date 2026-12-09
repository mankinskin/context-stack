# 07 — Walkthrough: work sites, target shape, removals, clean-up

Step by step, with the code each step touches as of `f70551f`. Every
section lists the **sites** (file, item, line), the **target** (shape and
examples, not the implementation), what is **removed**, and the
**clean-up** the step owes before its commit. Decisions taken here are
T14–T32 in README §3.

## 0. Clean-up rules for every step

1. **Removed names are gone everywhere:** code, tests, doc comments,
   READMEs, `lib.rs` diagrams. The step's report includes
   `rg -n '<name>'` over the repository without hits (plans excepted).
2. **No orphan suppressions:** delete `#[allow(dead_code)]`,
   `#[cfg_attr(not(test), allow(dead_code))]`,
   `#[allow(clippy::too_many_arguments)]` and `#[cfg(test)]`-only helpers
   that the step made unnecessary; replace parameter lists of ≥ 6 with a
   struct instead of a new `allow`.
3. **Tests follow the code:** a test of removed behaviour is deleted, not
   ignored; a test of moved behaviour moves with it (same name); a test
   of changed behaviour is rewritten to the new API in the same file.
4. **Re-exports have an end:** a `pub use` kept at an old path names the
   step that removes it in a `// until <step>` comment; E3 removes all.
5. **Docs at the site:** module docs (`//!`) describe the new state, not
   the history; history goes into the plan's results table.
6. **Files ≤ 500 lines** including tests, vertical style, no `cargo fmt`.

## Phase A — foundations

### A1 · `context-telemetry` core (GPT 6.2 Sol)

**Sites:** root `Cargo.toml` (`members`, `default-members`); new
`context-telemetry/{Cargo.toml,README.md,src/{lib,signal,sink,layer,spawn,fields,test}.rs}`.

**Target:** 01 §3–§4: `signals!`, `emit!`, `Record`, `Sink`,
`Interest`, `SinkLayer`, `attach`, `record_current`, `spawn_in`,
`Recorder`, `from_fn`, `test::{init, span}`. No configuration or file
destinations yet (D2, V1); `test::init` installs a registry with the
`SinkLayer` and a stderr console layer.

Example of the intended use, as the unit tests exercise it:

```rust
let _t = context_telemetry::test::init();
let request = tracing::debug_span!("request", request = 1);
let recorder = Arc::new(Recorder::default());
attach(&request, Interest::signal::<Ping>(), recorder.clone())?;
spawn_in(request.clone(), "worker", 1 << 20, || emit!(Ping { n: 1 }))?.join().unwrap();
emit!(Ping { n: 2 });                                   // outside the span: not recorded
assert_eq!(recorder.signals::<Ping>(), [Ping { n: 1 }]);
```

**Dependencies:** `tracing`, `tracing-subscriber` (`registry`,
`env-filter`, `fmt`, `json`), `serde`; optional `ts-rs` (feature `ts`);
nothing from the workspace.

**Remove:** nothing. **Clean-up:** the crate README explains the model of
01 §2 with the diagram; the performance test of 01 §8 (uninterested
callsites are not built) is part of this step.

### A2 · terms (GPT 6 Luna, rename only)

**Sites and renames** (04 §2 table, completed):

| Site | Today | New |
|------|-------|-----|
| `context-daemon/src/session/` (8 files + `tests/`) | module `session` | module `graphs` |
| `session/mod.rs` l. 135 | `Session`, field `graphs: Mutex<HashMap<PathBuf, Arc<GraphSlot>>>` | `Graphs`, field `loaded` |
| `session/mod.rs` l. 64, `slots.rs` | `GraphSlot`, file `slots.rs` | `LoadedGraph`, file `loaded.rs` |
| `session/mod.rs` l. 105 | `Writer<'a>` | `WriteAccess<'a>` |
| `session/config.rs` | `SessionConfig` | `GraphsConfig` |
| `session/slots.rs` l. 60–288 | `open_slot`, `slot`, `drop_slot`, `writer`, `release_slot`, `create_slot`, `create_slot_with`, `slot_summary` | `find_loaded`, `loaded`, `drop_loaded`, `write_access`, `release`, `create`, `create_with`, `summary_of` |
| `host/state.rs` l. 40, `host/tenants.rs` | `Tenant`, `State::tenants`, file `tenants.rs` | `TenantSession`, `State::sessions`, file `sessions.rs` |
| `host/state.rs` l. 180, l. 364 | `Graph`, `State::graphs` | `GraphAccess`, `State::access` |
| `host/mod.rs` l. 219, 290 | `Inner::session`, `Host::session()` | `Inner::graphs`, `Host::graphs()` |
| `tools/http/context-http/src/{lib.rs l. 176, state/mod.rs l. 44, 274, state/settings.rs l. 53, state/execute.rs l. 154}`, `tests/common/mod.rs` l. 260 | `session_config()`, `session()` | `graphs_config()`, `graphs()` |
| `context-api/src/daemon/client/auth.rs` l. 51, `client/mod.rs` l. 57, 122 | client-side `Tenant` (credential and renewal) | `TenantCredential` |
| `tools/cli/context-cli/tests/guard.rs` l. 16–17, 213–237 | bans `Session::new(` | bans `Graphs::new(`, `GraphsConfig` |

**Kept on purpose:** wire names (`tenant`, `TenantId`, `Control::Hello`,
`too_many_tenants`), `Caller::Tenant` (a caller *is* a tenant), and
`context-http/src/mcp/sessions.rs` (MCP protocol sessions; its module doc
gets one line: "each MCP session registers one tenant, so it has one
`TenantSession`", which is how Q4 holds for MCP chats).

**Docs:** `graphs/mod.rs` doc of `LoadedGraph` replaces "the reader
commits per step under its write lock" by "the reader writes the graph
only to add atoms and to commit a finished sequence; queries see the
committed graph"; `host/mod.rs` gets the terms paragraph of README §1.5.

**Remove:** nothing. **Clean-up:** `rg '\bSession\b|SessionConfig|GraphSlot|\bTenant\b' context-daemon tools context-api/src`
has only the kept hits above; old names get no re-exports (all users are
in the workspace).

### A3 · inputs in `context-api` (Sonnet 5.5; security review after)

**Sites:**

| Site | Now | After |
|------|-----|-------|
| `context-api/src/util/split.rs` (`split_each`, 47 lines) | splitter with end offsets for R5 | moved to `input/split.rs`; `pub use` at the old path `// until E3` (`progress::plan_read` still uses it) |
| new `context-api/src/input/{mod,files,tests}.rs` | — | `Sequence`, `split`, `normalize`, `read_text`, `resolve_files` |
| `tools/mcp/context-mcp/src/server/files.rs` l. 76–121 (`read_files`, `read_file`) | own path check, UTF-8 check | one call `input::resolve_files(inputs, allow_fs)`; both functions removed |
| `tools/cli/context-cli/src/input.rs` l. 131–150 (`read_file`, `text_input`) | own UTF-8 check | `input::read_text(path, label)`; `walk`, glob, stdin rules stay (CLI policy) |
| `context-daemon/src/host/execute.rs` `Inner::execute` (l. 255) | `Work` from the raw command | first line: `let request = request.map_command(input::normalize)?;` |
| `host/work_context.rs` l. 31, 50–63 | `input_file_sizes`, `file_input_size` | removed; `WorkContext::file_input_sizes` removed |
| `work/model.rs` l. 45–80, 270–310, 440–470 | `Phase::Resolving`, `WorkSize::ResolveInputs`, `ReadInputSize::FileByteUpperBound`, `resolution_size`, `PhaseWork::resolution_total`, `ReaderSlots::resolve` | removed; `WorkSize::ReadInputs(Vec<f64>)` (chars per sequence) |
| `work/transition.rs` l. 9, 51, 165, 262–300, 398, 420; `work/defaults.rs` l. 29, 53 | `Kind::Resolve`, `Active::Resolving` | removed |
| `session/run.rs` l. 98–122, 189–208 | `resolve_read_inputs` | `let sequences = input::split(inputs, split)?;` |
| `ops/read.rs` l. 43–200, 395–477 | `Item`, `resolve_inputs*`, `check_file`, `file_input_size`, `split_into`, tests `splitting`, `signals_report_actual_split_items`, `file_access` | `Item` → `context_api::input::Sequence`; the rest removed (tests move, see below) |
| `ops/read/resolution.rs`, `resolution_tests.rs`; `work/tests/{resolution,live_resolution}.rs`; `host/tests/resolution.rs`; `session/tests/resolution.rs` | resolution phase and its tests | deleted |
| `ReadSignal::{Resolving, ResolutionProgress, Resolved}` (`ops/read.rs` l. 58–66), `host/read_progress.rs` l. 27–29 | signals | removed |

**Target (`context-api/src/input/mod.rs`):**

```rust
pub struct Sequence { pub label: String, pub text: String }
impl Sequence { pub fn into_input(self) -> Input /* Text { label: Some(label), text } */; }

/// Texts → sequences (`name:line` labels); `Input::File` is `InvalidInput`.
pub fn split(inputs: Vec<Input>, split: Split) -> Result<Vec<Sequence>, ApiError>;
/// The canonical form of `read`/`create`: one `Input::Text` per sequence,
/// `split: None`. Other commands pass unchanged. `split(normalize(c)) == split(c)`.
pub fn normalize(command: Command) -> Result<Command, ApiError>;
/// A file's text (UTF-8 checked), labelled; no root check (CLI).
pub fn read_text(path: &Path, label: &str) -> Result<Input, ApiError>;
/// Replace every `Input::File` below `root` by its text (MCP); `None` refuses.
pub fn resolve_files(inputs: Vec<Input>, root: Option<&Path>) -> Result<Vec<Input>, ApiError>;
```

Why `normalize` (T14): the host normalizes once at admission, so `Work`
counts the exact chars of every sequence with the existing
`Input::Text` arm, and `Graphs::run` keeps calling `split` (identity on
the canonical form, so `Graphs` used directly in tests still splits).
Splitting happens in one function; the protocol is unchanged (Q2).

`GraphsConfig::allow_fs` **stays**: it still guards graph references by
path (`slots.rs` l. 219, `check_graph_ref`); its doc says so.

**Tests:** 04 §1, plus `normalize_is_idempotent_for_split` (labels and
texts of `split(normalize(c))` equal `split(c)` for `None`, `Lines`,
`Paragraphs`, CRLF, empty text) and `host/tests/inputs.rs`
`a_file_input_is_rejected_by_the_daemon`.

**Clean-up:** `ResolutionProgress`, `PROGRESS_INTERVAL` users in
resolution, `ReaderSlots::new`'s `resolve` slot index arithmetic (slots
start at the load prefix), and `ops/read.rs`'s `fs`/`io::Read`/`PathBuf`
imports go. `work/model.rs` drops below 450 lines.

## Phase B — algorithm crates

### B1 · `context-read` `Reader` (Sonnet 5.5)

**Sites:** `context-read/src/read.rs` l. 82–97 (`read_traced`,
`read_observed`), `src/lib.rs` l. 10–17 (exports), new `src/reader.rs`,
`src/tests/observed.rs` (→ `src/tests/reader.rs`),
`tests/reader_behavior.rs` l. 275, 301, 375, `src/bin/read_scaling.rs`
l. 19, 67, 112, 117, `benches/*`, `README.md`, `Cargo.toml`.

**Target:** 02 §2. Callers after the step:

```rust
// tests/reader_behavior.rs (was read_traced)
let trace = context_telemetry::test::span("trace_scenario");
Reader::new(&graph).read(case.input);
let steps: Vec<ReadStep> = trace.signals();          // recorded on the test span
// bin/read_scaling.rs (was read_observed with a closure)
let span = tracing::info_span!("scaling");
attach(&span, Interest::signal::<ReadStep>(), Arc::new(from_fn(|r| { /* time per step */ })))?;
span.in_scope(|| Reader::new(&graph).read(&input));
```

`read_steps` and `StepView` stay `pub(crate)` (the per-step tests in
`src/tests/steps.rs` use `handle`/`root`); `Reader` is a thin frame
around it and holds only the graph.

**Remove:** `read_traced`, `read_observed` (no deprecation: all callers
are in the workspace; the daemon's call is switched to `Reader` in this
step, one line in `ops/read.rs` (after A3), behaviour unchanged: the
daemon's progress callback becomes a temporary `from_fn` sink attached
in `read_items` until C1). The empty
untracked `src/legacy/tests/` directory.

**Clean-up:** `src/tests/observed.rs` becomes the `Reader` tests (02 §3)
— the old assertion "observed steps equal traced steps" becomes
`reader_read_equals_read`. README API section shows `read`, `Reader`,
`read_set` and the read signals. If an order of `read_set` diverges from the
oracle (Q3): the test lists the scenarios in an `#[ignore = "..."]`
companion test and the step reports them; no reader change.

### B2 · `context_search::lookup` (GPT 6 Luna)

**Sites:** `context-daemon/src/ops/search.rs` l. 91–139 (`Found`,
`find`), l. 141–148 (`Found::response`), test `outcomes` l. 246–270;
new `context-search/src/lookup.rs`, `src/tests/lookup.rs`, `lib.rs`
export.

**Target:** 03 §1 with `Partial { response, matched }` where `matched`
is computed in `lookup` (`checkpoint_position - query_start`, today
`Found::outcome` l. 186–188), so no caller reads cursor positions.
Signature on the committed graph type the daemon holds:

```rust
pub fn lookup(graph: &PositionedGraph, query: &str) -> Result<Lookup, SearchError>;
```

`ops/search.rs` keeps `Found::outcome` renamed to a free
`outcome(graph, &Lookup, query_chars, label_width)` until B3 moves it.

**Remove:** `Found`, `find`. **Clean-up:** the daemon test `outcomes`
moves to `context-search/src/tests/lookup.rs` and asserts `Lookup`
variants (same inputs: `""`, `"zaxz"`, `"abca"`, `"bcab"`, `"cabb"`).

### B3 · crates `context-render`, `context-format` (Sonnet 5.5, move only)

Refined boundary (T15–T17): presentation of graph objects as protocol
types goes to `context-render`, including the search result and vertex
info, so `ops/` keeps no presentation; `context-format` depends on
`context-render`, never the reverse.

| From (`context-daemon/src/`) | To |
|------------------------------|----|
| `ops/mod.rs` `View { name, graph, meta }` | `context_render::GraphView { name, graph, inputs: &[InputRecord] }` (render reads only `meta.inputs`) |
| `ascii_graph.rs` (369) | `context-render/src/ascii.rs` |
| `ops/text.rs` (223) | `context-render/src/text.rs` |
| `ops/render/{mod,tests}.rs` | `context-render/src/render/{mod,tests}.rs` |
| `ops/info.rs` (`inputs`, `parents`, `vertex`, `validate`, tests) | `context-render/src/info.rs` |
| `ops/search.rs` (`search`, `outcome`, `path_info`) | `context-render/src/search.rs`: `search_result(view, &Lookup, SearchView, &Limits) -> SearchResult` |
| `store/file.rs` l. 44–230 (`MAGIC`, `FORMAT_VERSION`, `GraphMeta`, `now`, `encode`, `decode`, `check_inputs`) | `context-format/src/native.rs` |
| `base64.rs` | `context-format/src/base64.rs` |
| `ops/export.rs` | `context-format/src/{export,import}.rs`; `export(view, meta, format, gate, cap)` |

`store/file.rs` keeps `read_meta`/`read` (file I/O) and re-exports
`GraphMeta` (`// until E3`). `ops/` afterwards: `mod.rs` (dispatch of
query commands to the crates), `read.rs` (until C1 thins it).

**Remove:** the `ascii_dag` dependency of `context-daemon` and the moved
files. **Clean-up:** move checks of 06 §2; `ops/mod.rs` doc says "mapping
of commands to the algorithm, render and format crates". Guard in
`tools/cli/context-cli/tests/guard.rs`: `context-api` does not depend on
either crate; `context-render` does not depend on `context-format`.

## Phase C — the thin daemon

### C1 · thin `ops`, no signal plumbing (Sonnet 5.5)

**Sites:**

| Site | Now | After |
|------|-----|-------|
| `ops/read.rs` `ReadSignal`, `SignalSink`, `Emitter`, `PROGRESS_INTERVAL`, `read_items` (l. 54–330), tests `progress_is_throttled`, `progress_counts_chars` | daemon loop, throttle | `read(graph, meta, sequences, steps) -> ReadOutcome` (04 §3, ~80 lines); `step_info` maps decoded `ReadStep` to `StepInfo` |
| `session/exec.rs` l. 35–48, l. 70–76 | `execute_observed`, `execute_signals`, `execute_with(.., observed, signals)`; `thread::Builder` | one `execute(request)`; the command thread is started by `spawn_in(Span::current(), "context-command", COMMAND_STACK_SIZE, ..)` so it runs inside the caller's request span |
| `session/run.rs` l. 31–36 | `run(id, command, observed, signals)` | `run(command)` |
| `session/read.rs` l. 33–132 | `read`/`read_into`, 9–10 parameters, two `too_many_arguments`, `Option<Arc<GraphSlot>>`, `sink(&ReadSignal::Created)`, `progress(ReadSignal::Saving)` | `read(job: ReadJob)`, `ReadJob { graph, sequences, target: Target, save, steps }`, `enum Target { Named { create: bool }, Created(Arc<LoadedGraph>) }`; `emit!(RequestCreated { .. })`, `emit!(RequestSaving { .. })` |
| `session/backend.rs` | `impl Backend for Session` (bypasses admission) | removed; tests use `Host::backend(Caller::Anonymous)` (T19) |
| `host/execute.rs` `observer` l. 166–186 | `SignalSink` closure: `with_running` + legacy event + `notify_all` | the host opens `request_span(..)`, attaches a temporary `HostSink` (still takes the host lock until C2) and calls `graphs.execute` inside the span |
| `host/read_progress.rs` | adapts `ReadSignal` | a sink decoding read signals into the legacy `ReadProgress` event (until E3); labels from the normalized command's sequences |

**Target:**

```rust
// host/execute.rs
let span = context_telemetry::request_span(id, tenant_name, &key.location.name, command.name());
attach(&span, Interest::request(), Arc::new(HostSink::new(..)))?;    // C2: RequestProgress
let response = span.in_scope(|| self.graphs.execute(request));

// graphs/read.rs, the only reader call of the daemon
let outcome = ops::read::read(&loaded.graph, &mut meta, job.sequences, job.steps);
```

Skipped inputs come from `None` results of `read_set`, not from a
daemon-side `total == 0` check.

**Guard** (`context-daemon/tests/guard.rs`, 04 §3): banned identifiers
in `src/` plus `Cargo.toml` without `ascii_dag`; `Reader::` occurs
exactly once in `src/`; no `EventSink`/`SignalSink` parameter in
`graphs/`.

**Remove:** everything in the "Now" column above; `Session::execute_observed`
users (`session/tests/events.rs` tests of legacy `read_progress` move to
`host/tests/read_progress.rs` or are deleted if duplicated there).

**Clean-up:** `rg 'SignalSink|observed:|ReadSignal' context-daemon/src`
empty; `graphs/read.rs` without `allow`; event snapshots of
`host/tests/read_progress.rs` unchanged (the legacy event stays until E3).

### C2 · request-local progress (GPT 6.2 Sol)

**Sites:**

| Site | Now | After |
|------|-----|-------|
| `host/work_tracker.rs` (147) | `WorkTracker` in `host/` | moved to `work/tracker.rs` (pure core, `now` passed in, T18) |
| new `host/progress.rs` | — | `RequestProgress { Arc<Mutex<WorkTracker>>, clock }` (04 §4), `impl Sink`, attached to the request span instead of C1's `HostSink` |
| `host/state.rs` l. 155–165 `Running::work_tracker`; l. 196 `Graph::unloading: Option<WorkTracker>` | tracker owned in host state | `Running::progress: RequestProgress`; `unloading: Option<RequestProgress>` |
| `host/state.rs` l. 377–388 `with_running` | 13 calls (`execute.rs` 11, `leases.rs` 2) update the tracker under the host lock | removed; callers hold the `RequestProgress` returned by admission |
| `host/execute.rs` l. 98, 136, 145, 255–330, 333–390 | `self.with_running(&key, run, \|r\| r.work_tracker.…)` | `progress.load_ready(..)`, `progress.apply(..)`, `progress.complete_save(..)` |
| `host/admission.rs` l. 176 `queue_write` (7 parameters + `allow`) and `admit_query` | return `u64` | take `Ticket`-like `AdmitRequest { tenant, access, work, lease, request }`; return `Admitted { run, progress }` |
| `host/guards.rs` `RunGuard` | finishes via host state | holds `progress`; `finish(success)` outside the host lock, then trains under it |
| `State::models: HashMap<ModelKey, Models>` (l. 365) | copied into each tracker | `HashMap<ModelKey, Arc<Models>>`, snapshot at admission, `Arc::make_mut` in training |
| `work/reading.rs` `discover`, `items: Option<Vec<usize>>` | sizes learned from `Items` | sizes known from `Work` (exact since A3); `Set` only checked by `debug_assert_eq!` |
| `work/transition.rs` l. 300–320 | matches `ReadSignal` | matches `work::Event`, built by `work::Event::decode(&Record)` from read and request signals (one mapping) |
| `changed.notify_all()` in the reader observer (`execute.rs` l. 184, once per signal) | wakes every waiter per step | removed; the other `notify_all` sites (admission state changes) stay; waiters re-estimate every `HostTiming::poll` (250 ms) |

**Target call shape:**

```rust
let Admitted { run, progress } = self.queue_write(AdmitRequest { … }, opts)?;
let guard = RunGuard::new(self, &key, run, tenant, progress.clone());
attach(&span, Interest::request(), Arc::new(progress.clone()))?;
attach(&span, Interest::request(), legacy)?;                          // until E3
let response = span.in_scope(|| self.graphs.execute(request));
```

**Remove:** `host/work_tracker.rs`, `Inner::with_running`,
`WorkEvent::Read(&ReadSignal)`, the remaining `ReadSignal`.

**Clean-up:** the lock-order assertion (04 §4) and its `#[should_panic]`
test; no `allow(clippy::too_many_arguments)` in `host/`; `state.rs`
docs list what each lock guards.

### C3 · queries during reads (GPT 6 Luna)

**Sites:** `host/tests/concurrent.rs` (new),
`context-read/src/tests/reader.rs`, `graphs/mod.rs` doc.

**Resolved uncertainty:** adding an atom changes the committed
generation (`stage/overlay/handle.rs` l. 91–94: `edit.finish()` then
`stage.base_generation = base.generation().base`). The single-threaded
test therefore reads: *the generation changes only between the event
before a `Step { kind: Unknown }` and that step, or at `Done`*.

**Remove/clean-up:** none beyond the doc.

## Phase D — telemetry rollout

### D1 · move the generic logging files (Sonnet 5.5, move only)

**Sites and the rule applied** (`grep -o 'crate::[a-z_]*'` per file):

| Moves to `context-telemetry/src/` | Stays in `context-trace/src/logging/` |
|------------------------------------|----------------------------------------|
| `compact_format.rs`, `format_utils.rs`, `tracing_utils/{capture, field_visitor, panic, span_fields, special_fields, syntax, timer, writers, debug_to_json}.rs`, `tracing_utils/config/**`, `tracing_utils/formatter/**` | `typed_debug.rs` (graph types), `tracing_utils/{graph_ref, path, test_tracing}.rs` (use `crate::graph`), `tracing_utils/mod.rs` macros `init_test_tracing!` |

- `#[macro_export]` macros that move (`pretty_log!`, `compact!`,
  `debug_full!`, `impl_display_via_compact!`, `span_with_sig!`,
  `fn_signature!`) use `$crate` of `context-telemetry`;
  `context_trace` re-exports them (`pub use context_telemetry::{…};`) so
  `context-search/src/trace/key/{up,down}.rs` and `ngrams` compile
  unchanged.
- `debug_to_json.rs` (766 lines) moves unchanged, then is split into a
  folder in a second, separate commit of the step (pure split).
- `context-daemon/src/logs/tracing_capture.rs` imports
  `context_telemetry::build_capture_dispatch` (both replaced by the
  request-trace sink in V1).
- The moved `TracingConfig`/`FormatConfig` loader keeps its variables
  (`LOG_FILTER`, `LOG_STDOUT*`, `TRACING_CONFIG`) in this step; D2
  folds it into `TelemetryConfig`.

**Remove:** the moved files from `context-trace`. **Clean-up:** the
`println!` in `config/loader.rs` (7), `panic.rs` (2) move with the files
and are converted in D3, not here.

### D2 · configuration, profiles, `init` (Sonnet 5.5)

**Sites:** new `context-telemetry/src/{config,init}.rs` and
`layers/{console,trace,measure}.rs`; the moved
`tracing_utils/config/{loader,types,builder}.rs` (folded into
`TelemetryConfig`); `tools/http/context-http/src/main.rs` l. 66–90 and
its `filter()` helper; `tools/mcp/context-mcp/src/main.rs` l. 76–84;
`tools/cli/context-cli/src/main.rs` (no subscriber today);
`context-trace/src/logging/tracing_utils/{mod.rs (init_test_tracing!), test_tracing.rs}`;
`context-api/src/daemon/paths/**` (`trace/` directory, `telemetry.toml`).

**Target:** 01 §5. Each binary has exactly one call:

```rust
// context-http daemon run
let config = context_telemetry::load(Profile::for_build(), &Locations::daemon(&paths), Overrides::from(&args));
let _telemetry = context_telemetry::init(config)?;     // handle kept for `configure`
```

`init_test_tracing!()` becomes a wrapper of `test::span(test_name)`
(until E3); per-test files appear only on failure or with
`CONTEXT_TRACE=1` (Q7).

**Remove:** the three `tracing_subscriber::fmt()` builders, `filter()`,
the separate `TracingConfig::from_env`/`load` entry points (their
variables map to the new ones with a `warn`). **Clean-up:** guards
(01 §8) green; the binaries' READMEs and the root README document the
profiles and `CONTEXT_*` variables; the test suites' wall time does not
grow (compare `cargo test` timings before and after).

### D3 · coverage in the daemon, `context-api` and binaries (Sonnet 5.5)

**Sites:** `context-daemon/src/host/{execute,admission,leases,lifecycle,sessions,wait}.rs`,
`graphs/{lifecycle,exec}.rs`, `work/transition.rs`,
`context-api/src/daemon/connect/**`, the binaries' existing events
(field constants); the `println!`/`eprintln!` in library code
(`context-telemetry` loader and panic hook after D1,
`context-trace/src/logging/typed_debug.rs`, `test_tracing.rs`). The
algorithm crates get their spans and signals in B1 (read), V2 (graph),
V3 (search, insert).

**Examples of the target at sites:**

```rust
// host/mod.rs: every host thread runs in the host span
let host_span = tracing::info_span!("host", host = id);
context_telemetry::spawn_in(host_span.clone(), "context-reaper", STACK, move || reaper.run())?;
// host/admission.rs, one signal per decision
emit!(Admission { request: id, graph: &key.location.name, decision: Decision::Queued, position });
// graphs/lifecycle.rs
tracing::info!(graph = %name, bytes, ms = elapsed.as_millis() as u64, "graph loaded");
```

**Remove:** `println!` in library code. **Clean-up:** field names from
`context_telemetry::fields` everywhere; the coverage test of 01 §8.

### D4 · measurement destination (GPT 6 Luna)

05 §1: `measure.sample` signals at `RequestProgress::finish` (C2) and
`host/lifecycle.rs` (idle save); the `measure` destination of D2 writes
them. **Remove:** nothing left of the old 4.4 design (no extra layer
type outside `context-telemetry`).

## Phase E — progress event (redesign 4.4/5.x on the new base)

### E1 · client events as signals, `progress` event (GPT 6.2 Sol; security review after)

**Sites:**

| Site | Now | After |
|------|-----|-------|
| `graphs/mod.rs` `emit` (l. 203), `graphs/run.rs` and `graphs/read.rs` (`Event::Saved`, `Event::GraphChanged`) | calls the global `EventSink` | `emit!(GraphSaved { .. })`, `emit!(GraphChanged { .. })` |
| `host/wait.rs` `deliver` (l. 164), `broadcast` (l. 203); `host/execute.rs` `announce_busy` | build protocol events and call sinks under knowledge of tenants | `emit!(GraphBusy { .. })` at the site; a `DeliverySink` on the `host` span maps signals to `context_api::event::Event` and routes them to the tenant's channels or subscribers |
| `Graphs::set_event_sink`, `GraphStore::set_wait_sink` | wiring of sinks | removed |
| new `host/timer.rs` | — | 05 §2 |
| `context-api/src/event.rs` | no `Progress` | `Event::Progress` (redesign 02 §5) |

**Clean-up:** the legacy `ReadProgress` sink stays until E3; the timer
thread joins on `Host` drop (test: no thread left after drop); a guard
bans `EventSink` outside `host/delivery.rs` and `context-api`.

### E2 · clients (Sonnet 5.5)

**Sites:** `context-api/src/display/wait.rs`, `daemon/client/watch.rs`,
`daemon/connect/reach/mod.rs`, `tools/cli/context-cli/src/{progress,shell/events.rs,run/mod.rs}`,
`tools/mcp/context-mcp/src/server/progress.rs`. Target: 05 §3.

### E3 · removals (GPT 6 Luna)

The names and files of 05 §4, plus from this plan: `host/read_progress.rs`
and the `legacy` tee in `host/execute.rs`, the `pub use` re-exports marked
`// until E3` (`util::split`, `store::file::GraphMeta`), `split_each`'s
end offset (`input/split.rs`), `Event::ReadProgress`, `Wait`, `WaitEnd`
and their users in the file list of `rg -l 'plan_read|ProgressTracker|ReadPlan|DaemonStart|read_progress'`
(31 files at `f70551f`). Test: `context-daemon/tests/guard.rs` gains the
removed names.

### E4 · docs and live check (GPT 6 Luna + coordinator)

05 §5.

## Phase F — fast tests

### F1 · slow tests (GPT 6 Luna)

| Test | Why slow | Target |
|------|----------|--------|
| `graphs/tests/mod.rs` `deeply_nested_reads_do_not_overflow` (2.7 s) | reads a run of 300 `a` (nesting depth 300) | smallest run length `n` for which running the command inline on the caller's 64 KiB thread overflows (find by bisection, record `n`); keep the caller stack, use `n` + margin |
| `tools/cli/context-cli/src/backend/tests.rs` `a_large_read_is_one_request` (2 × 2 MiB, l. 121) | inputs must exceed `STREAM_THRESHOLD` (1 MiB) | call `execute_remote_with(remote, request, 4096, …)` (exists, `remote.rs` l. 33; `a_framed_read_shows_one_progress_stream` already passes `100`) with ~8 KiB inputs; same assertions |
| rest of the CLI `backend::tests` binary | unknown | measure each test with `-Z unstable-options --report-time`; fix what exceeds the budget the same way (thresholds and sizes as parameters, never sleeps) |

Mutation check: with the command thread removed (run inline) the first
test must abort; with framing disabled the second must fail.

## Phase V — traces for the viewer

Steps V1–V4 and their sites, tests and verification: [08_TRACES.md](08_TRACES.md) §5.
Sites in short:

- **V1:** `context-telemetry/src/layers/trace.rs` (trace/v1 writer,
  shared by the process trace and the request sink),
  `context-daemon/src/logs/{mod,log_parser/**,cleanup}.rs` (parser on
  trace/v1; ANSI and pretty-JSON code removed; retention),
  `logs/tracing_capture.rs` (removed: replaced by the request-trace
  sink), `host/execute.rs` (attach the request-trace sink per profile),
  `context-api/src/types/logs.rs` (`LogFileInfo` fields of 08 §4;
  `TraceSummary` removed).
- **V2:** the edit helpers of `context-trace/src/positioned/**` (the
  only mutation path), `context-read/src/stage/overlay/handle.rs` l. 76
  (`atom`) and l. 128 (`commit`); `context_trace::positioned::replay`
  (test-api); `context-read/tests/trace_replay.rs`.
- **V3:** `context-read/src/{expand,forward}.rs`,
  `context-search/src/search/**` (parent climb, sibling comparison, end),
  `context-insert/src/insert/**` (split, join).
- **V4:** `context-api/src/{event.rs,control/**}` (topic `trace`,
  `Event::Trace`), `host/delivery.rs`, `packages/context-types`.
