# 03 — Steps, verification, delegation

## 1. Order

Layout first, behaviour second: steps that only move code come first, so
every later step is written once, against the final crates and paths.

```text
Phase 1 (moves, no behaviour change)
1.1 ─┐
1.2 ─┴─► 1.3
         Phase 2 (removals; the graph move they unblock)
         ─► 2.1 ─► 2.2 ─► 2.3
                           Phase 3 (fixes on the new layout)
                           ─► 3.1 ∥ 3.2 ─► 3.3 ─► 3.4 ─► live check
                                                          Phase 4 (cost models)
                                                          ─► 4.1 ─► 4.2 ─► 4.3 ─► 4.4
                                                                                   Phase 5 (progress event)
                                                                                   ─► 5.1 ─► 5.2 ─► 5.3 ─► 5.4
```

- **Phase 1** only moves and renames: test names and moved lines are
  checked to be equal (§3). 1.1 and 1.2 have disjoint files and may run in
  parallel; 1.3 follows (shares `context-api/src/lib.rs` with 1.2).
- **Phase 2** removes code, which changes behaviour on purpose, and does
  the second large move. 2.1 (no in-process mode) must precede 2.2: the
  in-process route in `context-api/src/daemon/connect/{in_process,
  connection,mod}.rs` holds a `Session`, so `Session` cannot leave
  `context-api` before it is gone. 2.3 (pure CLI) follows 2.2 so its
  harness changes use the final crates; only after 2.3 does `cargo tree -p
  context-cli` lose the graph crates (today's default features `server`
  and `mcp` pull in `context-http`).
