# Plan: thin daemon, read-set API, unified telemetry

**Date:** 2026-12-09 · **Status:** 📝 planned; all decisions locked (Q1–Q8
accepted 2026-12-09; telemetry is one `tracing` mechanism, T23–T32) ·
**Continues:** [20261207_PLAN_DAEMON_REDESIGN](../20261207_PLAN_DAEMON_REDESIGN/README.md)
(Phases 1–4.3 done); its open step 4.4 and Phase 5 move to
[05_PROGRESS_EVENT.md](05_PROGRESS_EVENT.md) and are sequenced with this
plan's steps.

| File | Content |
|------|---------|
| README.md | Goal, findings, decisions, target architecture, ownership, order, review items |
| [01_TELEMETRY.md](01_TELEMETRY.md) | One mechanism: `tracing` events, spans and typed signals; sinks on spans; destinations; profiles and configuration; conventions |
| [02_READER.md](02_READER.md) | `context-read`: `Reader`, `read_set`, read signals |
| [03_ALGORITHM_CRATES.md](03_ALGORITHM_CRATES.md) | `context_search::lookup`; new crates `context-render` and `context-format` |
| [04_DAEMON.md](04_DAEMON.md) | Inputs in `context-api`; terms and ownership; thin `ops`; request-local progress; queries during reads |
| [05_PROGRESS_EVENT.md](05_PROGRESS_EVENT.md) | Extracted from the redesign: measurement records (4.4) and the `progress` event (5.1–5.4), adapted |
| [06_STEPS.md](06_STEPS.md) | Steps with files, tests, models; verification; delegation; results |
| [07_WALKTHROUGH.md](07_WALKTHROUGH.md) | Per step: exact work sites, target shape with examples, removals, clean-up rules |
| [08_TRACES.md](08_TRACES.md) | trace/v1, request traces, the log commands, signals for the viewer, completeness test (steps V1–V4) |

## 1. Goal

1. **The daemon is a transport.** It starts calls of the algorithm crates,
   maps protocol types, synchronizes access to graphs, persists graphs and
   relays telemetry. It contains no algorithm logic: no loop over input
   sequences, no splitting, no search classification, no rendering, no
   file codecs.
2. **`context-read` reads one sequence or an unordered set of sequences**
   and reports only through `tracing` spans and signals. Signatures of
   the algorithm carry no progress parameters or callbacks.
3. **Inputs are prepared in `context-api`:** files are read by clients,
   texts are split into sequences by one `context_api::input` module.
4. **Presentation and formats live in their own crates:** `context-render`
   (labels, ascii/dot/mermaid/json, size gate) and `context-format`
   (`.ctx` codec, interchange v3 documents).
5. **Clear terms:** a *tenant session* is a client's state in the daemon;
   a *loaded graph* is the daemon's one in-memory copy of a graph; *graph
   access* is the per-graph synchronization. One loaded graph is shared by
   all tenant sessions; the daemon synchronizes their access.
6. **Request-local progress:** a running request updates only its own
   tracker; the host mutex is not on the signal path. Persistent models
   are trained after a request succeeds (unchanged).
7. **One telemetry mechanism:** every log line, progress signal,
   recorded step and client event is a `tracing` event or span at its
   site; purposes differ only in the destination that captures them
   (console, maximal trace, request traces, measurements, sinks on
   spans). The maximal trace holds every event and span. Destinations
   are configured per environment (test, dev, production, client).
8. **Finish the progress event** of the redesign on this base.
9. **Traces for the viewer:** request traces in trace/v1, readable
   through the log commands and live, complete enough to replay a read's
   graph changes (08).

## 2. Findings

