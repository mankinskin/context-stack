# Plan: daemon crate, pure clients and one progress model

**Date:** 2026-12-07 · **Status:** 📝 planned; Phase A can start, Phases B
and C wait for the open decisions (§4) ·
**Replaces:** the open tasks of
[20261204_PLAN_DAEMON_FOLLOWUPS](../20261204_PLAN_DAEMON_FOLLOWUPS.md)
(M1–M3, DOC) and the progress model of
[20261128_PLAN_READ_PROGRESS](../20261128_PLAN_READ_PROGRESS.md) ·
**Builds on:** [20261207_PLAN_TRANSPORT_REFACTOR](../20261207_PLAN_TRANSPORT_REFACTOR.md)
(file layout).

| File | Content |
|------|---------|
| README.md | Goal, decisions, open decisions, phases |
| [01_CRATES.md](01_CRATES.md) | Crate roles: `context-daemon`, pure clients, no in-process mode |
| [02_PROGRESS.md](02_PROGRESS.md) | Work estimates, the `progress` event, blocking, display |
| [03_STEPS.md](03_STEPS.md) | Steps with files, tests and verification; delegation |

## 1. Goal

1. **One server.** Only the daemon hosts graphs. Its hosting code lives in a
   new crate `context-daemon`; `context-http` is the daemon's network server
   and the only server binary. `context-cli` and `context-mcp` are pure
   clients of it. `context-api` is the bottom layer every crate shares
   (protocol, client, display helpers).
2. **One progress model.** The daemon computes, for every request, the
   elapsed time and the estimated remaining time of its whole work (blocked
   time included), plus bytes done and total of the current phase. Every
   client (CLI, MCP, WebSocket, viewer) receives the same `progress` event
   and only displays it, counting down between events.
3. **Blocking only means blocking.** A request is *blocked* only while
   another request (or a lease, or a close) holds it up. Loading, reading
   and saving its own graph are *phases of its work*, not waits.
4. **No unknown work.** Every command has a cost model from byte sizes or
   measured history, with defaults before the first measurement.
5. Fix the findings M1–M3 of the daemon plan's manual check: M3 directly
   (A1), M1 and M2 by the new model (Phase C).

## 2. Why

