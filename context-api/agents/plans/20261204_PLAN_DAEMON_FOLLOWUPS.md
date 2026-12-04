# Plan: store daemon follow-ups

**Date:** 2026-12-04 · **Status:** 📝 draft; decisions in §3 are open ·
**Builds on:** [20261201_PLAN_CONTEXT_DAEMON](20261201_PLAN_CONTEXT_DAEMON.md)
(done; its manual check §9 is pending) ·
**Scope:** transports only: `context-api` (control, error, host tenant
registry, connect), `tools/http/context-http`, `tools/cli/context-cli`,
`tools/mcp/context-mcp`, `packages/context-types` (generated bindings),
docs; F8 also covers the workspace build configuration.

Out of scope:

- changes to the data model or to the graph algorithms
  (`context-{trace,search,insert,read}`);
- statistical features and any expensive computation in the transport layer;
- Windows named pipes for the daemon modes (a separate plan);
- a new `PROTOCOL_VERSION`: every protocol change here is additive and
  version 1 stays (daemon plan §5.1).

## 1. Goal

Close the gaps the daemon plan left open:

1. Tenants end when their client ends, not when they idle out.
2. `/v1/mcp` cannot be flooded with sessions, and its tenants carry the
   client's name.
3. Daemon events (`graph_changed`, `saved`, `graph_busy`) reach MCP clients
   over stdio and over `/v1/mcp`, in the form §3 decides.
4. Deprecated and dead surface is removed: the `?token=` WebSocket
   parameter, `ApiError::Locked`'s `holder`, outdated README examples.
5. Tests prove that the daemon releases a graph's file lock before it
   answers, so the retries in the context-http tests cannot hide a late
   release.
6. Workspace builds stop filling the disk with stale build directories.
7. Findings of the daemon plan's manual check (§9 there) are fixed here.

## 2. Current state (evidence)

| # | Gap | Where |
|---|-----|-------|
| G1 | After an MCP server's stdio ends (or a CLI shell exits), `shutdown()` releases its leases, but the tenant stays listed in `status` until `lease-idle`. There is no control to end the own tenant. | `context-mcp/src/client.rs` (`shutdown`), `context-api/src/control.rs` (`Control`), `Host::end_tenant` exists (`context-api/src/host.rs`) |
| G2 | No limit on tenants per token: every `hello` and every `/v1/mcp` `initialize` registers one; sessions without `initialize` live 60 s (rmcp init timeout). | `context-http/src/state.rs` (`AppState::register`), `context-http/src/mcp.rs` |
| G3 | `/v1/mcp` tenants are named `mcp-http:<token name>` with pid 0, because `clientInfo` is unknown at registration and `Host` cannot rename a tenant. Waits and `status` cannot tell two sessions of one token apart. | `context-http/src/mcp.rs`, `context-api/src/host.rs` |
| G4 | Host events are not forwarded as MCP messages: the stdio client's event channel only logs them at debug level, and the `/v1/mcp` `GET` stream carries only priming and keep-alive events. Progress and waits of a call do arrive (as `notifications/progress`). | `context-mcp/src/client.rs` (`open_channel`), `context-http/src/mcp.rs`, `context-api/src/event.rs` |
| G5 | `/v1/ws` still accepts the deprecated `?token=` query parameter (with a warning). No release has been tagged (all crates are at 0.1.0), so "removed in the next release" has no date. | `context-http/src/routes.rs` (`deprecated_query_token`) |
| G6 | `ApiError::Locked { holder: Option<String> }` (a server URL) is never written since server discovery was removed. | `context-api/src/error.rs` |
| G7 | The root `README.md` shows `--view occurrences` (removed) and describes `serve` as a separate server that later commands use (it is the daemon). | `README.md` |
| G8 | Two context-http tests retry on `locked` for up to 60 s, because a child spawned by a parallel test holds a copy of a lock fd between fork and exec. The retries would also hide a production bug where `delete` or `new overwrite` answers before the daemon dropped its own fd. A comment in `daemon.rs` claims that awaiting the aborted tasks drops their `Host`, but a running `spawn_blocking` closure keeps it until it returns. | `context-http/tests/lock_and_discovery.rs`, `context-http/src/daemon.rs` |
| G9 | `target/debug/build/<crate>/<hash>/` keeps one directory per build of each tool test binary (about 160 for `context-http`); the tool crates reached 27 GB. Only `cargo clean -p context-http -p context-cli -p context-mcp -p context-api` frees it. | nightly cargo build-dir layout |

## 3. Open decisions (answer before delegation)

**Q1. Form of daemon events in MCP (F5).** MCP has no generic event
message. Options:

- (a) `notifications/message` (MCP logging): one message per event, level
  `info`, logger `context`, `data` the event's JSON. Standard and cheap;
  clients show it in their output log, but the model usually does not see it.
