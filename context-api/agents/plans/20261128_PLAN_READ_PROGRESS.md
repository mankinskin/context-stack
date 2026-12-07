# Plan: read progress with ETA in the context tools

**Date:** 2026-11-28 · **Status:** ✅ implemented (2026-11-30, §9); ⛔ superseded: the progress model (`ReadPlan`, client-side trackers, `read_progress`/`wait` events) is replaced by [20261207_PLAN_DAEMON_REDESIGN](20261207_PLAN_DAEMON_REDESIGN/README.md) ·
**Scope:** `context-api`, `tools/cli/context-cli`, `tools/http/context-http`,
`tools/mcp/context-mcp`, `packages/context-types` (generated bindings).
No change to `context-read` or the graph algorithms.

## 1. Goal

A running `read` (also `create`, which reads) shows in the terminal:

- which input is being read (index, count, label);
- characters read of the input and of the whole command, as a bar and a
  percentage;
- elapsed time and an estimate of the remaining time;
- that the graph is being saved after all characters are read.

The bar is shown on stderr when **all read inputs together are at least
1 kB (1 000 bytes)**, stderr is a terminal and `-q` is not given; this
replaces the 1 MiB threshold. The same progress reaches remote CLI reads
(server events) and MCP clients that send a progress token.

Non-goals: progress of other commands; a progress mode for non-terminal
stderr; changing reader performance. stdout, the `Response` JSON and exit
codes stay unchanged.

## 2. Current state

| Piece | Where | Today |
|---|---|---|
| reader observer | `context-read/src/read.rs` (`read_observed`) | calls back after every committed step with `Step::root` = width of the input read so far |
| progress event | `context-api/src/event.rs` (`Event::ReadProgress`) | `graph`, `request`, `input`, `chars`, `total` of one input |
| emitter | `context-api/src/ops/read.rs` (`Progress::step`, `read_items`) | emits when ≥ 1 % more chars **and** ≥ 100 ms, or at the input's end; nothing at an input's start |
| session | `context-api/src/session.rs` (`read_into`) | one global `EventSink`; dry runs pass no emitter; nothing signals saving |
| CLI renderer | `tools/cli/context-cli/src/progress.rs` | `reading input N: chars/total chars (P%)`, redrawn only on events; threshold 1 MiB (`PROGRESS_THRESHOLD`) |
| CLI local | `tools/cli/context-cli/src/main.rs` (`run`), `backend.rs` (`LocalBackend::new`) | global session sink |
| CLI remote | `main.rs` (`execute_remote`, `request_id`), `backend.rs` (`execute_remote_with`) | WebSocket watch filtered by request id, but **accepts untagged events**; texts > 1 MiB go through `POST /v1/graphs/{g}/read`, which carries **no request id**; per-group input indexes restart; a failed subscription is silently ignored |
| shell | `tools/cli/context-cli/src/shell.rs` (`Shared::on_event`, `local_session`) | progress only for the default graph's subscription in remote mode; same untagged-event problem |
| HTTP | `tools/http/context-http/src/routes.rs` (`read`, `run`), `state.rs` | broadcasts session events to WebSocket subscribers |
| MCP | `tools/mcp/context-mcp/src/server.rs` (`ContextServer::run`, `context_read`, `context_create_graph`, `context_execute`) | no progress notifications |

Consequences: inputs between 1 kB and 1 MiB show nothing, a slow step or
the initial segmentation (`context-read/src/segment.rs`, all atoms before
the first step) leaves the line frozen, there is no ETA or overall
progress, and concurrent remote reads of one graph can be mixed up.

## 3. Design decisions

- **D1 – one event, extended additively.** `Event::ReadProgress` gains
  fields instead of new variants, all `#[serde(default)]`, so old JSON still
  parses and the WebSocket topic stays `read_progress`.
- **D2 – progress is in characters** (Unicode scalar values, as
  `ReadInputReport::chars`), after split; empty items count 0 and are
  skipped as today.