- **Phase 3** changes behaviour inside the new layout. 3.1 and 3.2 have
  disjoint files; 3.3 follows 3.1 (both edit the CLI's `daemon/status.rs`);
  3.4 follows 3.3 (both edit the CLI's `progress/`).
- **Phase 4** needs only 2.2 (`ops/read.rs` and the host in
  `context-daemon`); it runs after Phase 3 to keep one change set at a
  time. 4.1–4.4 do not change the protocol: until 5.1 the daemon still
  sends today's events, with estimates from the models, so every commit
  between the phases works.
- **4.2 rework:** before 4.2 is accepted, its uncommitted work is
  reworked by [04_WORK_REWORK.md](04_WORK_REWORK.md) (R0–R9); R7 replaces
  4.3 with an extended scope (removes `Rates`/`Cost` from the daemon).
- **4.4 and Phase 5 moved (2026-12-09)** to
  [20261209_PLAN_THIN_DAEMON](../20261209_PLAN_THIN_DAEMON/05_PROGRESS_EVENT.md)
  (steps D4, E1–E4), sequenced after the thin-daemon steps; the rows
  below remain as the original specification.
- **Phase 5** introduces the `progress` event (D19: chars for `reading`,
  bytes for `loading`/`saving`) and moves the clients to it.

## 2. Steps

| Step | Change | Files | Tests (each fails without the change) | Model |
|------|--------|-------|----------------------------------------|-------|
| 1.1 | Rename `context-mcp/src/client/` → `src/backend/` (01 §8). | `tools/mcp/context-mcp/src/{lib.rs,backend/**}`, docs naming the path | none new (move; moved-line check) | Haiku 5.5 |
| 1.2 | Module `context_api::display`: move `util::time::approx`, `progress/text.rs` `wait_text` and `holder_text` into `display/{time,wait,holder}.rs` unchanged, `pub use` at the old paths (02 §7). | `context-api/src/{display/**,util/time.rs,progress/{text,mod}.rs,lib.rs}` | none new (move; moved-line check) | Haiku 5.5 |
| 1.3 | Crate `context-daemon` with `Host` (01 §3). | root `Cargo.toml`, `context-daemon/**` (new), `context-api/src/{daemon/**,lib.rs}`, `tools/http/context-http/{Cargo.toml,src/**}` | none new; host test names before/after equal | Opus 5.5 |
| 2.1 | No in-process mode; default `start` for all clients (01 §6). | `context-api/src/daemon/connect/**` (`in_process.rs` removed), `tools/mcp/context-mcp/src/backend/**`, `tools/cli/context-cli/src/{args,backend,shell/commands.rs}`, `tools/cli/context-cli/tests/daemon/{connect,feedback}.rs`, test harnesses of the three tools, docs; repository memory on routing | `--daemon off`/`auto` are rejected listing `connect, start`; with no daemon running, a CLI command starts one; with one running, it connects; MCP error hints no longer mention `--daemon off`; `Connection` has no `Session` | Sonnet 5.5 |
| 2.2 | `Session`, `ops`, `store`, `logs`, `ascii_graph`, `base64`, the acceptance suite and graph fixtures to `context-daemon`; `write_atomic` to `context_api::util::file`; `context-api` drops the graph crates (01 §4). | `context-api/**`, `context-daemon/**`, `tools/*/Cargo.toml`, all `use` sites, guard test, repository memory on `Session::execute` | `cargo tree -p context-api` and `-p context-mcp` contain no `context-trace`/`search`/`read`; the guard rejects `context_daemon` in client `src/`; test names before/after equal | Opus 5.5 |
| 2.3 | Pure CLI (01 §5). | `tools/cli/context-cli/{Cargo.toml,src/{args,serve.rs,mcp.rs,daemon/run.rs,runtime.rs,backend/**},tests/**}`, `context-api/src/daemon/connect/{mod.rs,reach/start.rs}` (`self_hosts`), READMEs, `04_CLIENT_SHELL.md`, `05_MCP.md` | `context-cli daemon start` spawns `context-http` (a fake host on `PATH` records its argv); `serve` and `mcp` are unknown subcommands; `cargo tree -p context-cli` has no `context-http`/`context-mcp`/`context-daemon`/graph crate outside dev-dependencies | Sonnet 5.5 |
| 3.1 | M3: `/v1/mcp` tenants are named `<token>:<client>` (without token `<client>`), so `holder_text` adds the kind once; the status line omits `pid` when it is 0. | `tools/http/context-http/src/mcp/{names,mod}.rs`, `tools/cli/context-cli/src/daemon/status.rs`, `tools/http/context-http/tests/mcp_http/{tenants,tools}.rs`, `tools/http/context-http/README.md`, daemon plan §5.6 (name format) | `daemon status` shows `mcp-http:laptop:Visual Studio Code`; a wait's holder text names the kind once; a status line of a tenant without pid has no `pid` | Haiku 5.5 |
| 3.2 | Every MCP graph tool passes its progress target (M2a). | `tools/mcp/context-mcp/src/server/tools.rs`, `tools/mcp/context-mcp/tests/daemon/progress.rs` | `context_search` behind a running write forwards the wait to its progress token | Sonnet 5.5 |
| 3.3 | Exact time display: `display::duration_text` replaces `approx`, the CLI's `elapsed` and status `duration`, MCP's `eta_text`; `round_eta` is deleted (02 §7). | `context-api/src/{display/time.rs,util/time.rs,progress/estimate.rs}`, `tools/cli/context-cli/src/{progress/line.rs,daemon/status.rs}`, `tools/mcp/context-mcp/src/server/progress.rs` | a 47 s estimate shows `47s` (was `45s`); one formatter table for all callers; a grep test that no other `fn` in the five crates formats a `Duration` | Sonnet 5.5 |
| 3.4 | One request per read: framed multi-input body on the read route; CLI sends one request (01 §7). | `tools/http/context-http/src/routes/graph.rs` (+ `routes/read_stream.rs` if it grows), `context-api/src/daemon/client/requests.rs`, `tools/cli/context-cli/src/backend/remote.rs`, `tools/cli/context-cli/src/progress/**` (group mapping removed), tests | a read of two 2 MiB texts and three small ones is one request (one request id in the daemon's log/status) with the same report as before; a wrong byte count or invalid UTF-8 in the body is a `bad_request`; an input above `max_body` is `413` before the body is read | Sonnet 5.5 |
| 4.1 | Reader signals `Items`, `Item`, `Chars`, `Saving` (02 §3); the daemon maps them to today's events. | `context-daemon/src/ops/read.rs`, the host observer | `Items` lists the reader's own split (empty items included); throttling unchanged; today's event sequence unchanged (snapshot test) | Sonnet 5.5 |
| 4.2 | `CostCurve` and per-kind, per-graph models; `Work` for every command; `WorkTracker` (02 §4). | `context-daemon/src/work/**` (new), `host/{cost,admission,state,execute,guards}.rs` | every `Command` variant gets a `Work` with a finite estimate (exhaustive match test); the fit recovers `c`, `p` of synthetic samples; a read's remaining time on a recorded event trace stays within the documented error | Sonnet 5.5 |
| 4.3 | Blocked estimates from the trackers, never `None`; status, `GraphBusy` and `Busy` use them. | `context-daemon/src/host/{admission,state,status}.rs` | a request behind a write and a search has a finite estimate (was `None`); behind a load it equals the load's remaining time | Sonnet 5.5 |
| 4.4 | Debug measurement records (02 §4). | `context-daemon/src/work/records.rs`, `context-api/src/daemon/paths/**` (file name) | in a debug build a finished read appends one line per phase; the file has mode `0600`; a release build (`cfg(not(debug_assertions))` unit test of the writer selection) writes nothing | Haiku 5.5 |
| 5.1 | `progress` event and its emission (02 §5); `loading` phase for the loader, `blocked(loading)` for the others; `context_open_graph`/`context_close_graph` get an event channel so their load/save reports progress (gap left by 3.2); `amount.unit` = chars for `reading`, bytes for `loading`/`saving`. | `context-api/src/event.rs`, `context-daemon/src/{work,host}/**`, `packages/context-types` | a request on a closed graph gets `loading` with the file's bytes, then its command's phase; a read's `reading` amount is in chars; a concurrent request gets `blocked` with reason `loading`; a request behind a writer gets `blocked` events every interval with decreasing `remaining_ms`; no `blocked` event for the request's own work | Sonnet 5.5 |
| 5.2 | Clients on `ProgressView`: CLI, shell, MCP elapsed/total, `connect`'s `starting` (02 §6, §7). | `context-api/src/{progress,display,daemon/connect/reach}/**`, `tools/cli/context-cli/src/progress/**`, `tools/mcp/context-mcp/src/server/progress.rs` | M1 regression: a blocked read's MCP notifications say `blocked` until the writer ends, `progress` strictly increases, `total ≥ progress`; MCP and CLI produce the same text for one event; `ProgressView::at(t + 3s)` shows 3 s less remaining | Sonnet 5.5 |
| 5.3 | Remove the old model: `ReadPlan`, `plan_read`, `ProgressTracker`, `read_progress`/`wait`/`wait_end` emission and types, `WaitReason::DaemonStart`, `Cost`, `Rates`. | `context-api/src/{progress,event,daemon/control}/**`, `context-daemon/**`, users | a grep test that the removed names are gone | Haiku 5.5 |
| 5.4 | Docs and live check: READMEs, `04_CLIENT_SHELL.md`, `05_MCP.md` (the old DOC task: tenant end, tenant limit, tenant names, one token per client, `?token=` removal, build cleanup, daemon file locations; plus crates, `progress` event, MCP mapping, one request per read); live check §3; plan status and INDEX. | docs, this plan, INDEX | — | Haiku 5.5 |

Every step keeps the code-structure rule (files ≤ 500 lines including
tests, folders per concern, one implementation of shared logic).

## 3. Verification

- **Gate per step:** `cargo test -p context-api -p context-daemon -p
  context-cli -p context-mcp -p context-http` (without `-p context-daemon`
  before 1.3) and `cargo build --all-targets`. Never `--workspace`; free
  disk with `cargo clean -p <the five crates>`, never a full clean.
- **Moves (1.1, 1.2, 1.3, 2.2):** test-name lists before/after equal
  (modulo the crate); moved lines compared as a multiset of trimmed lines,
  ignoring `use`/`mod` lines and visibility. A move step changes no test
  body and no assertion; if one must change, the step is split.
- **Live check after Phase 3**, with `context-http`, `context-cli` and
  `context-mcp` installed (`cargo install --path …`) and a simulated MCP
  chat as in the daemon plan's §10: §9 steps 11, 13, 19 (M3 fixed; M1/M2
  still visible, expected), a `context-cli read` of several large files as
  one request, `--daemon off` rejected.
- **Live check after 5.2:** a read on a closed graph shows `loading` with
  MB and time, then `reading` with item and chars, then `saving`; a
  second client's read shows `blocked … left` counting down every second;
  a third request during the load shows `blocked` on `loading`; VS Code's
  progress (`progress`/`total`) moves forward without jumps back.

## 4. Delegation

- One background agent per step on the model in §2; agents commit their
  files per step (green parts may be separate commits) with the Copilot
  co-author trailer; nothing is pushed.
- After each step a code review; after 2.1/2.3 (process spawning, default
  `start`), 3.4 (new request body) and 5.1 (events to tenants) also a
  security review. Every finding is fixed with a regression test that
  fails without the fix.
- Results go into §5.

## 5. Results

| Step | Commits | Reviews |
|------|---------|---------|
| 1.1 | 780599d | code review: no findings; test names equal modulo `client::`→`backend::` |
| 1.2 | be0dcc0 | code review: no findings; 3 tests moved with their names |
| 1.3 | be54f39 | code review: no findings; 412 test names equal modulo `daemon::host::`→`host::`; 3552 moved lines equal; gate 411 passed, 1 ignored |
| 2.1 | 90265db, 12ff56d, bc63b7e; fix 6dc8a92 | code review: no bugs in 2.1; found a pre-existing race in `serve` attach (listener before token) → fixed with `an_attached_listener_never_exists_without_its_token` (fails 3/3 without the fix) and `a_failed_attach_revokes_its_token`; `client_equivalence` failures traced to concurrent rebuilds of `target/debug/context-cli` (the daemon's "binary replaced" note), not to 2.1. Security review: no findings. Gate twice: 411 passed, 1 ignored; no leaked daemons |
| 2.2 | c7cdf95, 8f6e5e3; fix 14c5f86 | code review: pure move confirmed; `test-api` (crash hook of `write_atomic`) not enabled in normal builds; one finding: the guard read only the plain `[dependencies]` table → now reads `cargo metadata` (fails with a graph crate in `[target.'cfg(unix)'.dependencies]`). No graph crate in `cargo tree -p context-api`/`-p context-mcp`. Gate 412 passed, 1 ignored; no leaked daemons |
| 2.3 | 1213bdb, 37d76da, 796425a; fix bd86e41 | security review: no findings. Code review: two test-infrastructure findings — tests could run a stale `context-http` (built only when missing) and `built_host` relinked it with other features than `cargo test` → one helper runs `cargo test -p context-http --no-run` once per test process (verified: fresh binary keeps its mtime, a source change rebuilds it). `cargo tree -p context-cli` has no server or graph crate. Gate twice 414 passed, 1 ignored; no leaked daemons |
| 3.1 | aaa2bd6 | code review: no findings (names are display only, tenants keyed by id). New tests fail without the fix. Gate 416 passed, 1 ignored; no leaked daemons |
| 3.2 | 43548a6; test fix 5fe9c9c | code review: no findings. New test `a_search_behind_a_running_write_reports_the_wait` fails without the fix (the writer is an overwriting create: searches run beside a plain read). Open gap: `context_open_graph`/`context_close_graph` use control calls without an event channel, so they still send no progress — to be covered by 5.1 (a load is a `loading` phase of the request). Flaky `a_second_daemon_refuses_when_the_other_places_lock_is_held` (4/15 in parallel): a concurrently forked child keeps the locked file until exec → the test waits for the release. Gate twice 417 passed, 1 ignored |
| 3.3 | 5ca2df1 | Agent blocked by a content policy before finishing; finished directly (two tests still expected rounded values: MCP `messages`, daemon `queued_reads_wait…` now ±1 s). Code review: rounding also throttled the daemon's wait re-sends (≈2× more wait events with exact ETAs) → CLI line mode prints a wait again only when more than its estimate's value changed (test fails without it); the event rate itself is replaced in 5.1 (1 s interval). Gate twice 419 passed, 1 ignored |
| 3.4 | 6fc31a8; tests df97a11 | Security review: one finding (MEDIUM, 8/10) — no total cap and the permission check after buffering all inputs → fixed: `--max-read-total` (default 1 GiB, checked sum) and `write` checked before the body (tests fail without the fix). Code review: (1) an older protocol-1 daemon would store the framed body as one text — accepted under D20 (all binaries the same build); (2) reads with > 10 000 inputs or a header > 1 MiB now fail where `/v1/execute` took them — no fallback by decision (open: raise the limits if needed). Flaky tests under load fixed (exact estimates, delayed lock release). Gate four times 425 passed, 1 ignored |
| 4.1 | See commit containing this row | Code review: no findings. Reader signals cover the actual split, empty items, character counts and saving; the adapter preserves the existing event sequence and 100 ms throttling. Five-crate gate: 429 passed, 1 ignored; `cargo build -j 4 --all-targets` passed. |
| 4.2 | Accepted; reworked by [04_WORK_REWORK.md](04_WORK_REWORK.md) (R0–R6/R9) | Functional `Work`/`Progress` core, success-gated model training, resolution signals and behavior-based tests; the defaults are documented below as a rough bootstrap, not a calibration. After R6/R9, the gate passed 480 tests, 1 ignored. |
| 4.3 | Done as rework R7 ([04_WORK_REWORK.md](04_WORK_REWORK.md) §6) | Blocked, close and lease estimates from the running requests' trackers and `Models`; the old `Rates`/`Cost` estimator removed from the daemon. Gate 482 passed, 1 ignored. |

#### 4.2 bootstrap measurements

The defaults are a rough bootstrap, not a calibration. They were estimated
from isolated phase timings on oracle fixtures and a recorded read trace:
size-dependent work uses rounded log-space fits or trace rates, while
constant-size work uses fixture-run timings. `Models::train` refines these
defaults from samples returned by successful requests; failed requests
discard their samples.

### Phase 3 live check (2026-12-08)

Installed `context-cli`, `context-http` and `context-mcp` all report 0.1.0.
Checks used an isolated store, two stdio MCP processes simulating chats,
and a streamable HTTP MCP client; no VS Code UI was exercised.

| Check | Result |
|-------|--------|
| 11 — queued read (M1) | Both reads succeeded. While the second was queued, its progress alternated between `waiting for ... write` and `input · ETA estimating...`, with a growing total. M1 remains reproducible as expected. |
| Search progress forwarding (3.2) | A search blocked by another MCP client's overwriting create received a wait notification and succeeded. |
| 13 — close and reload (M2) | `close` unloaded the graph; an MCP search reloaded it and succeeded in 1.03 s, with no progress notification. M2 remains reproducible as expected. |
| 19 — HTTP MCP (M3) | HTTP and stdio searches returned the same result. Status showed `mcp-http:<token>:Visual Studio Code` once, with no `pid 0`; DELETE returned 202 and removed the tenant. |
| Multi-file read (3.4) | Two 2 MiB files and three small files produced five inputs and one daemon `read` log entry (4,194,337 bytes). The large files were mostly empty-line padding, with about 5 KiB of content each; this validates transport and request grouping, not sustained processing of 4 MiB of nonempty text. |
| Removed mode | `context-cli --daemon off list` exited 2, listing `connect` and `start`. |

The isolated daemon was stopped and its status confirmed `running: false`.