| # | Finding | Evidence |
|---|---------|----------|
| F1 | The read loop is in the daemon: it loops over items, calls the single-sequence reader per item, counts chars, skips empty items, throttles progress and records steps. | `context-daemon/src/ops/read.rs` `read_items` (l. 240), `Emitter` (l. 203) |
| F2 | The daemon reads files and splits texts, and R5 added a resolution phase for it, but the daemon run by `context-http` has no `allow_fs`: file inputs are read by the clients. The file branch, `ResolutionProgress`, the `Resolving`/`ResolutionProgress`/`Resolved` signals and `Kind::Resolve` are dead in production. | `ops/read.rs` l. 76–200, `ops/read/resolution.rs`; `tools/http/context-http/src/daemon/mod.rs` l. 16, `lib.rs` l. 175; clients: `tools/cli/context-cli/src/input.rs`, `tools/mcp/context-mcp/src/server/files.rs` |
| F3 | Search policy is in the daemon: unknown-atom check, `SearchError` mapping, the Vertex/InHost/Partial classification, matched chars. | `ops/search.rs` `find` (l. 108), `Found::outcome` |
| F4 | Presentation and codecs are in the daemon: render (524 lines), `ascii_graph.rs` (369), label/text helpers, export/import, the `.ctx` codec, base64. | `ops/render/`, `ascii_graph.rs`, `ops/text.rs`, `ops/export.rs`, `store/file.rs`, `base64.rs` |
| F5 | "Session" names the daemon's registry of loaded graphs and its executor, while a tenant has no session type; `host::state::Graph` is the access state, `GraphSlot` the loaded graph. The `Session` doc says the reader "commits per step under its write lock"; in fact the reader writes the shared graph only to add atoms and to commit a finished sequence. | `session/mod.rs` l. 56–64, 132–135; `host/state.rs` l. 40, 180; `context-read/src/stage/overlay/handle.rs` l. 84, 139 |
| F6 | Every reader signal takes the host mutex (`with_running`) and wakes all waiters. | `host/execute.rs` l. 166–186, `host/state.rs` l. 377 |
| F7 | Progress plumbing is threaded through signatures: `signals: Option<&SignalSink>`, `observed`, `steps: bool`. | `session/run.rs` l. 35, `session/read.rs` l. 43, 62, `ops/read.rs` l. 87 |
| F8 | Logging is not unified: 0 events in `context-search`/`-insert`/`-read`/`context-cli`, 2 in `context-daemon`, 3 in `context-api`; subscribers are built separately in two binaries; the generic logging tools sit in the graph foundation `context-trace`, which `context-api` and the clients may not depend on (redesign D1). | `rg` counts (01 §1); `tools/http/context-http/src/main.rs` l. 66–90, `tools/mcp/context-mcp/src/main.rs` l. 76; `context-trace/src/logging/` |
| F9 | The per-graph trace capture is orphaned: `capture_traced` has no caller, so `<graph>.ctx.logs/` stays empty and the log commands query nothing. Its only caller, `execute_traced`, was deleted with the old dispatcher in the v2 rewrite (`b6498cb`); that plan kept the module ("keep behind feature `logs`") but no later plan rewired it, and later moves (`c7cdf95`) carried it along unused. | `context-daemon/src/logs/tracing_capture.rs`; `git log -S'capture_traced('`; 20261126_PLAN_CONTEXT_TOOLS/01_CORE_API.md l. 29 |
| F10 | `Session` implements `Backend`, so code can execute requests without admission (only tests do). | `context-daemon/src/session/backend.rs` |
| F11 | The host lock is on the progress path beyond reader signals: 13 `with_running` calls update the tracker (load, fixed phases, save). | `host/execute.rs` (11), `host/leases.rs` (2), `host/state.rs` l. 377 |
| F13 | The legacy crates had a viewer pipeline on `tracing` (`GraphOpEvent`, `graph-replay/v1`, JSON in a string field, `path_id` correlation, a snapshot per event); the positioned crates emit nothing a viewer can use. The log parser and `LogFileInfo` flags still target that legacy format. | `context-trace-legacy/src/graph/visualization.rs` l. 650–750; `packages/context-types/src/generated/GraphOpEvent.ts`; `context-daemon/src/logs/log_parser/mod.rs` l. 1–30 |
| F14 | Three configuration surfaces for logging: `LOG_FILTER`/`LOG_STDOUT*`/`TRACING_CONFIG` (test tracing), `RUST_LOG` with per-binary defaults, none in the CLI. The old variables' compatibility support was removed in E3. | `context-trace/src/logging/tracing_utils/config/loader.rs` l. 150–315; binaries' `main.rs` |
| F12 | File reading is implemented three times (daemon, MCP, CLI), each with its own UTF-8 and path checks. | `ops/read.rs` l. 157–186, `context-mcp/src/server/files.rs` l. 98–121, `context-cli/src/input.rs` l. 131–150 |

## 3. Decisions