- **D3 – per-request observation.** A caller observes its own request
  through `Backend::execute_observed` instead of filtering a global stream.
  An observed sink is trusted: it only ever receives events of its request.
  Locally the session passes the sink down; remotely the client always
  sends a **fresh** wire id (never the caller's), filters events by that
  exact id (untagged events are ignored) and restores the caller's id —
  including `None` — on every return path.
- **D4 – terminal-independent tracker in `context-api`.** Aggregation and
  ETA are pure code shared by the CLI and MCP; only the CLI draws.
- **D5 – the display redraws on a timer** (every 200 ms) so elapsed time
  and the spinner advance during long steps; events only update state.
- **D6 – ETA is an estimate from the recent rate** and is suppressed until
  meaningful. The phase comes only from the explicit `Saving` event; all
  characters read without it (dry run, manual save, a finished batch group)
  shows "finishing", never "done".
- **D8 – progress never regresses.** The tracker keeps the maximum of
  `done` and ignores events of retired requests; a successful response of a
  request (or batch group) reconciles its totals, so a final event lost on
  the WebSocket cannot leave the bar short.
- **D7 – threshold 1 kB = 1 000 bytes**, compared with `>=` on the summed
  byte length of the text inputs.

## 4. Changes by file

### 4.1 `context-api`

**`src/event.rs`**

```rust
pub enum ReadPhase { #[default] Reading, Saving }

ReadProgress {
    graph, request, input, chars, total,          // unchanged
    // new, all `#[serde(default, skip_serializing_if = "Option::is_none")]`
    // and `#[cfg_attr(feature = "ts-gen", ts(optional))]`:
    phase: Option<ReadPhase>,                      // None = Reading
    label: Option<String>,                         // label of `input`
    inputs: Option<usize>,                         // items in the request (after split)
    request_chars: Option<usize>,                  // chars of the request read so far
    request_total: Option<usize>,                  // chars of all items of the request
}
```

The new fields are `Option` so the wire format is honest in both
languages: old servers omit them and the TypeScript type marks them
optional (`ts(optional)`; ts-rs does not derive optionality from
`serde(default)`). New code always sets them. Regenerate
`packages/context-types/src/generated/Event.ts` (and the new `ReadPhase.ts`)
with `cargo test -p context-api --features ts-gen --lib export_bindings`.

**`src/ops/read.rs`**

- Compute `request_total` over all items before the loop.
- Replace `Progress` by an emitter that takes the time as an argument
  (`step(chars, now: Instant)`) so throttling is unit-testable:
  - emit at the start of each non-empty input (`chars = 0`);
  - emit when `chars` advanced and ≥ 100 ms passed since the last event
    (drop the 1 % rule: for slow large inputs it delays events);
  - always emit at the input's end (`chars == total`).
- `request_chars` = chars of finished items + `chars`.

**`src/session.rs`**

- `Session::execute_observed(&self, request, on_event: EventSink) ->
  Response`; `execute` calls it with no sink. The sink is threaded through
  `run` → `read`/`read_into` and receives this request's `ReadProgress`
  events (in addition to the global sink, which the server still uses).
- Pass the emitter in the two dry-run branches of `read_into` too.
- Emit `ReadProgress { phase: Saving, chars = total, .. }` right before
  `open.save()` (only when a save will happen).
- `trait Backend`: add `fn execute_observed(&self, request, on_event:
  EventSink) -> Response` with a default that calls `execute`; `impl
  Backend for Session` overrides it.

**`src/progress.rs`** (new, no I/O; re-exported from `lib.rs`)

- `pub fn unique_request_id() -> u64` (moved from `context-cli`
  `main.rs::request_id`, plus an atomic counter so ids within one process
  never repeat).
- `pub fn plan_read(inputs: &[Input], split: Split) -> Option<ReadPlan>`:
  labels and char counts of the items the session will read, **in event
  index order** (including empty `Split::None` items, which have 0 chars
  and are skipped by the reader), built with the same `split_into` as
  `ops::read` (`None` if an input is a `File`).
- `ProgressTracker::new(start: Instant)` works without a plan: totals,
  input count and labels come from the events (MCP `files` inputs, remote
  servers); `with_plan(plan)` fills them in before the first event.
  - `update(&Event, now)`: no id filtering (sinks are trusted, D3); uses the
    new fields, falls back to `input`/`chars`/`total` for old events;
  - `update_offset(&Event, item_offset, char_offset, now)`: the same for a
    batch group (§4.2), mapping group-local indexes and chars;
  - `reconcile(done_items, done_chars)`: after a successful response;
  - `done` never decreases (D8);
  - `snapshot(now) -> ProgressSnapshot { phase: Reading | Finishing |
    Saving, input, inputs, label, done, total, elapsed, eta:
    Eta::{Estimating, Remaining(Duration), Stalled} }`.
- ETA: samples `(time, done)` in a 10 s sliding window; rate = Δdone/Δtime
  in the window; `Estimating` until ≥ 2 s elapsed and ≥ 2 samples with
  progress; `Stalled` when no progress for 10 s; else
  `(total - done) / rate`. A window (not the average since start) follows
  the reader's slowdown as the graph grows.

**`src/client.rs`**

- `RemoteBackend::read_text(.., id: Option<u64>)` sends `?id=`.
- `RemoteBackend::watch_request(graph, id, on_event) -> Result<EventWatcher,
  ErrorResponse>`: subscribes to `read_progress` and forwards only events
  with `request == Some(id)`.
- `impl Backend for RemoteBackend`: `execute_observed` always sends a
  fresh `unique_request_id()` (a caller id may be shared by concurrent
  calls), watches it, executes and restores the caller's id (`None` stays
  `None`) on success and error; a failed subscription logs a warning and
  still executes. Events still in flight when the response arrives may be
  dropped; callers reconcile from the response (D8).

### 4.2 `tools/cli/context-cli`

**`src/progress.rs`** (rewrite)

- `pub const PROGRESS_THRESHOLD: usize = 1_000;`
- `pub fn enabled(quiet: bool, input_bytes: usize, stderr_tty: bool) ->
  bool` → `!quiet && stderr_tty && input_bytes >= PROGRESS_THRESHOLD`.
- `ProgressDisplay::start(plan: Option<ReadPlan>, out: Box<dyn Write + Send>, width)`: owns
  a `Mutex<ProgressTracker>` and a ticker thread redrawing every 200 ms;
  `sink() -> EventSink` updates the tracker; `finish()` stops the thread and
  clears the line (`\r\x1b[K`). Width from `COLUMNS`, default 80.
- `fn render_line(&ProgressSnapshot, width) -> String`: pure; the label is
  shortened in the middle (`…`) to fit the width; the bar shrinks first.

**`src/main.rs`**

- `run`: `progress::enabled(..)`; build the plan from the prepared
  `Read`/`Create` command; local: `LocalBackend::execute_observed(request,
  display.sink())`; remote: `backend::execute_remote` with the display.
- Remove `request_id` (use `context_api::unique_request_id`) and the
  progress part of the local `execute_remote` wrapper; print `warning: no
  read progress: …` when the watch fails (not with `-q`).

**`src/backend.rs`**

- `LocalBackend::new(store)` without the events argument;
  `impl Backend::execute_observed` forwards to the session.
- `execute_remote_with(remote, request, threshold, display: Option<&ProgressDisplay>)`:
  every group gets its **own** fresh id and its own watch, whose callback
  calls `tracker.update_offset(event, item_offset, char_offset)` with the
  group's offsets (from `plan_read` of the previous groups); after a
  group's successful response the watch is dropped (late events of a
  retired id are never mapped onto the next group) and
  `tracker.reconcile(..)` moves the bar to the group's end. Streamed groups
  pass the id to `read_text`; the merged response keeps the caller's id.

**`src/shell.rs`**

- Drop `Shared::progress`/`progress_sink` and the `ReadProgress` arm of
  `on_event` (the subscription keeps `graph_changed`/`saved` for `:events`).
- Local mode: `session.execute_observed`; remote mode: the same path as
  one-shot commands, so commands on non-default graphs show progress too.

**`README.md`**: threshold 1 kB, the line format (§5), the warning.

### 4.3 `tools/http/context-http`

- `src/routes.rs` `read`: optional `id` query parameter (u64) →
  `Request::with_id`; the response echoes it. Invalid ids → 400.
- `README.md`: `id` parameter, the new event fields, the `saving` phase,
  progress of dry runs.

### 4.4 `tools/mcp/context-mcp`

- `src/server.rs`: `context_read`, `context_create_graph` and
  `context_execute` additionally take `meta: rmcp::model::Meta` and `peer:
  rmcp::Peer<RoleServer>` (rmcp 0.14 `FromContextPart`,
  `handler/server/common.rs`). With `meta.get_progress_token()` and a read
  or create command, `run_observed`:
  1. the sink folds events into a `ProgressTracker` behind a mutex and
     bumps a `tokio::sync::watch` version (latest state is coalesced, never
     lost, never blocks the reader);
  2. a task, woken by the watch at most every 250 ms, sends
     `peer.notify_progress(ProgressNotificationParam { progress_token,
     progress, total: Some(request_total + 1), message })`, awaiting each
     send. Units are characters plus **one final unit** for saving:
     reading reports `progress = done`, the `Saving` phase reports
     `request_total + 1`, so the saving message is still a strictly
     increasing value. A notification is only sent when `progress`
     increased (MCP requires it);
  3. after the backend returns, the sink is dropped, the task is told to
     stop and awaited **before** the tool result is returned, so no
     notification follows the result. No terminal notification is
     synthesized: the result itself signals completion.
  Message: `input 2/5 chapter-02.txt · ETA ~4m 10s` or `saving graph`.
  `files` inputs work: the tracker takes totals from the events.
- Proxy mode (`context-cli mcp --server`) works through
  `RemoteBackend::execute_observed` (fresh wire id, D3); the tool result
  JSON keeps `id` absent.
- `README.md`: a "Progress" section.

## 5. Output

One line on stderr, redrawn in place (`\r\x1b[K`), 80 columns:

```text
⠹ notes.txt  [##########----------]  52%  260 000/500 000 chars  2m 10s  ETA ~2m 05s
```

Start, before an estimate (also while atoms of a long input are segmented):

```text
⠋ notes.txt  [--------------------]   0%  0/500 000 chars  0m 12s  ETA estimating…
```

Several inputs (overall bar and percentage; input position in front):

```text
⠸ 2/5 chapter-02.txt  [######--------------]  30%  121 000/400 000 chars  1m 40s  ETA ~4m
```

No progress for 10 s (one long step):

```text
⠼ 3/5 chapter-03.txt  [##########----------]  49%  196 400/400 000 chars  3m 02s  ETA ?
```

All characters read:

```text
⠴ saving graph…  400 000 chars  6m 18s
```

All characters read, no save follows (dry run, manual save mode):

```text
⠦ finishing…  400 000 chars  6m 18s
```

Narrow terminal (40 columns): `⠹ 2/5 ch…02.txt 30% ETA ~4m`. The line is
cleared before the result is printed; errors print as today.

## 6. Verification

### 6.1 Automated tests

| Test | File | Checks |
|---|---|---|
| emitter throttling | `context-api/src/ops/read.rs` (unit) | with injected instants: an event at 0 chars per input, none faster than 100 ms, always one at `total`; `request_chars` sums over inputs and skips empty ones; Unicode input (`"äöü…"`) counts chars, not bytes |
| observed execution | `context-api/src/session.rs` (unit) | `execute_observed` sink receives only its request's events while another request reads a second graph concurrently; dry runs (existing and missing graph) emit progress; `Saving` comes before `Saved` with `OnWrite` and not with `Manual`; `execute` behaves as before |
| event compatibility | `context-api/tests/acceptance/serde_json.rs` | an old `read_progress` JSON without the new fields parses (`None`); the new fields serialize with snake_case names; the generated `Event.ts` marks them optional (`?:`) |
| plan = session items | `context-api/src/progress.rs` (unit) | `plan_read` labels/chars equal the session's items **by event index** (`input`, `label` of the events) and its skipped labels, for `none` (incl. empty items), `lines`, `paragraphs` and Unicode inputs |
| tracker and ETA | `context-api/src/progress.rs` (unit) | `Estimating` before 2 s; constant rate gives the exact remaining time; a slowdown raises the ETA within the window; `Stalled` after 10 s; plan-less tracker learns totals from events; old events without the new fields; `update_offset` maps batches; `reconcile` reaches the total after a lost final event; `done` never decreases; phase `Finishing` without `Saving` |
| remote id handling | `context-api/src/client.rs` or `context-cli` backend tests | concurrent `execute_observed` calls with the **same** caller id each see only their own events; the caller id (`None` and `Some`) is restored on success and on error |
| threshold and rendering | `tools/cli/context-cli/src/progress.rs` (unit) | `enabled`: 999 → false, 1 000 → true, quiet/non-TTY → false; `render_line` for every §5 example at 80 and 40 columns; `ProgressDisplay` writing to a buffer clears the line on `finish` |
| remote batches | `tools/cli/context-cli/src/backend.rs` (extend `large_inputs_are_streamed_in_order`) | each group has its own fresh id; streamed responses echo it; mapped progress is monotonic and, after reconciliation, ends at the plan total; merged response keeps id 7 |
| piped stderr | `tools/cli/context-cli/tests/graph_commands.rs` | a 2 kB `create` with piped stderr prints no `\r`/escape codes; stdout unchanged |
| HTTP id | `tools/http/context-http/tests/read_text_body.rs` | `?id=42` → every progress event has `request: 42`, the response `id: 42`, `request_total` = report chars, a `saving` event precedes `saved`; `?id=x` → 400 |
| MCP notifications | `tools/mcp/context-mcp/tests/tools.rs` | a client with `on_progress` and a progress token: ≥ 1 notification, strictly increasing `progress`, `total` = chars + 1, the saving notification; for `texts` and for `files`; a fast read (tiny input) still returns; no token → none. Ordering ("none after the result") is asserted on the server side: the forwarding task is awaited before the result, checked by a unit test of `run_observed` with a recording sender, because rmcp runs client `on_progress` handlers in independent tasks |
| MCP proxy | `tools/cli/context-cli/tests/mcp_proxy.rs` | the same through `context-cli mcp --server`; the result JSON has no `id` |

Commands:

```bash
cargo test -p context-api
cargo test -p context-api --features ts-gen --lib export_bindings   # then git diff packages/context-types
cargo test -p context-cli
cargo test -p context-http
cargo test -p context-mcp
cargo clippy -p context-api -p context-cli -p context-http -p context-mcp --all-targets
```

### 6.2 Manual terminal checks

`script` gives the command a pseudo-terminal:

```bash
cargo build -p context-cli --release
yes 'the quick brown fox jumps over the lazy dog' | head -c 999 > /tmp/small.txt
yes 'the quick brown fox jumps over the lazy dog' | head -c 1000 > /tmp/kb.txt
yes 'the quick brown fox jumps over the lazy dog' | head -c 300000 > /tmp/big.txt
yes 'the quick brown fox jumps over the lazy dog' | head -c 1100000 > /tmp/huge.txt   # > 1 MiB: streamed route
CLI=target/release/context-cli
script -qec "$CLI --local --store /tmp/s create a -f /tmp/small.txt" /dev/null  # no bar
script -qec "$CLI --local --store /tmp/s create b -f /tmp/kb.txt" /dev/null     # bar
script -qec "$CLI --local --store /tmp/s create c -f /tmp/big.txt" /dev/null    # ETA, saving
script -qec "$CLI -q --local --store /tmp/s create d -f /tmp/big.txt" /dev/null # no bar
script -qec "$CLI --local --store /tmp/s read c --dry-run -f /tmp/kb.txt" /dev/null  # finishing, no saving
$CLI --store /tmp/s serve &
script -qec "$CLI --server http://127.0.0.1:7878 --store /tmp/s read c -f /tmp/big.txt" /dev/null   # /v1/execute
script -qec "$CLI --server http://127.0.0.1:7878 --store /tmp/s read c -f /tmp/kb.txt -f /tmp/huge.txt" /dev/null  # batches
```

Check: elapsed time keeps advancing during long steps, the ETA converges
(compare the last shown estimate with the real duration of the remaining
run), two terminals reading the same served graph show only their own
progress, the line is cleared before the result, and resizing the terminal
before a run respects `COLUMNS`.

### 6.3 Overhead

Release `create` of the 300 kB file with and without a display: wall time
differs by < 1 % (one `Instant::now()` and an uncontended lock per step).

## 7. Order

1. `context-api` event, emitter, `execute_observed`, `progress.rs`, tests,
   bindings.
2. CLI local display and threshold; shell local.
3. HTTP `id`; client `watch_request`/`execute_observed`; CLI remote and
   batches; shell remote.
4. MCP notifications (local, proxy).
5. READMEs; full verification (§6).

## 8. Risks

- **ETA accuracy:** reader cost per char grows with the graph and differs
  between inputs; the windowed rate adapts, but the ETA stays approximate
  (shown with `~`).
- **Segmentation gap:** characters before the first step are not
  observable without changing `context-read`; the start event and the
  ticker show the run is alive. A later `context-read` change could report
  segmentation separately.
- **Compatibility:** a new CLI against an old server sees no events for
  streamed reads (no id) and only gets the final result.

## 9. Outcome (2026-11-30)

Implemented on `feature/read-progress` (stages in §7 order). Verified:

- `cargo test -p context-api -p context-cli -p context-http -p context-mcp`:
  all pass; `cargo clippy` on the four crates: no warnings on changed
  lines; `cargo build --workspace --all-targets --exclude
  context-editor-kernel --exclude sandbox-app`: ok.
- Manual (§6.2, release build under `script`): 999 B → no bar, 1 000 B →
  bar; `-q` and piped stderr → no control characters; a 40 kB read (6m 23s)
  shows ETA and `saving graph…`, then the cleared line and the result; two
  concurrent remote reads of one served graph each show only their own
  progress.
- Overhead (§6.3): 6 kB `create`, 3 runs each: 3.05 s with the bar,
  3.10 s with `-q`; no measurable difference.
- Final code review of the branch: no findings.

Deviations from §4–§6:

- The bar width is chosen with the counts, elapsed time and ETA at their
  widest, so it does not jump during a read (80 columns: an 11-cell bar).
- `unique_request_id` uses a per-process base plus a counter (no repeats
  for 2³² calls) instead of fresh nanoseconds per call.
- The ETA window keeps one anchor sample older than the window, so one long
  reader step does not reset the estimate; `Stalled` only after some
  progress (initial segmentation shows `estimating…`).
- rmcp clients attach a progress token to every request, so they receive
  notifications for every read; the no-token case is tested on raw
  JSON-RPC. The proxy test runs `ContextServer::with_backend(RemoteBackend)`
  in process against a `context-cli serve` child.
- MCP also reports `finishing` (all chars read, no save follows).
- A short read can end before the ticker draws its `finishing` /
  `saving` frame (redraws every 200 ms).

Not verified manually: a > 1 MiB input through the streamed HTTP route
(hours with the current reader); it is covered by the batched-read test in
`tools/cli/context-cli/src/backend.rs` with a lowered threshold.

Observed limitation: the ETA underestimates on a single long input because
reader cost per char grows with the graph (40 kB at 1m 05s: `~2m 40s`
shown, 5m 18s real); see §8.