- (b) Graphs as MCP resources (`context://graph/<name>`): `resources/list`
  lists store graphs, `resources/subscribe` per graph, and
  `notifications/resources/updated` on `graph_changed`/`saved`. Needs a
  `resources/read` result (a status summary of the graph); larger change.
- (c) Notes on the next tool result: the tenant remembers the last
  `generation` it saw per graph, and the next call on that graph adds
  `note: graph g changed since your last call (generation 41 → 44)`. The
  model sees it; nothing is pushed between calls.
- (d) Keep not forwarding.

Recommendation: **(a) + (c)**. (c) is what an agent needs to know that its
earlier result is stale; (a) gives clients and humans the live stream.

**Q2. When to remove `?token=` (F6).** No release exists yet.
Recommendation: **remove it now**; there are no deployed clients that
depend on it, and the browser path (`Sec-WebSocket-Protocol`) exists.
Alternative: tag a first release (`v0.1.0`) after the daemon plan's manual
check and remove it in the release after that.

**Q3. Tenant limit (F3).** Recommendation: **64 live tenants per token**,
set with `--max-tenants-per-token N` on `serve`/`daemon run` and with
`configure`. Over the limit, `hello` and `initialize` fail with HTTP 429,
kind `too_many_tenants`, and hints: end idle sessions (`DELETE /v1/mcp`)
or raise the limit. The socket (admin scope) is not limited. Sessions that
never send `initialize` count toward the limit until rmcp's init timeout.

**Q4. Tenant names from `clientInfo` (F4).** Recommendation: **do it**:
`Host::rename_tenant` (registry only), called once when `initialize` has
been parsed; the name becomes `mcp-http:<token name>:<clientInfo.name>`,
limited to printable ASCII and 64 characters. Alternative: drop F4 and
keep `mcp-http:<token name>`.

## 4. Design notes

### 4.1 Ending the own tenant (F2)

- New control `Control::End {}` (empty struct variant, like `Status {}`):
  the daemon calls `Host::end_tenant` for the caller's tenant and answers
  `ControlReply::Ended`. An anonymous caller gets `bad_request`.
- `Connection::close()` sends it for registered `LongLived` connections on
  a daemon or server, after the releases. Errors are ignored and logged at
  debug level, so an older daemon that rejects the unknown variant changes
  nothing.
- Callers: `context-mcp`'s `DaemonClient::shutdown`, the CLI shell's exit,
  `context-cli mcp`. One-shot CLI commands keep their implicit leases and
  send nothing.
- Additive per the compatibility rule (requests strict, replies tolerant);
  `PROTOCOL_VERSION` stays 1.

### 4.2 Tenant limit (F3)

- Counted in `AppState::register` per token grant, under the host's tenant
  lock, so concurrent `hello`/`initialize` cannot overshoot.
- The limit lives in the daemon's runtime settings next to `lease-idle`
  (`SessionConfig` or the daemon config, whichever holds the other
  listener settings) and appears in `status` for admin scope.
- A revoked token's tenants end as now and free their slots.

### 4.3 Event forwarding (F5, after Q1)

- One mapping function `context-mcp` exports (event → MCP notification
  and/or pending note), used by the stdio client's channel handler and by
  `context-http`'s `/v1/mcp` sessions, so both transports behave the same.
- Only events the tenant already receives are forwarded (its own requests'
  events and those of graphs it leases); `read_progress` and waits stay on
  the call's `notifications/progress`.
- `Lagged` becomes one note/message "events were dropped".
- With (c): per-tenant `last generation seen` per graph, kept in the MCP
  layer (the client or the `/v1/mcp` session), never in `Host`.

## 5. Tasks

Each task lists the files it may change. Tasks in the same wave have
disjoint files and may run in parallel.

