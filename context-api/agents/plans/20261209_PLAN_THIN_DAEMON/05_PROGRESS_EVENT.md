# 05 — Progress event and measurement records (extracted)

Open work of [20261207_PLAN_DAEMON_REDESIGN](../20261207_PLAN_DAEMON_REDESIGN/03_STEPS.md)
(steps 4.4 and 5.1–5.4), adapted to this plan. The event's shape, client
view, display texts and the M1/M2 resolutions remain specified in
redesign [02_PROGRESS.md](../20261207_PLAN_DAEMON_REDESIGN/02_PROGRESS.md)
§5–§8; its §3 (reader signals) is replaced by the read signals (02 §2 here), and delivery follows the one-mechanism rule (01, T32).

## 1. Measurement records (D4, was 4.4)

- `RequestProgress::finish(true)` and the idle-save path emit each
  sample as a signal `measure.sample{graph, kind, x, seconds, c, p}`
  (target `context::measure`).
- The `measure` destination (01 §5: on in `Dev`, off elsewhere) writes
  `measurements.jsonl` in the store's daemon directory (`DaemonPaths`,
  new file name in `context-api/src/daemon/paths/**`), mode `0600`. The
  samples are also in the maximal trace like every event.
- Tests: a debug-build daemon test reads once and finds one line per
  phase with the fields above; the file mode is `0600`; a
  `cfg(not(debug_assertions))` unit test of the layer selection returns
  none.

## 2. `progress` event (E1, was 5.1)

Emission on the new base:

