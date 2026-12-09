# Plan: thin daemon, read-set API, unified telemetry

**Date:** 2026-12-09 · **Status:** 📝 planned; all decisions locked
(T1–T22, Q1–Q4 accepted 2026-12-09; Q5 default taken, see §8) ·
**Continues:** [20261207_PLAN_DAEMON_REDESIGN](../20261207_PLAN_DAEMON_REDESIGN/README.md)
(Phases 1–4.3 done); its open step 4.4 and Phase 5 move to
[05_PROGRESS_EVENT.md](05_PROGRESS_EVENT.md) and are sequenced with this
plan's steps.

| File | Content |
|------|---------|
| README.md | Goal, findings, decisions, target architecture, ownership, order, review items |
| [01_TELEMETRY.md](01_TELEMETRY.md) | Crate `context-telemetry`: observer traits, macros, logging setup and conventions, coverage |
| [02_READER.md](02_READER.md) | `context-read`: `Reader`, `read_set`, `ReadEvent` |
| [03_ALGORITHM_CRATES.md](03_ALGORITHM_CRATES.md) | `context_search::lookup`; new crates `context-render` and `context-format` |
| [04_DAEMON.md](04_DAEMON.md) | Inputs in `context-api`; terms and ownership; thin `ops`; request-local progress; queries during reads |
| [05_PROGRESS_EVENT.md](05_PROGRESS_EVENT.md) | Extracted from the redesign: measurement records (4.4) and the `progress` event (5.1–5.4), adapted |
| [06_STEPS.md](06_STEPS.md) | Steps with files, tests, models; verification; delegation; results |
| [07_WALKTHROUGH.md](07_WALKTHROUGH.md) | Per step: exact work sites, target shape with examples, removals, clean-up rules |

## 1. Goal

1. **The daemon is a transport.** It starts calls of the algorithm crates,
   maps protocol types, synchronizes access to graphs, persists graphs and
   relays telemetry. It contains no algorithm logic: no loop over input
   sequences, no splitting, no search classification, no rendering, no
   file codecs.
2. **`context-read` reads one sequence or an unordered set of sequences**,
   reporting to an observer held by a `Reader` struct. Signatures of the
   algorithm do not carry progress parameters.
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
7. **Unified telemetry:** one bottom-layer crate for logging setup,
   observer traits and macros; every crate logs with the same levels,
   targets and fields.
8. **Finish the progress event** of the redesign on this base.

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
| F12 | File reading is implemented three times (daemon, MCP, CLI), each with its own UTF-8 and path checks. | `ops/read.rs` l. 157–186, `context-mcp/src/server/files.rs` l. 98–121, `context-cli/src/input.rs` l. 131–150 |

## 3. Decisions