| Task | Wave | Gap | Change | Files | Model |
|------|------|-----|--------|-------|-------|
| F1 | 1 | G6, G7, G8 (comment) | Remove `ApiError::Locked`'s `holder` and its message suffix; regenerate the TypeScript bindings if `ts-gen` covers it. Fix the root README (no `--view occurrences`; `serve` is the daemon). Correct the comment in `daemon.rs`. | `context-api/src/error.rs` and its callers, `packages/context-types`, `README.md`, `context-http/src/daemon.rs` (comment only) | Haiku 5.5 |
| F2 | 1 | G1 | `Control::End {}` and `ControlReply::Ended` (§4.1); daemon handler; `Connection::close()` sends it; MCP, shell and `context-cli mcp` exits use it. | `context-api/src/{control,connect,client}.rs`, `context-http/src/state.rs` (control dispatch only), `context-mcp/src/client.rs`, `context-cli/src/{shell,mcp}.rs`, tests | Sonnet 5.5 |
| F6 | 1 | G5 | After Q2 = now: remove `deprecated_query_token` and its warning; a `?token=` request is treated as having no token (401). Update the docs that mention the deprecation and the daemon plan's §11. | `context-http/src/routes.rs` (WebSocket auth only), `context-http/tests/*` (the `?token=` tests), the READMEs and `05_MCP.md` lines about it | Haiku 5.5 |
| F7 | 1 | G8 | A test without child processes (its own test binary, so no parallel test spawns children) that checks, for `delete`, `new` with `overwrite` and `close`, that an exclusive `flock` on the graph file succeeds immediately after the daemon answered. | `context-http/tests/lock_release.rs` (new) | Sonnet 5.5 |
| F8 | 1 | G9 | Find why each build of the tool test binaries gets a new `build/<crate>/<hash>` directory (changing fingerprint inputs, `RUSTFLAGS`/env differences between runs, or the nightly build-dir layout). Fix the cause in the workspace configuration if possible; else add a documented cleanup command. | `Cargo.toml`, `.cargo/config.toml`, `README.md` (build section) | Sonnet 5.5 |
| F3 | 2 | G2 | Tenant limit per token (§4.2, after Q3). | `context-http/src/{state,mcp,daemon,admin}.rs`, `context-cli/src/args/mod.rs` (`daemon run`/`serve` flag), `context-api/src/control.rs` (`Configure` field, `ErrorKind`), tests | Sonnet 5.5 |
| F4 | 3 | G3 | After Q4: `Host::rename_tenant`; `/v1/mcp` renames on `initialize`. | `context-api/src/host.rs` (registry only), `context-http/src/mcp.rs`, tests | Sonnet 5.5 |
| F5 | 4 | G4 | Event forwarding (§4.3, after Q1). | `context-mcp/src/{client,server}.rs` (+ a new `events.rs`), `context-http/src/mcp.rs`, tests | Opus 5.5 |
| M | after F5 | — | Fix the findings of the daemon plan's manual check (§9 there); one task per finding, appended here. | as found | by finding |
| DOC | last | all | READMEs, `04_CLIENT_SHELL.md`, `05_MCP.md`: tenant end, the limit, tenant names, MCP events, `?token=` removal, build cleanup. Mark this plan done and update INDEX. | docs only | Haiku 5.5 |

Waves exist because F3 and F4 both change `context-http/src/mcp.rs`, and F5
changes `mcp.rs` and `context-mcp/src/client.rs` (also changed by F2).

## 6. Verification

Gate for every task: `cargo test -p context-api -p context-cli -p context-mcp
-p context-http` and `cargo build --all-targets` (never `--workspace`; free
disk with `cargo clean -p context-http -p context-cli -p context-mcp -p
context-api`, never a full clean).

| Task | Checks (each a test unless marked) |
|------|------------------------------------|
| F1 | `ApiError::Locked` has no `holder`; the bindings build; the root README's commands run (run each listed command against a temp store). |
| F2 | After an MCP server's stdio ends, `status` no longer lists its tenant (without waiting for `lease-idle`); the same for a shell exit; a one-shot CLI command still leaves no tenant; `End` from an anonymous caller is `bad_request`; a client whose `End` is rejected (simulated old daemon) exits cleanly. |
| F3 | The 65th `hello` with one token is 429 `too_many_tenants` with hints; the same for `initialize` on `/v1/mcp`; ending one tenant frees a slot; another token is unaffected; the socket is unlimited; concurrent registrations (e.g. 100 threads) never exceed the limit; `configure` changes it; `status` shows it for admin scope. |
| F4 | `status` shows `mcp-http:<token>:<clientInfo.name>` after `initialize`; names with control characters or over 64 characters are cleaned; a wait reports the renamed holder. |
| F5 | Per Q1: a `graph_changed` caused by tenant A reaches tenant B (stdio and `/v1/mcp`) in the chosen form; (c): B's next call on that graph carries the note once, with the generations; no event of a graph B does not lease reaches B; `Lagged` gives one message. |
| F6 | `/v1/ws?token=<valid>` without a header is 401; header and subprotocol auth still work; no doc mentions `?token=`. |
| F7 | The test fails when the daemon answers before dropping its fd (check by temporarily moving the drop after the answer), and passes 50 times in a row. |
| F8 | Two consecutive `cargo test -p context-http` runs with a one-line source change in between leave one build directory per test binary (or the documented cleanup removes the old ones); measured `du -sh target` before and after. |

Manual (for a human, after the agents): repeat steps 8, 9 and 14 of the
daemon plan's §9 and check that a closed chat's tenant disappears from
`context-cli daemon status` at once; with Q1 (a), check that VS Code's MCP
output log shows `graph_changed` from another chat.

## 7. Delegation

- One background agent per task, on the model in §5; F5 gets a
  `rubber-duck` review of its design before implementation.
- After each task: a code review; after F3 and F6 also a security review
  (auth and limits). Every finding is fixed with a regression test that
  fails without the fix.
- Agents stage only their own files and commit per task with the Copilot
  co-author trailer; nothing is pushed.

## 8. Results

(empty)
