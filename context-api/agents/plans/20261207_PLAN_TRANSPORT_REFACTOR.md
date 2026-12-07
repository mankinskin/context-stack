# Plan: code-quality refactoring of the transport crates

**Date:** 2026-12-07 · **Status:** ✅ done (2026-12-07, §8) ·
**Scope:** `context-api`, `context-cli`, `context-http`, `context-mcp`
(sources and tests) ·
**Before:** M1–M3 of [20261204_PLAN_DAEMON_FOLLOWUPS](20261204_PLAN_DAEMON_FOLLOWUPS.md)
(they are fixed on the new structure).

## 1. Goal

The daemon work grew a few files to 1,000–3,800 lines, kept everything of
`context-mcp` and `context-http` in flat `src/` folders, and copied small
generic helpers into several crates. This plan restructures the code
**without changing behaviour**, so that the M fixes and later work touch
small, clearly named files.

## 2. Requirements

**R1 — Files of at most ~400–500 lines, each with one responsibility.**
- Target ≤ 400 lines per `.rs` file; hard limit 500 lines of file length,
  inline tests and comments included (Q1).
- Inline test modules over ~50 lines move to a sibling file
  (`#[cfg(test)] mod tests;` → `<module>/tests.rs` or `tests/<topic>.rs`);
  the test files obey the same limit and are split by topic.
- Integration tests (`<crate>/tests/*.rs`) over 500 lines become a
  directory `tests/<suite>/main.rs` with topic modules. **One test binary
  per suite stays one binary** (every extra binary costs link time and
  disk space, see F7 of the follow-ups).
- Allowed exceptions (to be named in §8 with a reason): a single macro
  block that cannot be split (e.g. `#[tool_router] impl` of rmcp, which
  must hold all tools), and generated code.

*Why:* a file that fits on a few screens can be read and reviewed as a
whole; a file per responsibility makes the name tell where code lives
and keeps diffs of unrelated changes apart (fewer merge conflicts between
parallel tasks, which the earlier waves had to plan around). Small files
also make the agents' context cheaper: an agent reads the 300 lines it
needs instead of a 3,800-line file in slices.

**R2 — Deep module hierarchies that group related code.**
- A concern with more than one file gets a folder (`mod.rs`, as in the
  existing `store/`, `ops/`, `args/`); folders nest by concern, e.g.
  `daemon/host/admission.rs`.
- `mod.rs` holds the module's public types and re-exports, not the bulk
  of the logic.
- **Public paths stay valid**: the old paths (`context_api::host::Host`,
  `context_api::client::RemoteBackend`, …) are kept by `pub use`
  re-exports, so callers and the TypeScript bindings do not change.
- Visibility stays as narrow as before: items that were private to a file
  become `pub(super)`/`pub(in …)`, never `pub`.

*Why:* the folder tree becomes the map of the architecture (client side,
daemon side, session, presentation); related files are found together,
and module privacy keeps internals of one concern hidden from the others.
Re-exports separate the internal layout from the API, so the layout can
change without breaking users.

**R3 — One implementation of generic logic, parameterized per context.**
- Logic that is the same in several places (formatting, parsing, platform
  calls, test fixtures) exists once, in the lowest crate that all users
  depend on, with parameters for what differs (e.g. the kind prefix of a
  holder name, the unit of a duration).
- Layering stays as decided: `context-api` may hold shared *transport*
  helpers (formatting of its own events, platform calls) but no graph
  algorithms; tools keep only tool-specific presentation.

*Why:* copies drift apart (M3 is such a drift: two `holder_text` copies
and a name format that assumed neither), every fix must be found and
repeated in each copy, and tests cover only one of them. One
parameterized implementation is tested once and fixed once.

**Non-goals:** no behaviour, output, protocol or API change; no fixes of
M1–M3 (they follow this plan); no renames of public items; no formatting
run (`cargo fmt` is not used in this repository; keep the style by hand:
vertical parameters, nested vertical `use` blocks).

