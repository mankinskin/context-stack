# 05 — Progress event and measurement records (extracted)

Open work of [20261207_PLAN_DAEMON_REDESIGN](../20261207_PLAN_DAEMON_REDESIGN/03_STEPS.md)
(steps 4.4 and 5.1–5.4), adapted to this plan. The event's shape, client
view, display texts and the M1/M2 resolutions remain specified in
redesign [02_PROGRESS.md](../20261207_PLAN_DAEMON_REDESIGN/02_PROGRESS.md)
§5–§8; its §3 (reader signals) is replaced by `ReadEvent` (02 §2 here).

## 1. Measurement records (D4, was 4.4)

- `RequestProgress::finish(true)` and the idle-save path log each sample:
  `tracing::info!(target: "context::measure", graph, kind, x, seconds, c, p)`.
- `context_telemetry::init` (debug builds, daemon only) adds a JSON layer
  for target `context::measure` writing `measurements.jsonl` in the
  store's daemon directory (`DaemonPaths`, new file name in
  `context-api/src/daemon/paths/**`), mode `0600`. Release builds: the
  layer is not built (`cfg(debug_assertions)`); the main filter drops the
  target.
- Tests: a debug-build daemon test reads once and finds one line per
  phase with the fields above; the file mode is `0600`; a
  `cfg(not(debug_assertions))` unit test of the layer selection returns
  none.

## 2. `progress` event (E1, was 5.1)

Emission on the new base:

- **Phase changes:** `RequestProgress::apply` returns the new phase; the
  request's thread builds the event from its own tracker and delivers it
  to the request's sink (sinks never block, host doc).
- **Timer:** one thread per `Host`, every `HostTiming::progress` (1 s):
  under the host mutex it collects `(sink, RequestProgress)` of running
  requests and the `Pending` entries of blocked ones (their estimates
  read other requests' `RequestProgress`: host → request order); it
  releases the mutex, then snapshots and delivers.
- `loading` phase for the loading request, `blocked(loading)` for the
  others; `context_open_graph`/`context_close_graph` get an event channel
  (gap from redesign 3.2); `amount.unit` = chars for `reading`, bytes for
  `loading`/`saving`.
- Files: `context-api/src/event.rs`, `context-daemon/src/host/**`
  (`progress.rs`, new `timer.rs`), `context-daemon/src/work/**`,
  `packages/context-types`.
- Tests (from redesign 5.1): a request on a closed graph gets `loading`
  with the file's bytes, then its command's phase; a read's `reading`
  amount is in chars; a concurrent request gets `blocked` with reason
  `loading`; a request behind a writer gets `blocked` events every
  interval with decreasing `remaining_ms`; no `blocked` event for the
  request's own work. New: the timer does not hold the host mutex while
  delivering (a sink that sleeps 50 ms does not delay `status`).

## 3. Clients (E2, was 5.2)

Unchanged from redesign 5.2: `ProgressView` in `context-api/src/progress`,
CLI, shell, MCP elapsed/total, `connect`'s `starting`. Tests: the M1
regression (a blocked read's MCP notifications say `blocked` until the
writer ends, `progress` strictly increases, `total ≥ progress`); MCP and
CLI produce the same text for one event; `ProgressView::at(t + 3s)` shows
3 s less remaining.

## 4. Removals (E3, was 5.3)

Removed, with a grep test that the names are gone:
`ReadPlan`, `plan_read`, `ProgressTracker`, `context-api/src/progress/{tracker,estimate}.rs`
and their tests, `context-api/tests/data/read_trace_1m.csv`,
`read_progress`/`wait`/`wait_end` events and types,
`context-daemon/src/host/read_progress.rs`, `WaitReason::DaemonStart`,
`Rates`, the end-offset argument of `split_each` (R5; unused after A3),
the `util::split` re-export.

## 5. Docs and live check (E4, was 5.4)

READMEs, `04_CLIENT_SHELL.md`, `05_MCP.md` (the old DOC task: tenant end,
tenant limit, tenant names, one token per client, `?token=` removal,
build cleanup, daemon file locations; plus crates, terms, the `progress`
event, MCP mapping, one request per read, `CONTEXT_LOG`); the live check
of redesign 03 §3 ("after 5.2"); plan status and INDEX.