| # | Decision |
|---|----------|
| T1 | The daemon may: map protocol types, synchronize access, manage graph lifecycle and files, estimate work, relay telemetry. It may not: loop over sequences, split, classify searches, render, encode/decode graphs. A guard test enforces it (04 §3). |
| T2 | `context-read`'s public API is `Reader::new(&graph)` with `read(&str)` and `read_set(&[S])` (revised by T23: no observer); the reading order of a set is unspecified (the implementation keeps the given order), results are returned by input index. `read_observed` and `read_traced` are removed; `read(graph, chars)` stays as the minimal convenience call (02). |
| T3 | ~~Observer traits held in structs~~ — superseded by T23/T24 (observation is `tracing` plus sinks on spans; still never a parameter of algorithm functions). |
| T4 | Inputs: `context_api::input::{resolve_files, split}`. Clients resolve files (one implementation, used by the CLI and MCP); the daemon splits once, at admission, with the same function and rejects `Input::File`. The resolution phase, its signals and `Kind::Resolve` are removed (04 §1). |
| T5 | `context_search::lookup(graph, query) -> Lookup` owns the classification (03 §1). |
| T6 | New crates `context-render` and `context-format` (03 §2, §3). They may depend on `context-trace`, `context-search` and `context-api` (for protocol types); never on `context-daemon`; `context-api` never depends on them. |
| T7 | Terms (04 §2): **Tenant** — a client identity (wire term, unchanged). **TenantSession** — the daemon's state of one tenant (was `Tenant`). **LoadedGraph** — the one in-memory graph with its file lock (was `GraphSlot`). **Graphs** — the daemon's registry of loaded graphs and their execution (was `Session`). **GraphAccess** — per-graph synchronization: leases, running requests, writer queue (was `host::state::Graph`). **Host** — the coordinator owning all three. |
| T8 | One loaded graph per path is shared by all tenant sessions. Requests on it are synchronized by its `GraphAccess` (writes one at a time, exclusive operations drain); graph data by the graph's `RwLock`. Queries may run during a read: they see the committed graph, which is consistent (04 §5). |
| T9 | A request's progress is `RequestProgress` (`Arc<Mutex<WorkTracker>>`), shared by `Running` and a sink on the request span (T24); the signal path takes only that lock. Lock order: host state, then a request; never the reverse (debug assertion). Models are an `Arc<Models>` snapshot taken at admission; training after success is unchanged (04 §4). |
| T10 | Client events come from phase changes and a 1 s timer (redesign D11); the reader is not throttled. |
| T11 | Crate `context-telemetry` at the bottom (no graph crates): signals, sinks, `SinkLayer`, destinations, configuration and `init` for every binary and for tests. Generic files of `context-trace/src/logging/` move there with re-exports at the old paths (01). |
| T12 | Measurement records (old 4.4) are tracing events of target `context::measure`, written by a debug-only JSON layer to `measurements.jsonl` (05 §1). |
| T13 | Protocol version 1 and redesign D20 (all binaries the same build) continue. Wire names are not renamed. |
| T14 | The host normalizes `read`/`create` at admission with `context_api::input::normalize` (one `Input::Text` per sequence, `split: None`), so `Work` has exact chars; `Graphs` still calls `split`, which is the identity on the normalized form (07 A3). |
| T15 | `context_render::GraphView { name, graph, inputs }` replaces the daemon's `View`; presentation needs only the input records, not `GraphMeta` (07 B3). |
| T16 | All presentation of graph objects as protocol types lives in `context-render`: `info` (vertex, parents, inputs, validation report) and the search result (`search_result` from a `Lookup`) (07 B3). |
| T17 | `context-format` may depend on `context-render` (gate, corpus text); never the reverse. `GraphMeta` lives in `context-format`. |
| T18 | `WorkTracker` moves to `work/tracker.rs` (pure, `now` passed in); `host/progress.rs` adds only the lock and the clock (07 C2). |
| T19 | `Graphs` is not a `Backend`; every request goes through `Host` (admission, synchronization). Tests use `Host::backend(Caller::Anonymous)` (F10). |
| T20 | ~~`map` combinator~~ — superseded by T23 (no observer types to adapt). |
| T21 | `graphs` code runs inside the request span (entered on the command thread by `spawn_in`); no `RequestContext` or observer parameter; reads take a `ReadJob` struct, not parameter lists (07 C1). |
| T22 | ~~Opt-in capture flag~~ — superseded by T29. |
| T23 | **One recording mechanism:** event sites call only `tracing` (diagnostic macros, `emit!` for typed signals, spans). No callbacks, observers or `EventSink` calls in algorithm, graph or host code (01 §2). |
| T24 | **Routing by the span tree:** a sink attached to a span (`context_telemetry::attach`) receives its subtree's events on every thread that entered it (`spawn_in`). Requests, hosts and parallel tests are isolated by their spans. `Host::new` fails if the dispatcher has no `SinkLayer`. |
| T25 | **The maximal trace contains everything:** all levels and targets, every span's new/enter/exit/close with ids and parents. Console, request traces and measurements are filtered views of the same events. |
| T26 | Functional results are return values (tokens, reports); sinks only observe (progress, recorded steps, delivery, files). |
| T27 | **Typed signals** (`signals!`): stable name, target, level; flat primitive fields; `decode` from a record; declared in the emitting crate; TS types with feature `ts` (01 §3). |
| T28 | **One configuration:** `TelemetryConfig` with profiles `Test`, `Dev`, `Production`, `Client`; loading order profile → file → environment (`CONTEXT_LOG`, `CONTEXT_TRACE`, `CONTEXT_CAPTURE`, `CONTEXT_PROFILE`) → flags → runtime `configure`; legacy filter and config-path variables removed in E3 (01 §5). |
| T29 | **Request traces:** the maximal trace of one request span in trace/v1, one file per request in `<graph>.ctx.logs/`; on in `Test`/`Dev`, opt-in in `Production` (Q6); retention per graph (08 §2, §4). |
| T30 | **Log commands = read API of request traces** for the viewer (replay, paged) and agents (jq, search, analysis); wire names kept (Q8); live access through a `trace` subscription topic (08 §4). |
| T31 | **Viewer contract:** `graph.*` signals at the single mutation path (edit helpers, stage commit) plus `read.*`, `search.*`, `insert.*`; a completeness test replays the `graph.*` signals of every fixture read to the same graph (08 §3). |
| T32 | Client events (`graph_changed`, `saved`, `graph_busy`, `progress`) are signals; a sink on the host span turns them into protocol events for tenants. The 1 s progress timer emits `request.progress` with the request span as parent (T10 unchanged in timing). |