## 3. Inventory (2026-12-07, `main` at e28e788)

### 3.1 Files over 400 lines

`code` is the part before the first `#[cfg(test)]` (for
`context-cli/src/progress.rs` the tests sit in the middle; the file has
≈ 600 lines of code).

| Lines | Code | Tests | File |
|------:|-----:|------:|------|
| 3810 | 2774 | 1036 | `context-api/src/host.rs` |
| 2022 | 1711 | 311 | `context-api/src/client.rs` |
| 1707 | 1231 | 476 | `context-api/src/session.rs` |
| 1485 | 1373 | 112 | `context-api/src/connect.rs` |
| 1287 | 640 | 647 | `context-api/src/progress.rs` |
| 1055 | 490 | 565 | `context-api/src/control.rs` |
| 819 | 700 | 119 | `context-api/src/store/mod.rs` |
| 574 | 466 | 108 | `context-api/src/log_parser.rs` |
| 553 | 348 | 205 | `context-api/src/daemon.rs` |
| 525 | 387 | 138 | `context-api/src/ops/render.rs` |
| 496 | 343 | 153 | `context-api/src/ops/read.rs` |
| 438 | 438 | – | `context-api/src/types/mod.rs` |
| 411 | 411 | – | `context-api/src/command.rs` |
| 405 | – | 405 | `context-api/src/logs/tests.rs` |
| 1370 | 1204 | 166 | `context-mcp/src/server.rs` |
| 537 | 513 | 24 | `context-mcp/src/client.rs` |
| 1334 | 1334 | – | `context-http/src/state.rs` |
| 1017 | 1017 | – | `context-http/src/routes.rs` |
| 703 | 703 | – | `context-http/src/daemon.rs` |
| 639 | 639 | – | `context-http/src/mcp.rs` |
| 519 | 519 | – | `context-http/src/ws.rs` |
| 1008 | 965 | 43 | `context-cli/src/shell.rs` |
| 868 | ≈600 | ≈270 | `context-cli/src/progress.rs` |
| 754 | 612 | 142 | `context-cli/src/main.rs` |
| 560 | 560 | – | `context-cli/src/daemon.rs` |
| 517 | 517 | – | `context-cli/src/backend.rs` |
| 448 | 448 | – | `context-cli/src/args/mod.rs` |

Integration tests over 500 lines: `context-http/tests/lock_and_discovery.rs`
(2004), `context-http/tests/mcp_http.rs` (1197), `context-mcp/tests/tools.rs`
(959), `context-cli/tests/daemon.rs` (825), `context-mcp/tests/daemon.rs`
(794), `context-cli/tests/graph_commands.rs` (682).

Totals: `context-api` 21,023 lines, `context-http` 10,011, `context-cli`
8,696, `context-mcp` 4,364.

### 3.2 Folder structure

| Crate | Folders under `src/` | Flat files |
|-------|----------------------|------------|
| `context-api` | `logs/`, `ops/`, `store/`, `types/` | 20, including all daemon code (`host`, `client`, `connect`, `control`, `daemon`, `event`, `progress`) and the log tooling (`jq`, `log_parser`, `tracing_capture`) |
| `context-cli` | `args/`, `output/` | 12 |
| `context-mcp` | none | 6 |
| `context-http` | none | 11 |

### 3.3 Internal structure of the largest files

- **`host.rs`**: clock and timing config (123–210); tenant, lease, cost,
  rates, running/ticket and graph state types (281–730); `Waiter` (793–872);
  `impl Host` (891–1408: tenants, channels, controls, leases, shutdown and
  idle exit); `HostBackend`; guards `Call`, `Active`, `RunGuard`,
  `Admission` (1436–1566); `impl Inner` (1567–2737: hello/sweep, event
  delivery, `wait_until`, `admit_query`, `queue_write`/`ticket_step`,
  `ensure_loaded`, `finish`, `execute`, `close`, `lease`/`grant`, `load`,
  `reap`, `graph_status`); tests (2776–3810).