- **Phase changes:** `RequestProgress::apply` returns the new phase; the
  request's thread emits `request.progress{phase, done, total, unit,
  elapsed_ms, remaining_ms}` inside the request span.
- **Delivery:** the host attaches a delivery sink to its `host` span
  (all of its threads run inside it, `spawn_in`); the sink turns
  `request.progress`, `graph.changed`, `graph.saved` and `graph.busy`
  signals into protocol `Event`s and hands them to the tenant's channel
  or to subscribers (sinks never block). `Graphs::emit`,
  `Inner::deliver`/`broadcast` call sites become `emit!` (T32).
- **Timer:** one thread per `Host` (inside the `host` span), every
  `HostTiming::progress` (1 s): under the host mutex it collects
  `(request span, RequestProgress)` of running requests and the `Pending`
  entries of blocked ones (their estimates read other requests'
  `RequestProgress`: host → request order); it releases the mutex, then
  emits `request.progress` with `parent: &request_span` for each.
- `loading` phase for the loading request, `blocked(loading)` for the
  others; `context_open_graph`/`context_close_graph` get an event channel
  (gap from redesign 3.2); `amount.unit` = chars for `reading`, bytes for
  `loading`/`saving`.
- Request progress goes only to the per-request observer or the owner's
  tenant channels, not to graph-wide subscribers. The per-request observer
  (E2b, as built) is named by an **observe token**: the client generates 128
  random bits (`ObserveToken::generate`), subscribes on a WebSocket with
  `{"observe": {"token"}}` and sends the token with its request
  (`X-Context-Observe` on `/v1/execute` and the framed read route, an
  `"observe_token"` field on a WebSocket command, `ExecOptions::observe` in
  the host). The host keeps `token → sink` (no thread per observer: the sink runs
  on the request's or timer's thread and must not block; the WebSocket's sink
  `try_send`s into the connection's bounded queue, `Lagged` on overflow; at
  most 1024 live observers per host); `Delivery::record` looks the
  token of the request's route up for every `request.progress`, so a
  subscriber may arrive before or while the request runs (the 1 s timer
  resends), and `Route::send_progress` keeps E1's per-request lock and
  revision check for it. A request whose token has an observer sends its
  `progress` there and not to its tenant's channels (no duplicates); other
  events (`wait`, legacy) are unchanged. The entry ends with the request
  (`Registration` drop) or with the subscriber (`RequestObserver` drop, the
  connection closing, `unobserve`). A token is the capability: wire ids,
  chosen by clients or absent, never identify a request, and an anonymous
  request's progress cannot be seen without its token. `observe` needs the
  Query permission, works on public listeners too (it shows only the
  subscriber's own requests, no graph content), and a connection observes at
  most 16 live requests. The legacy graph-wide read feed was removed in E3.
  Channel and subscriber callbacks drain bounded
  queues; a slow consumer can lose events (`lagged`) but cannot stall a read.
  The host limits open channels per tenant (default 16); excess
  tenant WebSockets close with a policy violation.
  The legacy `read.done` update defers callback delivery until after the
  graph write lock has been released.
- Load amounts use the file length and save amounts use the daemon's size
  estimate. The format layer does not expose partial I/O counters, so bytes
  done are zero while those phases are active. Controls that do not do graph
  work (such as releasing a lease without unloading) do not emit progress.
- Files: `context-api/src/event.rs`, `context-daemon/src/host/**`
  (`progress.rs`, new `timer.rs`), `context-daemon/src/work/**`,
  `packages/context-types`.
- Tests (from redesign 5.1): a request on a closed graph gets `loading`
  with the file's bytes, then its command's phase; a read's `reading`
  amount is in chars; a concurrent request gets `blocked` with reason
  `loading`; a request behind a writer gets `blocked` events every
  interval with decreasing `remaining_ms`; no `blocked` event for the
  request's own work. New: the timer does not hold the host mutex while
  emitting (a sink that sleeps 50 ms does not delay `status`); events of
  two `Host`s in one process never reach each other's tenants.

## 3. Clients (E2, was 5.2)

Unchanged from redesign 5.2: `ProgressView` in `context-api/src/progress`,
CLI, shell, MCP elapsed/total, `connect`'s `starting`. Tests: the M1
regression (a blocked read's MCP notifications say `blocked` until the
writer ends, `progress` strictly increases, `total ≥ progress`); MCP and
CLI produce the same text for one event; `ProgressView::at(t + 3s)` shows
3 s less remaining.

As built: every client shows `display::progress_text(&ProgressView, now)`
(the CLI's line is the spinner and that text; MCP's `message` is that text,
`progress` the elapsed seconds, `total` elapsed plus remaining). A client
that shows progress (CLI, MCP) opens an `observe` WebSocket per mutating request
(`RemoteBackend::watch_request(&token)`, on its own socket, not a tenant
channel) and sends the token with the request, so the one-shot CLI stays
`Lifetime::OneShot` on the local daemon and on `--server`. Off a terminal the CLI prints only
`starting` and `blocked` lines (once per phase and blocking reason); other
phases are drawn on a terminal only for large reads. `connect`'s `starting`
event counts down from a 5 s default estimate; `connected()` ends it.

## 4. Removals (E3, was 5.3)

Removed in E3, with a grep test that the names are gone:
`ReadPlan`, `plan_read`, `ProgressTracker`, `context-api/src/progress/{tracker,estimate}.rs`
and their tests, `context-api/tests/data/read_trace_1m.csv`,
`read_progress`/`wait`/`wait_end` events and types,
`context-daemon/src/host/read_progress.rs`, `WaitReason::DaemonStart`,
`Rates`, the end-offset argument of `split_each` (R5; unused after A3),
the `util::split` and `store::file::GraphMeta` re-exports, and the
`LegacyEvent`/`LegacyProgress` tee. The WebSocket's default graph topics no
longer include read progress; request progress is delivered on the per-request
route. The remaining `graph_busy` event has its own `graph_busy` topic.

## 5. Docs and live check (E4, was 5.4)

READMEs, `04_CLIENT_SHELL.md`, `05_MCP.md` (the old DOC task: tenant end,
tenant limit, tenant names, one token per client, `?token=` removal,
build cleanup, daemon file locations; plus crates, terms, the `progress`
event, MCP mapping, one request per read, `CONTEXT_LOG`); the live check
of redesign 03 §3 ("after 5.2"); plan status and INDEX.