## 4. Target architecture

```text
  context-cli ─┐   context-mcp            clients: read files, render text
               │       │
               ▼       ▼
           context-api  ── input::{resolve_files, split}, protocol, client, display
               │  socket / HTTP / WebSocket
               ▼
          context-http  ── listeners, auth, routes, /v1/mcp (transport)
               │
               ▼
         context-daemon   (transport for the algorithm crates)
           host/     Host: TenantSessions, GraphAccess, admission, waits,
                     RequestProgress (sink), client delivery (sink)
           graphs/   Graphs: LoadedGraphs, load/save/unload, execute
           ops/      protocol mapping: Reader::read_set, lookup, render, format
           work/     cost models (pure core)
           store/    .ctx files, locks, atomic writes
               │
     ┌─────────┼──────────────┬──────────────┐
     ▼         ▼              ▼              ▼
 context-read  context-search context-render context-format
     ▼         ▼              (presentation) (.ctx codec, interchange)
 context-insert ─► context-trace
                         │
          context-telemetry (signals, sinks on spans, destinations, config; used by all)
```

## 5. Ownership

```text
Host
├─ sessions: TenantId → TenantSession { name, kind, pid, channels, calls }
├─ access:   path → GraphAccess { leases: TenantId → Lease,
│                                 running: [Running { progress: RequestProgress, … }],
│                                 writer, queue, loading, closing, unloading }
├─ models:   ModelKey → Arc<Models>
└─ graphs:   Graphs { path → Arc<LoadedGraph { graph: PositionedGraphRef (RwLock),
                                               meta, dirty, write: Mutex<OpenGraph + file lock> }> }
```

Example: tenant A reads `g`, tenant B searches `g`, tenant C closes `g`.

1. A's read is admitted as `g`'s writer in `GraphAccess` (host mutex, a
   few µs), then takes `LoadedGraph.write` and runs `Reader::read_set`
   without the host mutex, inside A's request span. Its `read.step`
   signals reach only the sinks on that span: A's `RequestProgress`, A's
   request trace file and, if subscribed, a viewer's live topic.