- **`client.rs`**: transport (`Endpoint`, agent, `Stream`), registration and
  credentials, `impl RemoteBackend` (334–1002: requests, replies, errors,
  hello/control, health, events), `EventStream`/`EventWatcher`
  (1113–1444), `mod unix` (1445–1712: peer checks, socket I/O), tests.
- **`connect.rs`**: modes and options, `Connection`, `connect`, in-process
  backend (1–689), `mod daemon` (690–1374: probing, routing, spawning,
  start lock, replace, error reports), tests.
- **`session.rs`**: config, graph slots and writer guard, `impl Session`
  (227–1197: execution, idle eviction, shutdown, slot management, `run`,
  reads, log commands), `Backend` trait, tests.
- **`context-http/state.rs`**: access scopes and permissions (107–268),
  exits, runtime/app state, `impl AppState` (395–1333: execution,
  `run_control` and every control, tenants, settings/status, listeners,
  shutdown, autosave, log tail).
- **`context-http/routes.rs`**: routers (119–243), replies/errors,
  authentication and origin guard (295–474), control routes (530–705),
  REST parameter parsing (748–858), graph routes (867–1016).
- **`context-mcp/server.rs`**: backend/controls traits, `ContextServer`
  setup and execution (149–633), progress forwarding (634–822), event text
  (822–922), the tool router (938–1193), tests.
- **`context-cli/shell.rs`**: event printing (124–224), the shell loop and
  commands (240–797), word splitting (798–894), rustyline helper, tests.

## 4. Duplicate logic to share (R3)

