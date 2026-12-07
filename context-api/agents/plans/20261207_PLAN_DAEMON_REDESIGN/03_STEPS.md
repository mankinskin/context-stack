# 03 — Steps, verification, delegation

## 1. Order

```text
Phase A (no open decisions)        Phase B (O1)     Phase C (O2–O8, O10)
A1 ─┐
A2 ─┤
A3 ─┼─► A4 ─► A5 ─► A6 ─► A7 ───►  B1 ──────────►  C1 ─► C2 ─► C3 ─► C4 ─► C5 ─► C6
```

A1, A2 and A3 have disjoint files and may run in parallel; A4–A7 run one
after the other because they touch `Cargo.toml`s, `connect/` and the test
harnesses. B1 needs O1. C1 needs O1 only for the file location (it can
start right after B1). C2–C4 need their decisions as listed in README §4.

## 2. Steps

| Step | Change | Files | Tests (each fails without the change) | Model |
|------|--------|-------|----------------------------------------|-------|
| A1 | M3: `/v1/mcp` tenants are named `<token>:<client>`, a socket session without token `<client>`, so `holder_text` adds the kind once; the status line omits `pid` when it is 0. | `tools/http/context-http/src/mcp/names.rs`, `src/mcp/mod.rs` (doc), `tools/cli/context-cli/src/daemon/status.rs`, `tools/http/context-http/tests/mcp_http/{tenants,tools}.rs`, `tools/http/context-http/README.md` (name format), daemon plan §5.6 line about the name | `daemon status` shows `mcp-http:laptop:Visual Studio Code` (not `mcp-http:mcp-http:…`); a wait's holder text names the kind once; a status line of a tenant without pid has no `pid` | Haiku 5.5 |
| A2 | Rename `context-mcp/src/client/` to `src/backend/` (01 §6). | `tools/mcp/context-mcp/src/{lib.rs,backend/**}`, docs naming the path | none new (pure move; content check of moved lines) | Haiku 5.5 |
| A3 | `context_api::display` with exact `duration_text`; delete `round_eta`; replace `approx`, CLI `elapsed` and status `duration`, MCP `eta_text`; move `wait_text`, `holder_text` into `display/` (with `pub use` at the old paths). | `context-api/src/{display/**,util/time.rs,progress/{estimate,text,mod}.rs,lib.rs}`, `tools/cli/context-cli/src/{progress/line.rs,daemon/status.rs}`, `tools/mcp/context-mcp/src/server/progress.rs` | a 47 s estimate is shown as `47s` (was `45s`/`50s`); one formatter test table for all callers; a guard (grep test) that no other `fn` formats a `Duration` in the four crates | Sonnet 5.5 |
| A4 | Crate `context-daemon` with `Host` moved from `context-api` (01 §3). | `Cargo.toml` (members), `context-daemon/**` (new), `context-api/src/{daemon/mod.rs,daemon/host/** (removed),lib.rs}`, `tools/http/context-http/{Cargo.toml,src/**}` (imports) | none new; all host tests pass in `context-daemon`; test names before/after compared | Opus 5.5 |
| A5 | `context-cli` as a pure client (01 §4). | `tools/cli/context-cli/{Cargo.toml,src/{args,serve.rs,mcp.rs,daemon/run.rs,runtime.rs,backend/**},tests/**}`, `context-api/src/daemon/connect/{mod.rs,reach/start.rs}` (`self_hosts`), READMEs, `05_MCP.md`, `04_CLIENT_SHELL.md` | `context-cli daemon start` spawns `context-http` (a test with a fake host binary on `PATH` records its argv); `context-cli serve` and `context-cli mcp` are unknown subcommands; `cargo tree -p context-cli` has no `context-http`/`context-mcp`/`context-daemon` (outside dev-dependencies) | Sonnet 5.5 |
| A6 | Remove in-process mode (01 §5), default `start` (O9). | `context-api/src/daemon/connect/{mod.rs,in_process.rs (removed),connection.rs,reach/**}`, `tools/mcp/context-mcp/src/backend/**`, `tools/cli/context-cli/src/{args,backend,shell/commands.rs}`, test harnesses of the three tools, docs | `--daemon off` and `--daemon auto` are rejected with the list `connect, start`; with no daemon running, a CLI command starts one (default `start`); the MCP error hints no longer mention `--daemon off` | Sonnet 5.5 |
| A7 | Every MCP graph tool passes its progress target (M2a). | `tools/mcp/context-mcp/src/server/tools.rs`, `tests/daemon/progress.rs` | `context_search` on a graph behind a running write forwards the wait to its progress token | Sonnet 5.5 |
| B1 | Per O1: move `Session`, `ops`, `store`, `logs` (and the acceptance suite) to `context-daemon`, or record that they stay. | `context-api/src/{session,ops,store,logs}/**`, `context-api/tests/acceptance/**`, `context-daemon/**`, `context-http`; repository memory about `Session::execute` | none new; test names before/after; `cargo tree -p context-cli` has no `context-read` | Opus 5.5 |
| C1 | Reader signals in bytes (02 §3); the daemon converts them into today's events until C3. | `ops/read.rs` (location per B1), the host observer | byte offsets of a text with multi-byte chars equal `str::len` of the read prefix; `Items` lists the reader's own split (including empty items); throttling unchanged | Sonnet 5.5 |
| C2 | Work model and rates (02 §4), with O3–O5. | `context-daemon/src/work/**` (new), `host/{cost,admission,state,execute,guards}.rs` | every `Command` variant gets a `Work` with a finite estimate (exhaustive test over a list of all commands); queue estimate behind a write + a search is finite; rates persist across a host restart (O4(b)); the read estimate on a recorded event trace is within the documented error | Sonnet 5.5 |
| C3 | `progress` event and its emission (02 §5), O2, O6, O7; `loading` phase for the loading request and requests on the same load. | `context-api/src/event.rs`, `context-daemon/src/{work,host}/**`, `packages/context-types` | a request on a closed graph gets `loading` with the file's bytes, then its command phase; a request behind a writer gets `blocked` events every interval whose `remaining_ms` decreases; no `blocked` event for the request's own load; `elapsed_ms + remaining_ms` of consecutive events changes only by the estimate's correction | Sonnet 5.5 |
| C4 | Clients on `ProgressView` (02 §6, O8, O10): CLI display, MCP elapsed/total, shell, `connect`'s `starting` phase. | `context-api/src/{progress,display}/**`, `context-api/src/daemon/connect/reach/**`, `tools/cli/context-cli/src/progress/**`, `tools/mcp/context-mcp/src/server/progress.rs` | M1 regression: a blocked read's MCP notifications all say `blocked` until the writer ends, `progress` strictly increases, `total ≥ progress`; MCP and CLI produce the same text for the same event; countdown: `ProgressView::at(t + 3s)` shows 3 s less remaining | Sonnet 5.5 |
| C5 | Remove the old model: `ReadPlan`, `plan_read`, `ProgressTracker`, `read_progress`/`wait`/`wait_end`, `WaitReason::{Loading, DaemonStart}`, `Cost::Unknown`. | `context-api/src/{progress,event,daemon/control}/**`, users | none new; a grep test that the removed names are gone | Haiku 5.5 |
| C6 | Docs and live check: READMEs, `04_CLIENT_SHELL.md`, `05_MCP.md` (tenant end, tenant limit, tenant names, one token per client, `?token=` removal, build cleanup, daemon file locations — the open DOC task — plus crates, `progress` event, MCP progress mapping); live check §3. | docs, this plan, INDEX | — | Haiku 5.5 |