| # | Decision |
|---|----------|
| T1 | The daemon may: map protocol types, synchronize access, manage graph lifecycle and files, estimate work, relay telemetry. It may not: loop over sequences, split, classify searches, render, encode/decode graphs. A guard test enforces it (04 §3). |
| T2 | `context-read`'s public API is `Reader::new(&graph).with_observer(o)` with `read(&str)` and `read_set(&[S])`; the reading order of a set is unspecified (the implementation keeps the given order), results are returned by input index. `read_observed` and `read_traced` are removed; `read(graph, chars)` stays as the minimal convenience call (02). |
| T3 | Observation is a trait held in a struct, never a parameter of algorithm functions: `context_telemetry::Observer<E>` with `NoObserver`, `Tee`, `Recorder`, closures, `Option`, `&`/`Arc` impls; the macro `observe!` sends an event to an observer and logs it at `trace` (01 §2). |
| T4 | Inputs: `context_api::input::{resolve_files, split}`. Clients resolve files (one implementation, used by the CLI and MCP); the daemon splits once, at admission, with the same function and rejects `Input::File`. The resolution phase, its signals and `Kind::Resolve` are removed (04 §1). |
| T5 | `context_search::lookup(graph, query) -> Lookup` owns the classification (03 §1). |
| T6 | New crates `context-render` and `context-format` (03 §2, §3). They may depend on `context-trace`, `context-search` and `context-api` (for protocol types); never on `context-daemon`; `context-api` never depends on them. |
| T7 | Terms (04 §2): **Tenant** — a client identity (wire term, unchanged). **TenantSession** — the daemon's state of one tenant (was `Tenant`). **LoadedGraph** — the one in-memory graph with its file lock (was `GraphSlot`). **Graphs** — the daemon's registry of loaded graphs and their execution (was `Session`). **GraphAccess** — per-graph synchronization: leases, running requests, writer queue (was `host::state::Graph`). **Host** — the coordinator owning all three. |
| T8 | One loaded graph per path is shared by all tenant sessions. Requests on it are synchronized by its `GraphAccess` (writes one at a time, exclusive operations drain); graph data by the graph's `RwLock`. Queries may run during a read: they see the committed graph, which is consistent (04 §5). |
| T9 | A request's progress is `RequestProgress` (`Arc<Mutex<WorkTracker>>`), shared by `Running` and the request's observer; the signal path takes only that lock. Lock order: host state, then a request; never the reverse (debug assertion). Models are an `Arc<Models>` snapshot taken at admission; training after success is unchanged (04 §4). |
| T10 | Client events come from phase changes and a 1 s timer (redesign D11); the reader is not throttled. |
| T11 | Crate `context-telemetry` at the bottom (no graph crates): `init` for every binary, conventions, macros, observers, the capture layer. Generic files of `context-trace/src/logging/` move there with re-exports at the old paths (01 §4). |
| T12 | Measurement records (old 4.4) are tracing events of target `context::measure`, written by a debug-only JSON layer to `measurements.jsonl` (05 §1). |
| T13 | Protocol version 1 and redesign D20 (all binaries the same build) continue. Wire names are not renamed. |
| T14 | The host normalizes `read`/`create` at admission with `context_api::input::normalize` (one `Input::Text` per sequence, `split: None`), so `Work` has exact chars; `Graphs` still calls `split`, which is the identity on the normalized form (07 A3). |
| T15 | `context_render::GraphView { name, graph, inputs }` replaces the daemon's `View`; presentation needs only the input records, not `GraphMeta` (07 B3). |
| T16 | All presentation of graph objects as protocol types lives in `context-render`: `info` (vertex, parents, inputs, validation report) and the search result (`search_result` from a `Lookup`) (07 B3). |
| T17 | `context-format` may depend on `context-render` (gate, corpus text); never the reverse. `GraphMeta` lives in `context-format`. |
| T18 | `WorkTracker` moves to `work/tracker.rs` (pure, `now` passed in); `host/progress.rs` adds only the lock and the clock (07 C2). |
| T19 | `Graphs` is not a `Backend`; every request goes through `Host` (admission, synchronization). Tests use `Host::backend(Caller::Anonymous)` (F10). |
| T20 | `context_telemetry::map(observer, f)` adapts event types (algorithm event → request event) without closures at call sites. |
| T21 | `graphs` reports through `RequestContext { observer: &dyn Observer<RequestEvent> }` with `RequestEvent { Created, Read(ReadEvent), Saving }`; reads take a `ReadJob` struct, not parameter lists (07 C1). |
| T22 | Per-graph trace capture (F9) is wired in D3 as an opt-in (`GraphsConfig::capture`, `context-http daemon run --capture`), default off (Q5). |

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
                     RequestProgress, events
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
          context-telemetry (observers, macros, logging setup; used by all)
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
   without the host mutex. Its steps update only A's `RequestProgress`.
2. B's search is admitted as a query and runs at once: `lookup` takes the
   graph's read lock and sees the committed graph (the sequences A has
   finished, plus new atoms).
3. C's close takes a ticket; `GraphAccess` drains A and B, then grants it;
   `Graphs` saves and unloads `g`.

## 6. Order

```text
A1 telemetry crate ─┬─► D1 logging move ─► D2 init ──────────────────────────┐
                    └─► B1 reader ──────────────────────────┐                │
A2 terms ─┬─► A3 inputs ────────────────────┐               │                │
          └─► B2 lookup ─► B3 render/format ┴───────────────┴─► C1 thin ops ─┤
                                                                             │
C1 ─► C2 request progress ─┐   C1 ─► C3 queries during reads   C1 ─► F1 slow tests
                           └─► D3 coverage (also after D2) ─► D4 measure events
D4 ─► E1 progress event ─► E2 clients ─► E3 removals ─► E4 docs, live check
```

Layout before behaviour (redesign D21): renames and moves (A2, B3, D1)
come before the changes that use the new names. Steps with disjoint files
run in parallel (A1 ∥ A2; D1 ∥ A3; B1 ∥ B2; C2 ∥ C3 ∥ F1). Details and
per-step files in [06_STEPS.md](06_STEPS.md).

## 7. Where shared code lives

| Concern | One place |
|---------|-----------|
| Observer traits, combinators, `observe!`, field names, log init, capture layer | `context-telemetry` |
| Reading sequences and sets; reader events | `context-read` (`Reader`, `ReadEvent`) |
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
| Q5 | Per-graph trace capture (F9) | default taken: wire it as an opt-in in D3 (T22); alternative: delete `tracing_capture.rs` and the log commands. Can be changed until D3 starts. | D3 |
| — | Models | ✅ GPT 6.2 Sol, Claude Sonnet 5.5, GPT 6 Luna (no GPT 6.2 Luna) | all |
