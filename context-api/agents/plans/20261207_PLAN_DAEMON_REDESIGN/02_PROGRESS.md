# 02 — Progress: cost models, blocking, one event

## 1. Today (what is replaced)

| Piece | Where | Replaced by |
|-------|-------|-------------|
| `ReadPlan`, `plan_read` (mirror of the reader's split) | `context-api/src/progress/mod.rs`; used by `daemon/host/{cost,admission,state}.rs`, `context-cli/src/{run,progress,backend/remote}.rs` | the request's char total at admission, item sizes from the reader's `Items` signal (§3) |
| `ProgressTracker` (window rate, cost exponent fit, displayed-ETA anchor, `round_eta`) | `context-api/src/progress/{tracker,estimate}.rs`; run in the daemon, the CLI and MCP | one `WorkTracker` per request in `context-daemon` (§4); the fit moves into `CostCurve` |
| `Cost { Zero, Chars, Save, Unknown }`, `Rates { load, save, read }` | `daemon/host/cost.rs` | `Work` with a `CostCurve` per kind and graph (§4) |
| `read_progress`, `wait`, `wait_end` events | `context-api/src/event.rs` | `progress` event (§5) |
| Loading request sends nothing; requests on its load get `wait(loading)` (M2) | `daemon/host/execute.rs` (`ensure_loaded`) | phase `loading` for the loader, `blocked(loading)` for the others (D7) |
| MCP forwarder counting waits + chars (M1) | `context-mcp/src/server/progress.rs` | elapsed/total mapping (§6) |
| Time text in four places, one rounding | `util::time::approx`, `round_eta`, CLI `progress/line.rs` `elapsed`, `daemon/status.rs` `duration`, MCP `eta_text` | `context_api::display` (§7) |

## 2. Terms

- **Work** of a request: everything the daemon does for it after
  admission, as a sequence of **phases**: `loading`, `reading`, `running`,
  `saving`. Before the request reaches the daemon, the client may show
  `starting` (D14).
- **Blocked:** time in which another request, an exclusive lease or a
  close holds the request up. Reasons: `writer_queue`, `exclusive_lease`,
  `lease_upgrade`, `closing`, `file_lock`, `loading` (another request
  loads the graph). It has a holder, a queue position and a remaining
  time — the remaining time of the work it waits for.
- **Remaining** = remaining blocked time + remaining time of the current
  phase + estimates of the later phases. **Total** = elapsed + remaining.

## 3. Reader signals (4.1)

`ops/read.rs` (in `context-daemon` after 2.2) reports to a callback instead
of building `Event`s:

- `Items { items: [(label, chars)] }` once, after the inputs are split —
  the reader's own split;
- `Item { index }` when an item starts;
- `Chars { done }` throttled (100 ms, as today), chars of the request;
- `Saving` when the read starts saving.

Until 5.1 the daemon turns these into today's `read_progress` events, so
clients keep working between the phases. The reader reports chars only
(D19): `reading` is measured in chars, `loading`/`saving` in file bytes.

## 4. Cost models (4.2–4.4, `context-daemon/src/work/`)

```rust
enum Phase { Loading, Reading, Running, Saving }
enum Kind { Load, Save, Read, Search, Vertex, Render, Info, Inputs, List, New, Delete, … }

struct CostCurve {         // t ≈ c·xᵖ over a size measure x, fitted from samples
    c: f64, p: f64,        // defaults per Kind until fitted
    samples: …,            // bounded, newest first
}
struct Models {            // per graph: one CostCurve per Kind
    curves: HashMap<Kind, CostCurve>,
}
struct Work { phases: Vec<(Phase, Kind, Size)> }   // built at admission
```

- **One fitter for every kind** (D9): least squares of `ln t` over `ln x`,
  `p` clamped to `[1, 3.5]` for reads and `[0, 3.5]` otherwise; the
  code of today's exponent fit (`progress/tracker.rs` `exponent`) moves
  here and is generalized. With a constant size measure the fit reduces to
  a moving average of `t`.
- **Size measure per kind:**

  | Kind | Phase | x |
  |------|-------|---|
  | Load, Save | loading, saving | graph file bytes |
  | Resolve | resolving (internal only) | UTF-8 input bytes, including file bytes |
  | Read | reading | chars of the item (the curve restarts per item, D8); the request's items are summed |
  | Search | running | query chars (graph size is constant per graph) |
  | Vertex, Render, Info, Inputs, List | running | the requested size (`limit`, depth, …) where the command has one, else 1 |
  | New, Delete, Open, Close, Create, ReadCreate | running/saving | 1 (moving average) |

- **Live refinement of a read:** during an item, the current item's
  remaining time comes from the item's own checkpoints (today's
  log-spaced checkpoints and extrapolation limit of 5×), and the curve of
  the graph is updated when the item ends.
- **Pre-item resolution:** `Read` resolves and splits after any load;
  `Create` resolves and splits before graph creation. The internal resolving
  phase ends when resolution succeeds, and creation ends when the slot is
  created. Input byte sizes provide the initial resolution estimate; actual
  resolved bytes and elapsed time train it only on successful requests.
  `Create` and missing-graph `ReadCreate` have separate models: the latter
  also saves an empty graph during creation.
  A new graph's final save size starts with a rough estimate from request
  bytes and is refined with actual resolved bytes. Existing graphs use the
  known file size; a `Create` overwrite instead estimates its replacement.
  Until an item starts, no elapsed time is deducted from reader work; after
  `Items`, the reader's actual item sizes replace the admission estimates.
  Refine the rough initial resolution estimate using signals from actual
  resolution, without duplicating the splitting algorithm.
  Empty inputs do not train a size-based curve. These internal boundaries
  produce no new public events before 5.1.
