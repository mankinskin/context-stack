# Plan: daemon crate, pure clients and one progress model

**Date:** 2026-12-07 · **Status:** 📝 planned; Phases A and B can start,
Phase C waits for Q1–Q2 (§5) ·
**Replaces:** the open tasks of
[20261204_PLAN_DAEMON_FOLLOWUPS](../20261204_PLAN_DAEMON_FOLLOWUPS.md)
(M1–M3, DOC) and the progress model of
[20261128_PLAN_READ_PROGRESS](../20261128_PLAN_READ_PROGRESS.md) ·
**Builds on:** [20261207_PLAN_TRANSPORT_REFACTOR](../20261207_PLAN_TRANSPORT_REFACTOR.md)
(file layout).

| File | Content |
|------|---------|
| README.md | Goal, decisions, review of the answers, open questions, phases |
| [01_CRATES.md](01_CRATES.md) | Crate roles: `context-daemon`, pure clients, no in-process mode, one request per read |
| [02_PROGRESS.md](02_PROGRESS.md) | Cost models, the `progress` event, blocking, display |
| [03_STEPS.md](03_STEPS.md) | Steps with files, tests and verification; delegation; results |

## 1. Goal

1. **One server.** Only the daemon opens graphs. Its code — hosting
   (`Host`) and graph access (`Session`, `ops`, `store`, `logs`) — lives in
   a new crate `context-daemon`; `context-http` is the daemon's network
   server and the only server binary. `context-cli` and `context-mcp` are
   pure clients. `context-api` is the bottom layer every crate shares
   (protocol, client, display) and no longer depends on the graph crates.
2. **One progress model.** The daemon computes, for every request, the
   elapsed time, the estimated remaining time of its whole work (blocked
   time included) and the amount done/total of the current phase. Every
   client receives the same `progress` event and only displays it,
   counting down between events.
3. **Blocked only means blocked.** A request is *blocked* only while
   another request, a lease or a close holds it up. Loading, reading,
   running and saving are *phases of its own work*.
4. **No unknown work.** Every request kind has a fitted cost model per
   graph, with defaults before the first measurement.
5. Fix M1–M3 of the daemon plan's manual check: M3 directly (A1), M1 and
   M2 by the new model (Phase C).

## 2. Why

- Progress is computed in three places (the daemon's queue estimate, the
  CLI display, the MCP forwarder), each with its own `ProgressTracker` and
  a `ReadPlan` that mirrors the reader's split. The copies drift (M1), and
  the mirror must follow every reader change.
- `wait` events mix being held up by others with the request's own
  loading (M2); the loading request itself sends nothing.
- MCP notifications count waits and chars in one increasing number, so a
  wait changes the total and fake read progress appears (M1). Elapsed time
  is the natural increasing quantity; total = elapsed + remaining.
- `Cost::Unknown` hides a whole queue estimate when one queued command has
  no model.
- `context-api` holds the daemon core, the CLI embeds the daemon and the
  MCP server, and in-process mode makes every client a graph host.
- The CLI splits a large read into several requests (one streamed request
  per large text, `context-cli/src/backend/remote.rs`), so no one sees the
  whole read and the CLI maps group progress itself.
- Time is formatted by four helpers in four crates, one of them rounding.

## 3. Decisions

| # | Decision | From |
|---|----------|------|
| D1 | New crate `context-daemon` with the hosting code and, with it, `Session`, `ops`, `store` (graph files), `logs` and the acceptance suite. `context-api` keeps protocol, client, connect, paths, display and test fixtures, and drops its `context-trace`/`search`/`read` dependencies. `context-http` depends on `context-daemon` and is the only server binary. | first answers, O1 |
| D2 | `context-cli` is a pure client: no `serve`, `daemon run` or `mcp` subcommand; it starts the daemon only as a separate `context-http` process. | first answers |
| D3 | No in-process mode. `--daemon` is `connect` (never start) or `start` (connect if the daemon runs, else start it); `start` is the default of every client. | first answers, O9 |
| D4 | `context-mcp`'s `client/` module is renamed `backend/`. | first answers |
| D5 | Progress is computed once, in the daemon; clients only display and count down. | Q1 |
| D6 | Progress is elapsed time, remaining time and the amount done/total of the current phase. | Q1, Q3 |
| D7 | Loading, reading, running and saving are phases of the request's own work. *Blocked* is only for being held up by another request, a lease or a close — including another request's load of the same graph (reason `loading`, holder = the loading request). | Q2, O7 |
| D8 | Reads are estimated by the cost-curve fit on **characters** (`t ≈ c·xᵖ` per item, restarting at each item). | O3 |
| D9 | Every request kind has a cost model fitted per kind and per graph (one shared fitting implementation); defaults before the first measurement. No `Unknown`. | Q5, O5 |
| D10 | Measurements are persisted per store **only in debug builds**, as records for debugging and for deriving default estimation functions later; estimates never read them back. Release builds keep fits in memory for the daemon's lifetime. | O4 |
| D11 | `progress` events every 1 s while a request is admitted or blocked, and at every phase change. | O6 |
| D12 | Remaining time (blocked time included) counts down on the client between events. | Q6 |
| D13 | MCP notifications: `progress` = elapsed seconds, `total` = elapsed + remaining seconds, `message` from the shared display text; all clients use the same event. | first answers |
| D14 | Starting the daemon is a client-side phase `starting`. | O8 |
| D15 | A read is one request: the CLI sends all inputs of a read in one request, streamed when large; the daemon processes it as one. | O10 |
| D16 | Protocol version stays 1. | O2 |
| D17 | No rounding; exact values through one display module. | Q4 |
| D18 | `ReadPlan`/`plan_read` are removed; item sizes come from the reader's own signals. | first answers |

