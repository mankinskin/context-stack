# 02 — Progress: work estimates, blocking, one event

## 1. Today (what is replaced)

| Piece | Where | Replaced by |
|-------|-------|-------------|
| `ReadPlan`, `plan_read` (mirror of the reader's split) | `context-api/src/progress/mod.rs`; used by `daemon/host/{cost,admission,state}.rs`, `context-cli/src/{run,progress,backend/remote}.rs` | item sizes from the reader's signals (§3) |
| `ProgressTracker` (chars, window rate, cost exponent fit, displayed-ETA anchor, `round_eta`) | `context-api/src/progress/{tracker,estimate}.rs`; run in the daemon (queue estimates), the CLI and MCP | one `WorkTracker` per request in `context-daemon` (§4) |
| `Cost { Zero, Chars, Save, Unknown }`, `Rates { load, save, read }` in memory | `daemon/host/cost.rs` | `Work` and `Rates` with a model for every command (§4) |
| `read_progress` (chars), `wait`, `wait_end` events | `context-api/src/event.rs` | `progress` event (§5) |
| `WaitReason::Loading` for requests waiting on another's load; nothing for the loading request (M2) | `daemon/host/execute.rs` (`ensure_loaded`) | phase `loading` for both (O7) |
| MCP forwarder counting waits + chars (M1) | `context-mcp/src/server/progress.rs` | elapsed/total mapping (§6) |
| Time text in four places, one rounding | `util::time::approx`, `progress/estimate.rs` `round_eta`, CLI `progress/line.rs` `elapsed`, `daemon/status.rs` `duration`, MCP `eta_text` | `context_api::display` (§7) |

## 2. Terms

- **Request work:** everything the daemon does for one request after
  admission: load the graph if needed, run the command (read, query, …),
  save if the command saves. It is a sequence of **phases**.
- **Phase:** `starting` (client side, O8), `loading`, `reading`, `running`
  (non-read commands), `saving`. Each phase has bytes (done/total) when it
  processes bytes, and an estimated duration.
- **Blocked:** time before or between phases in which another request, an
  exclusive lease or a close holds the request up. It has a reason, a
  holder, a queue position and an estimated remaining time — the remaining
  time of the work it waits for.
- **Remaining time** of a request = remaining blocked time + remaining time
  of the current phase + estimates of the later phases. **Total** = elapsed
  + remaining.

## 3. Reader signals in bytes (C1)

- `context-api/src/ops/read.rs` (or `context-daemon` after B1) reports
  reader progress to a callback as `ReadSignal`s instead of building
  `Event`s:
  - `Items { items: [(label, bytes)] }` once at the start, after the
    request's inputs are split — the reader's own split, not a mirror;
  - `Item { index }` when an item starts;
  - `Bytes { done }` throttled (today's 100 ms), the byte offset in the
    request, computed from the reader's char position by advancing a
    `char_indices` cursor (linear over the text, no second pass);
  - `Saving` when the read starts saving.
- Byte totals of a request are known at admission (texts arrive as
  strings; `Input::File` is resolved by the client), so admission can
  estimate the read before it starts.

## 4. Work model (C2, in `context-daemon/src/work/`)

```rust
enum Phase { Loading, Reading, Running, Saving }

struct Work {            // built at admission, for every command
    phases: Vec<PhaseCost>,
}
struct PhaseCost {
    phase: Phase,
    bytes: u64,          // 0 for phases without a byte measure
    kind: CostKind,      // which rate/history applies
}
enum CostKind { Load, Read, Save, Query(QueryKind), Fixed(Duration) }
```

| Command | Phases |
|---------|--------|
| `read`, `create` | `loading` (if not loaded, graph file bytes), `reading` (input bytes), `saving` (graph file bytes, if the save policy saves) |
| `search`, `vertex`, `render`, `info`, `inputs`, `list`, … | `loading` (if needed), `running` (history per graph and kind, O5) |
| `save`, `close` | `loading` (no), `saving` (file bytes) |
| `open` | `loading` |
| `new`, `delete` | `running` (`Fixed`, measured history; default a few ms) |

- **No `Unknown`.** Every `CostKind` has a default rate or duration before
  the first measurement (constants in `work/defaults.rs`, documented with
  how they were measured, O5).
- **Rates** (`work/rates.rs`) per graph: load and save bytes/s, read cost
  (O3: rate, or the fitted `c`, `p` per item), query durations per kind as
  moving averages. Updated after every phase from the measured duration.
  Kept per O4.
- **`WorkTracker`** (`work/tracker.rs`), one per admitted request: the
  phase list, the current phase with its start time and bytes done (from
  `ReadSignal`s and load/save hooks), and `remaining(now)` =
  current phase estimate (live: bytes left ÷ live rate blended with
  history, or the fit of O3) + later phases from `Rates`.
- **Blocked estimates** use the same trackers: blocked behind a writer =
  that writer's `remaining(now)` + the full work estimate of every
  request ahead in the queue; behind an exclusive lease = the holder's
  running work, else the lease's expiry; behind a close = the close's
  remaining work. Never `None`.
- `status` (`QueueEntry.eta_ms`), `GraphBusy.eta_ms` and the
  `ApiError::Busy` estimate read the same trackers.

## 5. The `progress` event (C3)

```rust
Event::Progress {
    request_id: Option<u64>,
    graph: String,
    phase: ProgressPhase,          // starting | blocked | loading | reading | running | saving
    elapsed_ms: u64,               // since the request was received (client: since sent)
    remaining_ms: u64,             // whole request, blocked time included
    bytes: Option<ByteProgress>,   // { done, total } of the current phase
    item: Option<ItemProgress>,    // reading: { index, count, label }
    blocked: Option<Blocked>,      // phase == blocked: { reason, holder, position }
}
```

- `BlockReason`: `writer_queue`, `exclusive_lease`, `lease_upgrade`,
  `closing`, `file_lock`. `loading` and `daemon_start` are no longer
  reasons (phases instead, O7, O8).
- Sent by the daemon to the request's sink (or its tenant's channels, as
  today) at the start of every phase, on every change of the blocking
  reason or position, and every `progress_interval` (O6, a `HostTiming`
  field) while the request is admitted or blocked — one timer thread per
  `Host` walks the active trackers.
- No `wait_end`: the next `progress` event (another phase) or the
  response ends a blocked phase.
- `GraphBusy` stays (sent to the other leaseholders) with `eta_ms` from
  the work model.
- Protocol: O2. TypeScript bindings regenerated (`packages/context-types`).

## 6. Clients (C4)

- **Shared view** (`context_api::progress::ProgressView`): the last
  `progress` event plus its receive time; `at(now)` returns elapsed
  (`elapsed_ms + (now − received)`) and remaining
  (`remaining_ms − (now − received)`, not below 0). Uses the client's own
  clock only, so clock skew between daemon and client does not matter.
  This is the only client-side progress logic.
- **CLI** (`context-cli/src/progress/`): redraws `ProgressView::at(now)`
  every tick on a terminal; in line mode prints each phase change and each
  blocked reason once. Same text as MCP (§7).
- **MCP** (`context-mcp/src/server/progress.rs`): for each `progress`
  event, one notification with `progress` = elapsed seconds (`f64`, ms
  precision), `total` = elapsed + remaining seconds, `message` =
  `display::progress_text`. Elapsed grows between events, so `progress`
  increases as the MCP specification requires; no counters or offsets.
  Every graph tool passes its progress target (A7).
- **WebSocket / viewer:** the event as is.
- Batches (a CLI `read` sent as several requests, `backend/remote.rs`): O10.

## 7. Display (A3, extended in C4)

- New module `context_api::display` (`context-api/src/display/`):
  - `time.rs`: `duration_text(Duration)` — exact (`45s`, `2m 03s`,
    `1h 02m 03s`, sub-second as `0.4s`); replaces `util::time::approx`,
    the CLI's `elapsed` and status `duration`, MCP's `eta_text`.
    `round_eta` is deleted.
  - `progress.rs` (C4): `progress_text(&ProgressView, now)` — e.g.
    `reading 2/5 chapter-02.txt · 3.1 of 12.0 MB · 1m 04s left`,
    `loading graph test · 24.0 of 24.0 MB · 2s left`,
    `blocked on test: write by mcp-http:laptop:VS Code · 1 ahead · 41s left`.
  - `holder.rs`: `holder_text` (moved from `progress/text.rs`).
  - bytes text (`24.0 MB`) once, used by status and progress.
- Until C4, `wait_text` moves to `display/` unchanged (A3) so all text
  lives in one module.

## 8. How the findings are resolved

| Finding | Resolved by |
|---------|-------------|
| M1 fake read progress while queued | C3/C4: a blocked request sends `phase: blocked` events; MCP maps elapsed/total, no offsets. Regression test: a blocked read's notifications all say `blocked` until the writer ends, `progress` strictly increases, `total` ≥ `progress`. |
| M2 no "loading graph" progress | A7 (every tool forwards progress) + C3 (`loading` phase for the loading request and for requests on the same load). Regression tests: a request on a closed graph gets a `loading` event with the file's bytes; `context_search` with a progress token forwards it. |
| M3 doubled kind, `pid 0` | A1 |
