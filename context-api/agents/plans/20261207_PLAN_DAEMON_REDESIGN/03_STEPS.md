# 03 — Steps, verification, delegation

## 1. Order

```text
Phase A (structure, nothing open)
A1 ─┐
A2 ─┼─► A4 ─► A8 ─► A5 ─► A6 ─► A9 ─► A7
A3 ─┘
                      Phase B (cost models, nothing open)
                      ─► B1 ─► B2 ─► B3 ─► B4
                                              Phase C (needs Q1, Q2)
                                              ─► C1 ─► C2 ─► C3 ─► C4
```

- A1, A2, A3 have disjoint files and may run in parallel.
- A4 → A8 → A5 → A6 → A9 → A7 run one after the other: they share
  `Cargo.toml`s, `connect/`, the CLI backend and the test harnesses. A8
  comes before A5/A6 so their test harnesses use the final crates once.
- B runs after A (B1 changes `ops/read.rs` in its new place). B1–B4 do
  not change the protocol: until C1 the daemon still sends today's events,
  now with estimates from the models.
- C needs Q1 (C1) and Q2 (C2).

## 2. Steps

| Step | Change | Files | Tests (each fails without the change) | Model |
|------|--------|-------|----------------------------------------|-------|
| A1 | M3: `/v1/mcp` tenants are named `<token>:<client>` (without token `<client>`), so `holder_text` adds the kind once; the status line omits `pid` when it is 0. | `tools/http/context-http/src/mcp/{names,mod}.rs`, `tools/cli/context-cli/src/daemon/status.rs`, `tools/http/context-http/tests/mcp_http/{tenants,tools}.rs`, `tools/http/context-http/README.md`, daemon plan §5.6 (name format) | `daemon status` shows `mcp-http:laptop:Visual Studio Code`; a wait's holder text names the kind once; a status line of a tenant without pid has no `pid` | Haiku 5.5 |
| A2 | Rename `context-mcp/src/client/` → `src/backend/` (01 §8). | `tools/mcp/context-mcp/src/{lib.rs,backend/**}`, docs naming the path | none new (move; moved-line check) | Haiku 5.5 |
| A3 | `context_api::display` with exact `duration_text`; delete `round_eta`; replace `approx`, CLI `elapsed`, status `duration`, MCP `eta_text`; move `wait_text`, `holder_text` to `display/` (`pub use` at the old paths). | `context-api/src/{display/**,util/time.rs,progress/{estimate,text,mod}.rs,lib.rs}`, `tools/cli/context-cli/src/{progress/line.rs,daemon/status.rs}`, `tools/mcp/context-mcp/src/server/progress.rs` | a 47 s estimate shows `47s` (was `45s`); one formatter table for all callers; a grep test that no other `fn` in the four crates formats a `Duration` | Sonnet 5.5 |
| A4 | Crate `context-daemon` with `Host` (01 §3). | root `Cargo.toml`, `context-daemon/**` (new), `context-api/src/{daemon/**,lib.rs}`, `tools/http/context-http/{Cargo.toml,src/**}` | none new; host test names before/after equal | Opus 5.5 |
| A8 | `Session`, `ops`, `store`, `logs`, `ascii_graph`, the acceptance suite and graph fixtures to `context-daemon`; `write_atomic` to `context_api::util::file`; `context-api` drops the graph crates (01 §4). | `context-api/**`, `context-daemon/**`, `tools/*/Cargo.toml`, all `use` sites, guard test, repository memory on `Session::execute` | `cargo tree -p context-cli` and `-p context-mcp` contain no `context-trace`/`search`/`read`; the guard rejects `context_daemon` in client `src/`; test names before/after equal | Opus 5.5 |
| A5 | Pure CLI (01 §5). | `tools/cli/context-cli/{Cargo.toml,src/{args,serve.rs,mcp.rs,daemon/run.rs,runtime.rs,backend/**},tests/**}`, `context-api/src/daemon/connect/{mod.rs,reach/start.rs}` (`self_hosts`), READMEs, `04_CLIENT_SHELL.md`, `05_MCP.md` | `context-cli daemon start` spawns `context-http` (a fake host on `PATH` records its argv); `serve` and `mcp` are unknown subcommands; `cargo tree -p context-cli` has no `context-http`/`context-mcp`/`context-daemon` outside dev-dependencies | Sonnet 5.5 |
| A6 | No in-process mode; default `start` for all clients (01 §6). | `context-api/src/daemon/connect/**` (`in_process.rs` removed), `tools/mcp/context-mcp/src/backend/**`, `tools/cli/context-cli/src/{args,backend,shell/commands.rs}`, test harnesses of the three tools, docs; repository memory on routing | `--daemon off`/`auto` are rejected listing `connect, start`; with no daemon running, a CLI command starts one; with one running, it connects; MCP error hints no longer mention `--daemon off` | Sonnet 5.5 |
| A9 | One request per read: framed multi-input body on the read route; CLI sends one request (01 §7). | `tools/http/context-http/src/routes/graph.rs` (+ a `routes/read_stream.rs` if it grows), `context-api/src/daemon/client/requests.rs`, `tools/cli/context-cli/src/backend/remote.rs`, `context-cli/src/progress/**` (group mapping removed), tests | a read of two 2 MiB texts and three small ones is one request (one request id in the daemon's log/status) with the same report as before; a wrong byte count or invalid UTF-8 in the body is a `bad_request`; an input above `max_body` is `413` before the body is read | Sonnet 5.5 |
| A7 | Every MCP graph tool passes its progress target (M2a). | `tools/mcp/context-mcp/src/server/tools.rs`, `tests/daemon/progress.rs` | `context_search` behind a running write forwards the wait to its progress token | Sonnet 5.5 |
| B1 | Reader signals `Items`, `Item`, `Chars`, `Saving` (02 §3); the daemon maps them to today's events. | `context-daemon/src/ops/read.rs`, the host observer | `Items` lists the reader's own split (empty items included); throttling unchanged; today's event sequence unchanged (snapshot test) | Sonnet 5.5 |
| B2 | `CostCurve` and per-kind, per-graph models; `Work` for every command; `WorkTracker` (02 §4). | `context-daemon/src/work/**` (new), `host/{cost,admission,state,execute,guards}.rs` | every `Command` variant gets a `Work` with a finite estimate (exhaustive match test); the fit recovers `c`, `p` of synthetic samples; a read's remaining time on a recorded event trace stays within the documented error | Sonnet 5.5 |
| B3 | Blocked estimates from the trackers, never `None`; status, `GraphBusy` and `Busy` use them. | `context-daemon/src/host/{admission,state,status}.rs` | a request behind a write and a search has a finite estimate (was `None`); behind a load it equals the load's remaining time | Sonnet 5.5 |
| B4 | Debug measurement records (02 §4). | `context-daemon/src/work/records.rs`, `context-api/src/daemon/paths/**` (file name) | in a debug build a finished read appends one line per phase; the file has mode `0600`; a release build (`cfg(not(debug_assertions))` unit test of the writer selection) writes nothing | Haiku 5.5 |
| C1 | `progress` event and its emission (02 §5); `loading` phase for the loader, `blocked(loading)` for the others; Q1 unit. | `context-api/src/event.rs`, `context-daemon/src/{work,host}/**`, `packages/context-types` | a request on a closed graph gets `loading` with the file's bytes, then its command's phase; a concurrent one gets `blocked` with reason `loading`; a request behind a writer gets `blocked` events every interval with decreasing `remaining_ms`; no `blocked` event for the request's own work | Sonnet 5.5 |
| C2 | Clients on `ProgressView`: CLI, shell, MCP elapsed/total, `connect`'s `starting`; Q2 behaviour with an older daemon (02 §6, §7). | `context-api/src/{progress,display,daemon/connect/reach}/**`, `tools/cli/context-cli/src/progress/**`, `tools/mcp/context-mcp/src/server/progress.rs` | M1 regression: a blocked read's MCP notifications say `blocked` until the writer ends, `progress` strictly increases, `total ≥ progress`; MCP and CLI produce the same text for one event; `ProgressView::at(t + 3s)` shows 3 s less remaining; Q2 test with a stub daemon that sends no `progress` | Sonnet 5.5 |
| C3 | Remove the old model: `ReadPlan`, `plan_read`, `ProgressTracker`, `read_progress`/`wait`/`wait_end` emission and types, `WaitReason::DaemonStart`, `Cost`, `Rates`. | `context-api/src/{progress,event,daemon/control}/**`, `context-daemon/**`, users | a grep test that the removed names are gone | Haiku 5.5 |
| C4 | Docs and live check: READMEs, `04_CLIENT_SHELL.md`, `05_MCP.md` (the old DOC task: tenant end, tenant limit, tenant names, one token per client, `?token=` removal, build cleanup, daemon file locations; plus crates, `progress` event, MCP mapping, one request per read); live check §3; plan status and INDEX. | docs, this plan, INDEX | — | Haiku 5.5 |

Every step keeps the code-structure rule (files ≤ 500 lines including
tests, folders per concern, one implementation of shared logic).

## 3. Verification

- **Gate per step:** `cargo test -p context-api -p context-daemon -p
  context-cli -p context-mcp -p context-http` (without `-p context-daemon`
  before A4) and `cargo build --all-targets`. Never `--workspace`; free
  disk with `cargo clean -p <the five crates>`, never a full clean.
- **Moves (A2, A4, A8):** test-name lists before/after equal (modulo the
  crate); moved lines compared as a multiset of trimmed lines, ignoring
  `use`/`mod` lines and visibility.
- **Live check after A7**, with `context-http`, `context-cli` and
  `context-mcp` installed (`cargo install --path …`) and a simulated MCP
  chat as in the daemon plan's §10: §9 steps 11, 13, 19 (M3 fixed; M1/M2
  still visible, expected), a `context-cli read` of several large files as
  one request, `--daemon off` rejected.
- **Live check after C2:** a read on a closed graph shows `loading` with
  MB and time, then `reading` with item and chars, then `saving`; a
  second client's read shows `blocked … left` counting down every second;
  a third request during the load shows `blocked` on `loading`; VS Code's
  progress (`progress`/`total`) moves forward without jumps back.

## 4. Delegation

- One background agent per step on the model in §2; agents commit their
  files per step (green parts may be separate commits) with the Copilot
  co-author trailer; nothing is pushed.
- After each step a code review; after A5/A6 (process spawning, default
  `start`), A9 (new request body) and C1 (events to tenants) also a
  security review. Every finding is fixed with a regression test that
  fails without the fix.
- Results go into §5.

## 5. Results

| Step | Commits | Reviews |
|------|---------|---------|