| # | Logic | Copies | One implementation | Parameter |
|---|-------|--------|--------------------|-----------|
| D1 | Text of wait events: `wait_text`, `holder_text` | `context-cli/src/progress.rs` 345/364, `context-mcp/src/server.rs` 822/869 | `context-api/src/progress/text.rs` | none (same wording); tool-specific prefixes stay in the tools |
| D2 | Approximate duration `~2m 03s` | `context-api/src/error.rs` `approx(ms)` and `context-cli/src/progress.rs` `approx(Duration)` (both round to 5 s and drop `00s`), `context-mcp/src/server.rs` `eta_text` (exact seconds) | `context-api/src/util/time.rs` `approx(Duration)` with **exact** seconds (Q5): `~40s`, `~2m 03s`, `~1h 05m`; MCP's `eta_text` maps `Eta` onto it | input as `Duration`; the CLI and error texts lose the 5 s rounding (the only intended output change; tests asserting rounded texts are updated, noted in §8) |
| D3 | Poison-tolerant `lock(&Mutex)` | 11 copies (`session`, `client`, `connect`, CLI `progress`/`shell`, MCP `client`/`server`, HTTP `mcp`/`state`, …) | `context-api/src/util/sync.rs` `lock` | generic `T` |
| D4 | `current_uid()` | `context-api/src/client.rs` (unix), `context-api/src/daemon.rs` (2, per cfg), `context-http/src/daemon.rs` | `context-api/src/util/unix.rs` | none |
| D5 | `parse_duration` (`30s`, `2m`) | `context-api/src/connect.rs` (pub), `context-http/src/args.rs` | the `context-api` one | none |
| D6 | `vertex_ref` (`"#123"` → index, else text) | CLI `main.rs` 447, MCP `server.rs` 930, HTTP `routes.rs` 859 | `impl FromStr for VertexRef` (or `VertexRef::parse`) in `context-api/src/types` | none |
| D7 | `write_atomic` | `context-api/src/store/file.rs` (pub), CLI `main.rs` 586 | the `context-api` one | none |
| D8 | `shutdown_signal` (Ctrl-C/SIGTERM) | CLI `serve.rs` 14, HTTP `main.rs` 100 | `context_http::shutdown_signal` (pub) | none |
| D9 | `unix_ms()` | `context-api/src/host.rs` `SystemClock`, HTTP `state.rs` 369 | `util/time.rs` `unix_ms`, used by `SystemClock` | none |
| D10 | Building an `ErrorResponse` from kind, message, hint | MCP `error_response`, `client.rs` `error`/`error_reply`, `connect.rs` `response`, HTTP `routes.rs` `error`/`error_reply` | a constructor on `ErrorResponse` (`ErrorResponse::new(id, kind, message)` + `with_hint`) | id, kind, message, hint |
| D11 | Test fixtures: private (`0700`) store directory, word corpus (`words`/`corpus`), uid, spawning and stopping a daemon, reading `daemon status` tenants/leases | CLI `tests/common`, `tests/daemon.rs`; HTTP `tests/common`, `lock_and_discovery.rs`, `mcp_http.rs`, `lock_release.rs`; MCP `tests/daemon.rs`, `tests/tools.rs` | `context-api` feature `test-api`, module `context_api::testing` (repository convention for test helpers, cf. `context-trace`'s `test-api`), as a dev-dependency feature | binary path, store, timeouts |
| D12 | The tenant kind in the tenant name (`mcp-http:` prefix added by `mcp.rs` 305/390 and again by `holder_text`) | `context-http/src/mcp.rs` (2 places) | one `tenant_name(grant, client)` in `mcp.rs`; the prefix question itself is M3 | – |

Candidates checked and **not** shared:
- `Command` construction from tool parameters (CLI `args`, MCP `params`,
  HTTP query parsing): each needs its own derive (clap, schemars, query
  strings) and validation messages; a shared struct would need three
  feature-gated derives. Deferred; revisit if a fourth transport appears.
- `run_daemon` in CLI/HTTP: the CLI one only builds arguments and calls
  `context_http::run_daemon`; no copy.
- `open_channel`/`take_notes` names: same name, different layers
  (host, connection, MCP client); no copied logic.

## 5. Target structure

Folder names are proposals; the implementing agent may adjust a name if a
better one follows from the code, and records it in §8. Line counts are
estimates after moving inline tests out.

### 5.1 `context-api/src`

```
lib.rs                 re-exports keep old paths (host, client, connect, control, daemon, progress)
util/      mod.rs sync.rs time.rs unix.rs                       (D2–D4, D9)
daemon/                the daemon side and the ways to reach it
  mod.rs
  control/ mod.rs tenant.rs lease.rs token.rs status.rs tests.rs  (control.rs)
  paths/   mod.rs identity.rs tests.rs                           (daemon.rs: DaemonPaths, BinaryIdentity, private dirs)
  host/    mod.rs (Host, HostConfig, re-exports) clock.rs state.rs cost.rs
           tenants.rs lifecycle.rs wait.rs admission.rs execute.rs leases.rs
           status.rs backend.rs tests/{mod.rs, tenants.rs, queue.rs, leases.rs, lifecycle.rs}
  connect/ mod.rs (modes, options, Connection, connect) in_process.rs
           reach/{mod.rs probe.rs start.rs report.rs} tests.rs
  client/  mod.rs (RemoteBackend) transport.rs auth.rs reply.rs requests.rs
           events.rs unix.rs backend.rs tests.rs
session/   mod.rs slots.rs run.rs lifecycle.rs backend.rs tests/…
progress/  mod.rs tracker.rs text.rs (D1) tests.rs
event.rs error.rs command.rs ops/ store/ types/
logs/      mod.rs (logs.rs) cleanup.rs jq.rs log_parser.rs tracing_capture.rs tests/…
render/    ascii_graph.rs (optional; only if it reads better)
```

`store/mod.rs` (700 lines of code) and `types/mod.rs`, `command.rs`,
`log_parser.rs`, `ops/render.rs` are split by their natural parts only as
far as R1 requires.

### 5.2 `context-http/src`

```
lib.rs main.rs args.rs tokens.rs admin.rs attach.rs
state/   mod.rs (AppState, build, accessors) access.rs (Scope, permissions)
         execute.rs control.rs (run_control dispatch) tenants.rs settings.rs
         listeners.rs lifecycle.rs (exits, shutdown, drain, autosave)
routes/  mod.rs (routers) auth.rs (bearer, credential, origin guard)
         reply.rs control.rs graph.rs params.rs
daemon/  mod.rs config.rs (DaemonConfig, DaemonArgs) bind.rs (log, socket, peer check) run.rs
mcp/     mod.rs sessions.rs backend.rs names.rs (D12)
ws/      mod.rs channel.rs
```

Tests: `tests/lock_and_discovery.rs` → `tests/lock_and_discovery/{main.rs,
locks.rs, discovery.rs, private_store.rs, start.rs, status.rs}`;
`tests/mcp_http.rs` → `tests/mcp_http/{main.rs, sessions.rs, auth.rs,
tenants.rs, limits.rs}`.

### 5.3 `context-mcp/src`

```
lib.rs main.rs params.rs budget.rs
server/  mod.rs (ContextServer, setup, run) tools.rs (#[tool_router]; exception if > 500)
         results.rs (result, errors, hints) files.rs (allow-fs reads)
         progress.rs (ProgressTarget, observe, forward_progress) controls.rs tests.rs
client/  mod.rs state.rs connect.rs
```

Tests: `tests/tools.rs` and `tests/daemon.rs` become directories by topic.

### 5.4 `context-cli/src`

```
main.rs (modules, main)  run/ mod.rs prepare.rs inputs.rs outputs.rs tests.rs
args/ output/ input.rs error.rs runtime.rs serve.rs mcp.rs tokens.rs
shell/    mod.rs (loop) commands.rs events.rs words.rs helper.rs tests.rs
progress/ mod.rs (display) line.rs tests.rs          (wait/holder text → D1)
daemon/   mod.rs (subcommands) status.rs (status lines) run.rs
backend/  mod.rs remote.rs
```

Tests: `tests/daemon.rs` and `tests/graph_commands.rs` become directories.

## 6. Steps and delegation

All steps run **one after the other in the main tree** (no worktrees: each
builds its own ~19 GB `target/`). Every step is one commit, ends with the
gate of §7, and is reviewed before the next starts. Moves use `git mv`
where a file keeps most of its content, so history follows.

| Step | Content | Files | Model |
|------|---------|-------|-------|
| S0 | Baseline: record the test counts of the gate (`test result:` lines per binary) and the file-size list in §8. | plan only | orchestrator |
| S1 | 4c75ecb, badf132 | D1–D10, D12 shared: `context_api::util::{sync::lock, time::{approx, unix_ms}, unix::current_uid}`, `progress::text::{wait_text, holder_text}`, `VertexRef::parse` (`#123`) and `VertexRef::parse_digits` (HTTP paths: digits only; the copies differed), `ErrorResponse::new`/`with_hint`, `Response::error`, `context_http::shutdown_signal`, `tenant_name` in `mcp.rs`. D2: exact durations (`~4m 01s` instead of `~4m`; fractions of a second truncated). D7: the CLI writes through `store::file::write_atomic` (temp name `.x.tmp.PID`, directory synced). Review: no bugs; the remaining inline `unix_ms` (store, connect) and lock patterns (connect, `ws.rs`) now use the shared ones. Gate: 410 passed, 1 ignored (+5 helper tests, one MCP test dropped as a duplicate of the shared one). |
| S2 | efd7b3d | D11: `context_api::testing` (feature `test-api` = `client` + optional `tempfile`; unix only): private temp dirs/stores (`private_tempdir`, `private_store`, `make_private`, `mkdir_private`, `chmod`, `mode`), `words`, daemon processes (`spawn_daemon`, `wait_answering`, `wait_exit`, `terminate`, `alive`, `ensure_binary`), `status` JSON helpers (`tenant`, `graph`, `holders`, `lease_count`, `tenants_of_kind`, `tenant_names`). Enabled only in the tools' `[dev-dependencies]`. Kept local: HTTP `corpus` (different text), suite-specific harnesses. The CLI test daemon starts as `daemon run --store S` (the auto-start's order). Review: no issues. Gate: 410 passed, 1 ignored; test names unchanged since S1. |
| S3 | d4f9c0d | `context-api/src/daemon/` with `host/` (mod, clock, cost, state, wait, tenants, guards, admission, execute, leases, lifecycle, status, backend, tests/{queue,leases,lifecycle,tenants}), `client/` (mod, transport, auth, reply, requests, events, watch, backend, unix, tests), `connect/` (mod, connection, lock, in_process, reach/{probe,start,report}, tests), `control/` (mod, tenant, lease, token, status, tests/{wire,compat}), `paths/` (mod, identity, tests). Largest file 417 lines. Old paths kept: `pub use self::daemon::{client, connect}` (feature `client`), `pub use self::daemon::{control, host}`, and `daemon/mod.rs` re-exports the old `daemon.rs` items. The inner `connect::daemon` module is now `connect::reach` (private). Only `pub(super)` widenings. Review: pure move, all paths resolve, all feature combinations build. Gate: 410 passed, 1 ignored; 51 test names changed by module path only. |
| S4 | cbf6ed0, 44c439c | `session/` (mod, config, exec, lifecycle, slots, run, read, backend, tests/{events,leases,locks}), `progress/` (mod, tracker, estimate, text, tests/{tracker,estimate}), `store/` (mod, graphs, lock, file, tests), `logs/` (mod, jq, tracing_capture, cleanup, log_parser/{mod,tests}, tests), `ops/render/{mod,tests}`. Old paths kept: `pub use self::logs::{jq, log_parser, tracing_capture}` (feature `logs`), re-exports in `session`/`store`. Only `pub(super)` widenings. Largest touched file: `logs/log_parser/mod.rs` 468. Review: pure move, all old paths and feature builds fine. Gate: 410 passed, 1 ignored; names changed by module path only. |
| S5 | 9e64eef, c2c813d | context-http `src/`: `state/` (mod, access, execute, control, tenants, settings, listeners, lifecycle), `routes/` (mod, auth, reply, control, params, graph), `daemon/` (mod, config, bind, run), `mcp/` (mod, sessions, backend, names), `ws/` (mod, channel, connection); `lib.rs` unchanged, re-exports in the module roots. Tests: `lock_and_discovery/` (main + harness, tcp, locks, private_store, shutdown, tenants, security, server, tokens, listeners, controls) and `mcp_http/` (main + harness, raw, tools, auth, sessions, limits, tenants), still one binary each. Largest file 355 lines. Only `pub(super)` (src) / `pub(crate)` (test helpers) widenings. Review: pure move, security code byte-for-byte, context-cli unchanged. Gate: 410 passed, 1 ignored; 57 names gained a topic prefix. |
| S6 | 0246814, 22e034f; guard 2d929ed, review fix cac0f77 | context-mcp `src/server/` (mod, tools, results, files, controls, progress, tests) and `src/client/` (mod, state, connect, daemon, errors, tests); `#[tool_router(vis = "pub(super)")]` (called from `server/mod.rs`). Tests: `tools/` (main + harness, lifecycle, read_search, budget, progress, files), `daemon/` (main + harness, start, shared, progress, stdio_end), still two binaries. The first agent was lost after the src split; its result was checked by content (one lost doc comment restored). The CLI guard against front ends constructing backends now also skips `tests.rs`/`tests/` declared as `#[cfg(test)] mod tests;` by every parent (needed once inline tests move to files; review tightened the rule for crates with both `lib.rs` and `main.rs`). Review: moves clean. Gate: 411 passed, 1 ignored (+1 guard test); 26 names gained a topic prefix. |
| S7 | 8396748, f6e076f, 7302d41 | context-cli: `main.rs` (71) only declares modules and `main`; `run/` (mod, prepare, inputs, outputs, tests), `shell/` (mod, commands, events, words, helper, tests), `progress/` (mod, line, tests), `daemon/` (mod, status, run), `backend/` (mod, remote, tests under `cfg(all(test, feature = "server"))` as before). Tests: `daemon/` (main + connect, compat, feedback, environment), `graph_commands/` (main + reading, vertices, graphs, errors), still nine binaries. Only `pub(super)`/`pub(crate)` widenings (binary crate). Review: pure move; `--list` identical (80 tests with default features, 50 without). Gate: 411 passed, 1 ignored; 41 names changed by module path. |
| S1 | Shared helpers D1–D10 and D12: add `util/`, `progress/text.rs`, `VertexRef::from_str`, `ErrorResponse` constructor, `context_http::shutdown_signal`; switch every copy to them and delete the copies. Each helper gets unit tests once (moved from the best existing copy). | `context-api` (new modules, `error.rs`, `types`, users of the copies), the four crates' copies | Sonnet 5.5 |
| S2 | Test fixtures D11: `context-api` feature `test-api`, `context_api::testing`; the tool test suites use it. | `context-api/Cargo.toml`, `context-api/src/testing/`, tool `Cargo.toml` dev-dependencies, tool tests | Sonnet 5.5 |
| S3 | `context-api` daemon side: `daemon/{host,connect,client,control,paths}` per §5.1, with re-exports. `host` is the hardest split (one `Inner` with shared private state). | `context-api/src/{host,client,connect,control,daemon}.rs` → `daemon/`, `lib.rs` | Opus 5.5 |
| S4 | `context-api` rest: `session/`, `progress/`, `logs/` grouping, and whatever else is over 500 lines (`store/mod.rs`, `types/mod.rs`, `command.rs`, `log_parser.rs`, `ops/render.rs`). | `context-api/src` except `daemon/` | Sonnet 5.5 |
| S5 | `context-http` per §5.2, including its integration tests. | `tools/http/context-http/**` | Sonnet 5.5 |
| S6 | `context-mcp` per §5.3, including its tests. | `tools/mcp/context-mcp/**` | Sonnet 5.5 |
| S7 | `context-cli` per §5.4, including its tests. | `tools/cli/context-cli/**` | Sonnet 5.5 |
| S8 | Docs and references: READMEs and architecture notes that name moved files; the file paths in the follow-up plan's §2.2 and §5.1 (M1–M3) are updated to the new locations; this plan's §8 filled in, status done, INDEX. Older, finished plans are not rewritten. | READMEs, `20261204_PLAN_DAEMON_FOLLOWUPS.md`, this plan, `INDEX.md` | Haiku 5.5 |