- The progress of a request is computed in three places today (the
  daemon's queue estimate, the CLI display, the MCP forwarder), each with
  its own `ProgressTracker` and a `ReadPlan` that mirrors how
  `context-read`'s reader splits its input. The copies drift apart (M1) and
  the mirror must follow every change of the reader.
- `wait` events mix two things: being held up by others and the request's
  own loading (M2). A request that loads its graph sends nothing, and one
  that waits for another's load is told it "waits".
- MCP progress notifications count waits and chars in one increasing
  number, so a wait changes the total and fake read progress appears (M1).
  Elapsed time is the natural increasing quantity; total = elapsed +
  remaining is an estimate every client can show.
- `Cost::Unknown` makes a whole queue estimate disappear when one queued
  command has no model.
- `context-api` holds the daemon core, and the CLI embeds the daemon and
  the MCP server (features `server`, `mcp`), so the "only server" rule is
  not visible in the crate graph; the in-process mode makes every client a
  possible graph host.
- Time is formatted by four helpers in four crates
  (`util::time::approx`, `round_eta`, the CLI's `elapsed` and status
  `duration`, MCP's `eta_text`), one of them rounding.

## 3. Decisions (given)

| # | Decision |
|---|----------|
| D1 | New crate `context-daemon` with the hosting code (`Host`: tenants, leases, admission, waits, work estimates). `context-api` is the bottom sharing layer; `context-http` depends on `context-daemon` and is the only server binary. |
| D2 | `context-cli` is a pure client: no `serve`, no `daemon run`, no `mcp` subcommand, no `server`/`mcp` features; it starts the daemon only as a separate `context-http` process. |
| D3 | In-process mode is removed (`--daemon off`, `auto`, `InProcess`). |
| D4 | `context-mcp`'s `client/` module is renamed to `backend/`. |
| D5 | Progress is computed once, in the daemon, for all consumers. |
| D6 | Progress is elapsed time, estimated remaining time, and bytes done/total. |
| D7 | Loading (and saving, reading, running) are phases of the request's own work. *Blocked* is only for being held up by another request, a lease or a close. |
| D8 | Bytes (not chars) are tracked for reads. |
| D9 | No rounding: exact values everywhere, through one shared display module. |
| D10 | No unknown workloads: every command kind is estimated from byte sizes or history, with defaults. |
| D11 | Remaining time (blocked time included) counts down on the client and is refreshed by regular events. |
| D12 | MCP progress notifications: `progress` = elapsed seconds, `total` = elapsed + remaining seconds, `message` from the shared display text. All clients use the same `progress` event. |
| D13 | `ReadPlan`/`plan_read` are removed; item sizes come from the reader's own signals. |
| D14 | The follow-up plan and the read-progress plan are closed; their open work moves here. |

## 4. Open decisions

Each has a proposal; the steps that depend on it are in Phase B or C
(03_STEPS.md §1).

| # | Question | Options | Proposal | Blocks |
|---|----------|---------|----------|--------|
| O1 | Where do `Session`, `ops`, `store` and `logs` live once only the daemon opens graphs? | (a) stay in `context-api`; (b) move to `context-daemon`, so `context-api` (and every client) no longer depends on `context-trace`/`search`/`read` | (b), with the acceptance suite moving along | B1 |
| O2 | Protocol version for the new `progress` event, which replaces `read_progress`, `wait` and `wait_end` | (a) raise to 2, no old events; (b) stay at 1 and send old and new events for one release | (a): a large protocol change (the version is raised only for such changes); an older daemon is replaced when idle, as today | C3 |
| O3 | Read estimate | (a) linear: remaining bytes ÷ a rate blended from the live window and history; (b) keep the per-item cost exponent fit (`t ≈ c·xᵖ`, cost restarting at each item), now on bytes, with item sizes from the reader | (b), because reading gets slower within an item; history stores the fitted `c` and `p` per graph | C2 |
| O4 | Where measured rates are kept | (a) in memory for the daemon's lifetime (today); (b) persisted per store next to the daemon's other files | (b): estimates survive daemon restarts | C2 |
| O5 | Cost model and defaults of query commands (search, vertex, render, info, inputs, …) | (a) history per graph and command kind (moving average), default from graph file size × a default rate; (b) a fixed default per kind | (a); defaults measured once on the oracle fixtures and written down | C2 |
| O6 | Event interval | 1 s / 2 s / adaptive | Every 1 s while a request runs or is blocked, plus on every phase change; MCP forwards each event | C3 |
| O7 | A request whose graph is being loaded by another request | (a) phase `loading` with the shared load's bytes and remaining time; (b) `blocked` by the loading request | (a): the load is part of its work too | C3 |
| O8 | Starting the daemon (`--daemon start`) before the first request | (a) phase `starting` sent by `connect` on the client, estimated from the last start durations kept in the store's daemon directory; (b) no progress, as today's `daemon_start` wait | (a) | C4 |
| O9 | Default `--daemon` of the CLI and the shell without in-process mode | `start` / `connect` | `start` (as `context-mcp`); A6 uses it, changing it later is one line | — (A6 uses the proposal) |
| O10 | A CLI `read` sent as several requests (batch groups) — the daemon only knows the running one | (a) show each request's progress with a `group k/n` prefix, no estimate for later groups; (b) send the batch as one request so the daemon estimates all of it; (c) the CLI estimates later groups itself | (a) now, (b) later if wanted; (c) breaks D5 | C4 |

## 5. Phases

| Phase | Needs | Steps |
|-------|-------|-------|
| A — structure and fixes | nothing open | A1 M3 tenant names, A2 rename `backend/`, A3 shared display module without rounding, A4 `context-daemon` crate with `Host`, A5 CLI as pure client, A6 remove in-process mode, A7 progress target for every MCP tool |
| B — crate boundary | O1 | B1 move (or keep) `Session`, `ops`, `store`, `logs` |
| C — progress model | O2–O8, O10 | C1 reader signals in bytes, C2 work model and rates, C3 `progress` event in the daemon, C4 clients, C5 removal of the old model, C6 docs and live check |

Phase A changes no protocol and no estimate, so it can be implemented and
reviewed while O1–O8 and O10 are discussed. Details, files and tests: 03_STEPS.md.

## 6. Out of scope

- No data-model changes, no statistics or counting features in the graph.
- No change to tokens, permissions, leases or tenant lifetimes (beyond the
  tenant names of A1).