- **Defaults:** constants in `work/defaults.rs` per kind. Measured
  bootstraps, their boundaries and limitations, and remaining unmeasured
  values are documented in 03 §5; later replace them with functions derived
  from records and the algorithms' complexity (README §6).
- **`WorkTracker`**, one per admitted request: phases, current phase with
  start time and amount done, `remaining(now)`.
- **Blocked estimates (4.3):** behind a writer = the writer's
  `remaining(now)` + the full work estimates of the requests ahead; behind
  an exclusive lease = the holder's running work, else the lease's
  expiry; behind a close = the close's remaining work; behind a load =
  the load's remaining time. Never `None`. `status` (`QueueEntry.eta_ms`),
  `GraphBusy.eta_ms` and the `Busy` error read the same trackers.
- **Debug records (4.4, `cfg(debug_assertions)` only):** after every phase
  the daemon appends `{time, graph, kind, x, seconds, c, p}` as one JSON
  line to `measurements.jsonl` in the store's daemon directory
  (`DaemonPaths`, mode `0600`); estimates never read it. Release builds
  write nothing.

## 5. The `progress` event (5.1)

```rust
Event::Progress {
    request_id: Option<u64>,
    graph: String,
    phase: ProgressPhase,       // starting | blocked | loading | reading | running | saving
    elapsed_ms: u64,            // since the daemon received the request
    remaining_ms: u64,          // whole request, blocked time included
    amount: Option<Amount>,     // { done, total, unit } of the current phase:
                                // unit = chars (reading) | bytes (loading, saving) (D19)
    item: Option<ItemProgress>, // reading: { index, count, label }
    blocked: Option<Blocked>,   // phase == blocked: { reason, holder, position }
}
```

- Sent to the request's sink (or its tenant's channels, as today) at every
  phase change, at every change of the blocking reason or position, and
  every `HostTiming::progress` (1 s) — one timer thread per `Host` walks
  the active trackers.
- No `wait_end`: the next event or the response ends a phase.
- `GraphBusy` stays (to the other leaseholders) with `eta_ms` from the
  models.
- Protocol 1 (D16): additive; receivers map unknown events to `Unknown`.
  TypeScript bindings regenerated (`packages/context-types`).

## 6. Clients (5.2)

- **`context_api::progress::ProgressView`** — the only client-side
  progress logic: the last event plus its receive time; `at(now)` gives
  elapsed (`elapsed_ms + (now − received)`) and remaining
  (`remaining_ms − (now − received)`, not below 0). Only the client's
  clock is used.
- **`starting`** (D14): `connect` emits `progress` events with phase
  `starting` to the caller's sink while it waits for a daemon it started,
  with a default start estimate.
- **CLI:** redraws `ProgressView::at(now)` every tick on a terminal; in
  line mode prints each phase change and blocking reason once. One request
  per read (3.4), so no group mapping.
- **MCP:** per event one notification: `progress` = elapsed seconds (ms
  precision), `total` = elapsed + remaining seconds, `message` =
  `display::progress_text`. Elapsed grows between events, so `progress`
  increases as the MCP specification requires.
- **WebSocket / viewer:** the event as is.
- **Older binaries:** not supported (D20): all binaries are assumed to be
  the same build, so clients need no fallback for a daemon without
  `progress` events or the multi-input read.

## 7. Display (1.2 moves, 3.3 exact, 5.2 extends)

`context_api::display` (`context-api/src/display/`):

- `time.rs`: `duration_text(Duration)`, exact (`0.4s`, `47s`, `2m 03s`,
  `1h 02m 03s`); replaces `util::time::approx`, the CLI's `elapsed` and
  status `duration`, MCP's `eta_text`; `round_eta` is deleted (3.3).
  1.2 first moves `approx` here unchanged.
- `holder.rs`: `holder_text`; `wait.rs`: today's `wait_text` until 5.3
  removes it (1.2 moves both here, `pub use` at the old paths).
- `amount.rs`: `12.0 MB`, `3.1M chars` (5.2).
- `progress.rs` (5.2): `progress_text(&ProgressView, now)`, e.g.
  `loading graph test · 18.2 of 24.0 MB · 1s left`,
  `reading 2/5 chapter-02.txt · 3.1M of 12.0M chars · 1m 04s left`,
  `blocked on test: write by mcp-http:laptop:VS Code · 1 ahead · 41s left`.

## 8. How the findings are resolved

| Finding | Resolved by |
|---------|-------------|
| M1 fake read progress while queued | 5.1/5.2: a blocked request sends `blocked` events; MCP maps elapsed/total, no offsets. Test: a blocked read's notifications all say `blocked` until the writer ends, `progress` strictly increases, `total ≥ progress`. |
| M2 no "loading graph" progress | 3.2 (every tool forwards progress) and 5.1 (`loading` for the loader, `blocked(loading)` for the others). Tests: a request on a closed graph gets `loading` with the file's bytes; a concurrent one gets `blocked` with reason `loading`; `context_search` with a progress token forwards both. |
| M3 doubled kind, `pid 0` | 3.1 |