Why this order: S1/S2 first, because they delete code from the files the
later steps move (less to move, and the shared helpers already sit in
their final folders). S3 before S4–S7 because the tools import
`context-api` paths; with re-exports they would compile either way, but
reviewing the API crate's layout first lets S5–S7 import from the final
paths. S5–S7 are independent of each other (disjoint crates) but run
sequentially for disk space.

**Prompt rules for every agent** (in addition to the repository rules):
- Move code; do not rewrite it. Allowed edits: `mod`/`use` lines,
  visibility (`pub(super)`, `pub(crate)`, `pub(in …)`, never wider than
  needed), doc comments that name a file, and the deduplication of the
  step. No renames of public items, no logic changes, no new features.
- Keep doc comments and `#[cfg]`/`#[allow]` attributes with their items.
- Keep the style by hand; never run `cargo fmt`.
- Stage only the step's paths; commit with the Copilot co-author trailer.
- Run the gate of §7; report the size list of the step's crate.
- Shared test helpers live behind the `test-api` feature of `context-api`
  (Q3); no new crate.

**Reviews:** after each step a `code-review` agent checks the diff with
`git diff --color-moved=zebra --color-moved-ws=allow-indentation-change`
(moved lines are dimmed, so only real edits remain to read) for: logic
changes, widened visibility, lost attributes or docs, changed public
paths, and duplicates left behind. S1 and S2 also get a check that every
removed copy behaved like the shared one (D2's rounding is the known
difference, now towards exact seconds). No security review is needed unless a step touches
authentication or file-permission code beyond moving it (S3 `paths/`,
S5 `routes/auth.rs`: reviewer confirms the code is moved unchanged).