2. B's search is admitted as a query and runs at once: `lookup` takes the
   graph's read lock and sees the committed graph (the sequences A has
   finished, plus new atoms).
3. C's close takes a ticket; `GraphAccess` drains A and B, then grants it;
   `Graphs` saves and unloads `g`.

## 6. Order

```text
A1 telemetry core (signals, sinks) ──► D1 logging move ──► D2 config, profiles, init
A2 terms ─┬─► A3 inputs ─┐
          └─► B2 lookup ─┼─► B3 render/format ─┐
A1 + A3 ─────► B1 reader ┴─────────────────────┴─► C1 thin ops ─► C2 request progress (sink) ─┐
B1 + D1 ─► V2 graph signals, replay test ─► V3 search/insert signals (also after B2)           │
C1 ─► C3 queries during reads     C1 ─► F1 slow tests                                         │
C2 + D2 ─► D3 coverage (daemon, api, binaries) ─► V1 trace/v1, request traces, log commands    │
D3 ─► D4 measure destination ─► E1 client events as signals, progress event ◄─────────────────┘
E1 ─► E2 clients ─► V4 live trace topic ─► E3 removals ─► E4 docs, live check
```

Layout before behaviour (redesign D21): renames and moves (A2, B3, D1)
come before the changes that use the new names. Steps with disjoint files
run in parallel (A1 ∥ A2; D1 ∥ A3 ∥ B2; C1 ∥ V2; C2 ∥ C3 ∥ F1; D3 ∥ V3).
Details and per-step files in [06_STEPS.md](06_STEPS.md).

## 7. Where shared code lives

| Concern | One place |
|---------|-----------|
| Signals (`signals!`, `emit!`), sinks and `SinkLayer`, `spawn_in`, destinations (console, trace/v1, measure, request traces), configuration and profiles, test recording, field names | `context-telemetry` |
| Signal types | the emitting crate (`context_read::signals`, `context_search::signals`, `context_insert::signals`, `context_trace::signals` for `graph.*`, `context_daemon` for `request.*`/host) |
| Reading, listing, querying request traces | `context-daemon` (`logs/`) |
| Reading sequences and sets | `context-read` (`Reader`) |
| Search classification | `context-search` (`lookup`) |
| Labels, token text, render formats, size gate, path view, vertex info, search result | `context-render` (`GraphView`) |
| `.ctx` codec, `GraphMeta`, interchange documents, base64 | `context-format` |
| File inputs, splitting, normalization | `context-api` (`input`) |
| Time and progress text | `context-api` (`display`, redesign 02 §7) |
| Work estimates, request progress | `context-daemon` (`work`, `host/progress.rs`) |

## 8. Decisions of the review (locked 2026-12-09)

| # | Question | Decision | Step |
|---|----------|----------|------|
| Q1 | Crate names | ✅ `context-telemetry`, `context-render`, `context-format` | A1, B3 |
| Q2 | Who applies `split`? | ✅ the daemon, at admission, with `context_api::input::normalize`/`split`; the protocol keeps `split` | A3 |
| Q3 | A set read in another order does not match the oracle | ✅ record the scenarios (ignored test naming them), no reader change in B1; a fix gets its own `context-read` plan | B1 |
| Q4 | Sessions per tenant | ✅ one `TenantSession` per tenant; each MCP session already registers its own tenant | A2 |
| Q5 | Per-graph trace capture (F9) | ✅ replaced by request traces (T29) | V1 |
| Q6 | Request traces in `Production` | ✅ off, enabled by `--capture` or `configure` at run time (cost and disk); alternative: always on at `debug` (no `read.step`) | V1 |
| Q7 | Traces in tests | ✅ recorded in memory per test, written on failure (`CONTEXT_TRACE=1` writes always) — keeps suites fast; alternative: always written | D2 |
| Q8 | Names of the log commands | ✅ keep `list_logs`, `get_log`, … with trace/v1 content (protocol 1, additive); alternative: rename to `*_trace(s)` with a protocol bump | V1 |
| Q9 | Validation during a multi-sequence read (C3 finding: committed sequence roots are not yet in `GraphMeta.inputs`) | ✅ pending inputs: the host passes the running read's finished sequence tokens to queries on the graph; retention treats them as inputs (step C4, before E1) | C4 |
| — | Models | ✅ GPT 6.2 Sol, Claude Sonnet 5.5, GPT 6 Luna (no GPT 6.2 Luna) | all |