Every step keeps the code-structure rule (files ≤ 500 lines including
tests, folders per concern, one implementation of shared logic).

## 3. Verification

- **Gate per step:** `cargo test -p context-api -p context-daemon -p
  context-cli -p context-mcp -p context-http` and `cargo build
  --all-targets` (never `--workspace`; free disk with `cargo clean -p
  context-http -p context-cli -p context-mcp -p context-api -p
  context-daemon`, never a full clean). Before A4, without
  `-p context-daemon`.
- **Moves (A2, A4, B1):** test-name lists before/after are equal (modulo
  the crate prefix); moved lines compared as a multiset of trimmed lines,
  ignoring `use`/`mod` lines and visibility.
- **Live check (after A7, then after C4)**, with the three tools
  installed (`cargo install --path` for `context-http`, `context-cli`,
  `context-mcp`) and a simulated MCP chat as in the daemon plan's §10:
  - daemon-plan §9 steps 11, 13, 19 (M1–M3);
  - after C4 additionally: a read on a closed graph shows `loading` with
    MB and time, then `reading` with item and bytes, then `saving`; a
    second client's read shows `blocked … left` counting down every
    second; VS Code's progress bar (`progress`/`total`) moves forward
    and does not jump back.

## 4. Delegation

- One background agent per step on the model in §2; agents commit their
  own files per step (green parts may be separate commits) with the
  Copilot co-author trailer; nothing is pushed.
- After each step a code review; after A5/A6 (process spawning, default
  `start`) and C3 (events to tenants) also a security review. Every
  finding is fixed with a regression test that fails without the fix.
- Results (commits, reviews) go into §5 of this file.

## 5. Results

| Step | Commits | Reviews |
|------|---------|---------|