## 7. Verification

Per step:
1. **Same behaviour:** `cargo test -p context-api -p context-cli -p
   context-mcp -p context-http` passes with the **same number of tests per
   suite** as the S0 baseline (plus the new helper tests of S1/S2; moved
   tests keep their names).
2. **Downstream builds:** `cargo build --all-targets` (never
   `--workspace`).
3. **Public API unchanged:** `cargo test -p context-api --features ts-gen
   --lib export_bindings` gives no diff in
   `packages/context-types/src/generated/`; the three tools compile against
   the old paths (no other crate depends on `context-api`).
4. **Sizes:** no `.rs` file in the four crates over 500 lines except the
   exceptions listed in §8. This is a one-off check per step, not a
   permanent test or CI step (Q4):
   `find context-api/src context-api/tests tools/{cli/context-cli,http/context-http,mcp/context-mcp}/{src,tests} -name '*.rs' | xargs wc -l | awk '$1>500 && $2!="total"'`
5. **No copies left (S1/S2):** `grep -rnE "fn (lock|current_uid|wait_text|holder_text|vertex_ref|parse_duration|shutdown_signal|write_atomic|unix_ms)\b"`
   over the four crates finds only the shared definitions.
6. **Test binaries:** the number of integration-test binaries per crate
   does not grow (`ls <crate>/tests`), so the build size of F7 holds.