## 4. Review of the answers

| Answer | Consequence for the plan |
|--------|--------------------------|
| O1 yes | `Session`, `ops`, `store`, `logs` move with `Host` (A8). The only client use of those modules, the CLI's `store::file::write_atomic`, is a generic file helper and moves to `context_api::util::file`. `context-api`'s types use no graph-crate types (only a doc comment names `context_read::Step`), so the dependency can be dropped. The repository memory "all tools go through `Session::execute`" is replaced: tools go through a daemon backend. |
| O2 keep v1 | The new `progress` event and the multi-input streamed read are **additive** under the v1 rules (receivers map unknown events to `Unknown`; a new route does not change existing ones). The old events and the CLI's group mapping can be removed (C3) because old clients only lose their progress display, not correctness. Open: what a new client does with an *older* daemon of the same protocol (Q2). |
| O3 chars | The fit stays on chars, as the reader counts chars; no char→byte conversion in the reader. This conflicts with the earlier "track bytes to be read" (Q1). |
| O4 debug only | Persisted records are write-only (`cfg(debug_assertions)`), so release behaviour does not depend on them and the format can change freely. Deriving default functions from them is a later plan (§6). |
| O5 per type and graph | One fitter (`CostCurve`, `t ≈ c·xᵖ` over a size measure) for all kinds; each kind names its size measure (02 §4). For a kind whose size measure is constant on a graph, the fit is a moving average. |
| O6 1 s | Timer thread per `Host`; `HostTiming::progress` (default 1 s, shorter in tests). |
| O7 blocked | Reverses the earlier proposal: a second request on a loading graph is `blocked` with reason `loading` (the holder is the loading request); the loading request itself is in phase `loading`. Consistent with D7. |
| O8 yes | `connect` sends `starting` with an estimate from a default start duration (debug builds also record start durations, D10). |
| O9 connect-or-start | That is today's `start` mode; it becomes the default of all clients. `connect` stays for "never start". |
| O10 one request | Needs a streamed route that takes several inputs (today `/v1/graphs/{graph}/read` streams one text) — a new framed body, additive (01 §6). The CLI's group loop, its request-id mapping and `watch_group` go away. |

## 5. Open questions

| # | Question | Options | Proposal | Blocks |
|---|----------|---------|----------|--------|
| Q1 | Unit of the `reading` phase in the `progress` event (O3 vs. the earlier "track bytes") | (a) chars (the reader's and the fit's unit), bytes only for `loading`/`saving` (file bytes), with a `unit` field; (b) bytes everywhere: the reader also reports the byte offset (computed by advancing a `char_indices` cursor), the fit stays on chars | (a): one unit per phase, no conversion; the display shows `3.1M of 12.0M chars` | C1 |
| Q2 | A new client meets an older daemon of protocol 1 (no `progress` events, no multi-input stream) | (a) the client works without progress and gets an error with hints (`context-cli daemon stop`, then retry) when the multi-input route is missing; (b) `start` replaces an idle older daemon of the same protocol, as it does for another protocol | (b) for idle daemons, (a) when busy | C2 |

## 6. Phases

| Phase | Needs | Steps |
|-------|-------|-------|
| A — structure and fixes | nothing open | A1 M3, A2 rename `backend/`, A3 display module, A4 `context-daemon` with `Host`, A5 pure CLI, A6 no in-process mode, A7 progress target for every MCP tool, A8 `Session`/`ops`/`store`/`logs` to `context-daemon`, A9 one request per read |
| B — cost models | nothing open | B1 reader signals (chars, items), B2 `CostCurve` and per-kind models, B3 blocked estimates from the models, B4 debug measurement records |
| C — progress event and clients | Q1, Q2 | C1 `progress` event and emission, C2 clients, C3 removal of the old model, C4 docs and live check |

Later (not in this plan): default estimation functions derived from the
debug records and the algorithms' complexity.

## 7. Out of scope

- No data-model changes; no statistics or counting features in the graph.
- No change to tokens, permissions, leases or tenant lifetimes (beyond the
  tenant names of A1).