After S8: the live check of the follow-up plan (M1–M3 reproductions) still
reproduces the same three findings, which shows the refactoring changed
nothing visible; then the M tasks start.

## 8. Results

| Step | Commit | Result |
|------|--------|--------|
| S0 | (this commit) | Gate green at 268faa5: 406 tests pass, 1 ignored, in 30 suites (context-api 173 lib + 35 acceptance + 2 start_retry; context-cli 25 + 56 integration; context-http 1 + 80 integration; context-mcp 8 + 26 integration). 28 `.rs` files over 500 lines (§3.1 plus the six integration tests). |
| S8 | 8569afe | Docs only, no code. Updated to the new layout: the follow-up plan's §2 (G1–G14), §2.2, §5 task files and §5.1 (M1–M3) and the §5.1 note; removed items (`build_id`, `deprecated_query_token`, `check_socket_dir`, `report_build_id`) point to their former folder and are marked removed. `context-mcp` and `context-cli` READMEs: `tests/tools.rs`, `tests/daemon.rs` → folders. 20261126 plan (README, 02_CLI, 04_CLIENT_SHELL, 05_MCP): `server.rs`, `output.rs`, `backend.rs`, `progress.rs`, `session.rs`, `tests/daemon.rs` → new paths. `context-api` and `context-http` READMEs name no moved file. Every repo-rooted path in the edited docs resolves. This plan: §8 and status; INDEX row. |

Exceptions to R1:

None: no `.rs` file in the four crates is over 500 lines. Ten files are between 400 and 500 lines (largest `context-api/src/ops/read.rs`, 496).

## 9. Decisions (2026-12-07)

- **Q1 Limit:** the 500-line limit is the exact file length, inline tests
  included.
- **Q2 Paths:** the old public paths stay valid through `pub use`
  re-exports.
- **Q3 Test fixtures (D11):** shared test helpers live behind the
  `test-api` feature of `context-api` (`context_api::testing`), used as a
  dev-dependency feature by the tools.
- **Q4 Enforcement:** no permanent size test or CI step; the check of §7.4
  is run once per step.
- **Q5 Durations:** exact numbers, no rounding to 5 s. The shared `approx`
  shows exact seconds below an hour (`~2m 03s`) and hours with minutes
  above; CLI and error texts change accordingly, MCP texts keep their
  format.
