# Plan: store daemon follow-ups

**Date:** 2026-12-04 · **Status:** 📋 ready for delegation ·
**Builds on:** [20261201_PLAN_CONTEXT_DAEMON](20261201_PLAN_CONTEXT_DAEMON.md)
(done; its manual check §9 is pending) ·
**Scope:** transports only: `context-api` (control, error, host tenant
registry, connect), `tools/http/context-http`, `tools/cli/context-cli`,
`tools/mcp/context-mcp`, `packages/context-types` (generated bindings),
docs; F7 also covers the workspace build configuration.

Out of scope:

- changes to the data model or to the graph algorithms
  (`context-{trace,search,insert,read}`);
- statistical features and any expensive computation in the transport layer;
- Windows named pipes for the daemon modes (a separate plan);
- forwarding daemon events (`graph_changed`, `saved`, `graph_busy`) to MCP
  clients: the model only sees tool results, and every call is answered from
  the daemon's current graph, so nothing goes stale. The stdio client's event
  channel and the `/v1/mcp` `GET` stream exist only to keep a tenant and its
  pinned leases alive; progress and waits of a call stay
  `notifications/progress`;
- a new `PROTOCOL_VERSION`: every protocol change here is additive and
  version 1 stays (daemon plan §5.1).

## 1. Goal

Close the gaps the daemon plan left open:

1. Tenants end when their client ends, not when they idle out.
2. `/v1/mcp` cannot be flooded with sessions, and its tenants carry the
   client's name.
3. Deprecated and dead surface is removed: the `?token=` WebSocket
   parameter, `ApiError::Locked`'s `holder`, outdated README examples.
4. Tests prove that the daemon releases a graph's file lock before it
   answers, so the retries in the context-http tests cannot hide a late
   release.
5. Workspace builds stop filling the disk with stale build directories.
6. The problems found by the live test of 2026-12-04 (G9–G14) are fixed: a
   store in a world-writable workspace works with the daemon, and notes,
   estimates and messages are accurate.
7. Findings of the daemon plan's manual check (§9 there) are fixed here.

## 2. Current state (evidence)

| # | Gap | Where |
|---|-----|-------|
| G1 | After an MCP server's stdio ends (or a CLI shell exits), `shutdown()` releases its leases, but the tenant stays listed in `status` until `lease-idle`. There is no control to end the own tenant. | `context-mcp/src/client.rs` (`shutdown`), `context-api/src/control.rs` (`Control`), `Host::end_tenant` exists (`context-api/src/host.rs`) |
| G2 | No limit on tenants per token: every `hello` and every `/v1/mcp` `initialize` registers one; sessions without `initialize` live 60 s (rmcp init timeout). | `context-http/src/state.rs` (`AppState::register`), `context-http/src/mcp.rs` |
| G3 | `/v1/mcp` tenants are named `mcp-http:<token name>` with pid 0, because `clientInfo` is unknown at registration and `Host` cannot rename a tenant. Waits and `status` cannot tell two sessions of one token apart. | `context-http/src/mcp.rs`, `context-api/src/host.rs` |
| G4 | `/v1/ws` still accepts the deprecated `?token=` query parameter (with a warning). No release has been tagged (all crates are at 0.1.0), so "removed in the next release" has no date. | `context-http/src/routes.rs` (`deprecated_query_token`) |
| G5 | `ApiError::Locked { holder: Option<String> }` (a server URL) is never written since server discovery was removed. | `context-api/src/error.rs` |
| G6 | The root `README.md` shows `--view occurrences` (removed) and describes `serve` as a separate server that later commands use (it is the daemon). | `README.md` |
| G7 | Two context-http tests retry on `locked` for up to 60 s, because a child spawned by a parallel test holds a copy of a lock fd between fork and exec. The retries would also hide a production bug where `delete` or `new overwrite` answers before the daemon dropped its own fd. A comment in `daemon.rs` claims that awaiting the aborted tasks drops their `Host`, but a running `spawn_blocking` closure keeps it until it returns. | `context-http/tests/lock_and_discovery.rs`, `context-http/src/daemon.rs` |
| G8 | `target/debug/build/<crate>/<hash>/` keeps one directory per build of each tool test binary (about 160 for `context-http`); the tool crates reached 27 GB. Only `cargo clean -p context-http -p context-cli -p context-mcp -p context-api` frees it. | nightly cargo build-dir layout |
| G9 | A store directory created in process (`--daemon off`, `create_dir_all` in `context-api/src/store/mod.rs`) inherits the parent's mode or default ACL; under `/workspaces` in a codespace it is `777`. The daemon then refuses it (`check_socket_dir`), so every `--daemon start` client fails until the user runs `chmod go-w`. Only the daemon start path creates the store with `0700` (`connect.rs`, `DirBuilder` in `start`). | `context-api/src/store/mod.rs`, `context-api/src/connect.rs`, `context-api/src/daemon.rs` (`socket_path_in`), `context-http/src/daemon.rs` (`check_socket_dir`) |
| G10 | Every connection to the daemon reports "the daemon runs version 0.1.0 (build A); this client is version 0.1.0 (build B)", even when all binaries come from one commit: `build_id()` hashes the size and mtime of the *running* executable, and `context-mcp`, `context-cli` and `context-http` are different executables. The CLI prints it on every command, MCP once per connection. | `context-api/src/daemon.rs` (`build_id`), `context-api/src/connect.rs` (version note) |
| G11 | The wait estimate for an exclusive lease ignores its ttl: a lease with `ttl` 2 min is reported as "~5m left" (the exclusive idle time), while `status` already uses the earlier of the two. | `context-api/src/host.rs` (`lease_estimate`, ~line 645, vs. the `status` computation ~line 2643) |
| G12 | A failed daemon start is reported twice over: (a) `connect::start` spawns the host a second time even when the first exited with a configuration error (the retry is meant for the lock race only); (b) `context-http`'s `main` writes each fatal error both with `tracing::error!` and `eprintln!`, and both go to `.daemon.log`, so each line appears twice per attempt (4 lines in total); (c) the MCP error result carries the log tail in `hint` and again as `hints[0]` (`hint` is the compatibility copy of the first hint). | `context-api/src/connect.rs` (`start`, retry loop), `context-http/src/main.rs`, `context-mcp/src/server.rs` (error result) |
| G13 | `context_daemon stop` reports `"connected": true` next to `"running": false`: `is_connected()` only checks that a connection object exists, also when it is marked stale. | `context-mcp/src/client.rs` (`is_connected`, `report`) |
| G14 | Messages say more than is true: (a) after any reconnect the note says "pinned leases were lost", also when the client held none; (b) `busy` caused by a lease says "is in use by another command; retry when it finishes", although no command runs and the holder releases it by `release`/expiry. | `context-api/src/connect.rs` (`reconnect`), `context-api/src/client.rs` (re-hello note), `context-api/src/error.rs` (`Busy` message) |

### 2.1 Reproducing G9–G14

All steps use a scratch store and the installed binaries (`cargo install
--path tools/cli/context-cli`, `tools/http/context-http`,
`tools/mcp/context-mcp`). `mcp` drives `context-mcp` over stdio:

```sh
mcp() {  # usage: mcp STORE JSON-RPC-LINE...; prints one result line per call
  local store=$1; shift
  ( printf '%s\n' \
      '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"repro","version":"0"}}}' \
      '{"jsonrpc":"2.0","method":"notifications/initialized"}'
    for call in "$@"; do printf '%s\n' "$call"; sleep 1.5; done ) \
  | context-mcp --store "$store" 2>/dev/null | tail -n +2
}
call() { printf '{"jsonrpc":"2.0","id":%s,"method":"tools/call","params":{"name":"%s","arguments":%s}}' "$1" "$2" "$3"; }
```

**G9 (store mode).**

```sh
S=$(mktemp -d -p /workspaces/context-stack/target)   # a dir with a default ACL
context-cli --store $S/store --daemon off new g
stat -c %a $S/store                                  # 777 (expected after fix: 700)
context-cli --store $S/store --daemon start list     # error: … writable by other users (mode 777)
```

Outside a codespace, `chmod 777` on a fresh store shows the same refusal.

**G10 (build note).** With all three binaries installed from one commit:

```sh
S=$(mktemp -d); chmod 700 $S
context-cli --store $S --daemon start list           # note: the daemon … (build A); this client … (build B)
context-cli --store $S list                          # the note again, on every command
context-cli --store $S daemon stop
```

Expected after the fix: no note when the client and the daemon come from
the same build.

**G11 (ttl ignored in estimates).**

```sh
S=$(mktemp -d); chmod 700 $S; export CONTEXT_STORE=$S
context-cli --daemon start create g --text abc
context-cli lease g --exclusive --ttl 2m             # leased g: exclusive, for 2m
context-cli search g abc                             # held by: cli:context-cli (~5m left)  ← expected ≤ 2m
context-cli daemon stop --force
```

**G12 (double start, double log lines, duplicate hint).**

```sh
S=$(mktemp -d); chmod 777 $S
mcp $S "$(call 2 context_list_graphs '{}')" \
  | python3 -c "import sys,json; e=json.loads(json.loads(sys.stdin.readline())['result']['content'][0]['text'])['error']; print(e['hint']==e['hints'][0])"
                                                     # True: the log tail appears twice in the result
grep -c 'writable by other users' $S/.daemon.log     # 4 = 2 start attempts × (tracing + eprintln); expected 1
```

**G13 (`connected` after `stop`).**

```sh
S=$(mktemp -d); chmod 700 $S
mcp $S "$(call 2 context_list_graphs '{}')" "$(call 3 context_daemon '{"action":"stop"}')"
                                                     # 2nd line: "connected":true,…,"running":false
```

**G14 (messages).**

```sh
S=$(mktemp -d); chmod 700 $S; export CONTEXT_STORE=$S
context-cli --daemon start create g --text abc
context-cli lease g --exclusive --ttl 2m
context-cli search g abc                             # "is in use by another command; retry when it finishes"
context-cli daemon stop --force
# (a): in VS Code (or any long-lived client) call a graph tool, `kill -9` the
# daemon's pid from `context-cli daemon status`, call again: the note says
# "pinned leases were lost" although none were held.
```

## 3. Decisions

**Q1. `?token=` (F5): removed now.** No release exists, so no deployed
client depends on it; browsers authenticate through `Sec-WebSocket-Protocol`.

**Q2. Tenant limit (F3): 64 live tenants per token.** A token names a
client or person, not a connection, so one token has several tenants
(several VS Code windows, an MCP session next to a CLI client, a reconnect
while the old session idles out). The limit only bounds a leaked token or a
client that loops on `initialize`. It is set with `--max-tenants-per-token N`
on `serve`/`daemon run` and with `configure`. Over the limit, `hello` and
`initialize` fail with HTTP 429, kind `too_many_tenants`, and hints: end
idle sessions (`DELETE /v1/mcp`) or raise the limit. The socket (admin
scope) is not limited. Sessions that never send `initialize` count toward
the limit until rmcp's init timeout.

**Q3. Tenant names from `clientInfo` (F4): yes.** Names appear in `status`,
wait messages, `graph_busy` and `locked` errors and the daemon log; with
`clientInfo` they tell apart client apps that share a token (`mcp-http:laptop:Visual Studio Code`,
`mcp-http:laptop:Claude Desktop`). Instances of one app are told apart by
the tenant's public id. `Host::rename_tenant` (registry only) is called once
when `initialize` has been parsed; the name becomes
`mcp-http:<token name>:<clientInfo.name>`, limited to printable ASCII and
64 characters. The docs recommend one token per client.

**Q4. Store mode (F8, G9): private runtime socket.** Create store
directories with mode `0700` on every path (in process too), and when an
existing store is writable by others, place the socket in a private
runtime directory (`$XDG_RUNTIME_DIR/context-engine/`, or
`/tmp/context-engine-<uid>/` with mode `0700` and an owner check), the same
fallback `socket_path_in` already uses for long paths; lock and log files
stay in the store. The daemon still refuses a socket directory that others
can write to.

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

## 5. Tasks

Each task lists the files it may change. Tasks in the same wave have
disjoint files and may run in parallel.

| Task | Wave | Gap | Change | Files | Model |
|------|------|-----|--------|-------|-------|
| F1 | 1 | G5, G6, G7 (comment) | Remove `ApiError::Locked`'s `holder` and its message suffix; regenerate the TypeScript bindings if `ts-gen` covers it. Fix the root README (no `--view occurrences`; `serve` is the daemon). Correct the comment in `daemon.rs`. | `context-api/src/error.rs` and its callers, `packages/context-types`, `README.md`, `context-http/src/daemon.rs` (comment only) | Haiku 5.5 |
| F2 | 1 | G1 | `Control::End {}` and `ControlReply::Ended` (§4.1); daemon handler; `Connection::close()` sends it; MCP, shell and `context-cli mcp` exits use it. | `context-api/src/{control,connect,client}.rs`, `context-http/src/state.rs` (control dispatch only), `context-mcp/src/client.rs`, `context-cli/src/{shell,mcp}.rs`, tests | Sonnet 5.5 |
| F5 | 1 | G4 | Remove `deprecated_query_token` and its warning; a `?token=` request is treated as having no token (401). Update the docs that mention the deprecation and the daemon plan's §11. | `context-http/src/routes.rs` (WebSocket auth only), `context-http/tests/*` (the `?token=` tests), the READMEs and `05_MCP.md` lines about it | Haiku 5.5 |
| F6 | 1 | G7 | A test without child processes (its own test binary, so no parallel test spawns children) that checks, for `delete`, `new` with `overwrite` and `close`, that an exclusive `flock` on the graph file succeeds immediately after the daemon answered. | `context-http/tests/lock_release.rs` (new) | Sonnet 5.5 |
| F7 | 1 | G8 | Find why each build of the tool test binaries gets a new `build/<crate>/<hash>` directory (changing fingerprint inputs, `RUSTFLAGS`/env differences between runs, or the nightly build-dir layout). Fix the cause in the workspace configuration if possible; else add a documented cleanup command. | `Cargo.toml`, `.cargo/config.toml`, `README.md` (build section) | Sonnet 5.5 |
| F8 | 2 | G9–G14 | Fix the live-test problems (§2.1): G9 per Q4 (stores `0700`; socket in a private runtime directory when the store is writable by others); G10 compare the daemon's build with the build of the host binary the client would start (or with a build id embedded at compile time from the workspace commit and `Cargo.lock`), and print the note only when they differ; G11 use the earlier of the idle time and the ttl in `lease_estimate`; G12 retry the spawn only when the first child lost the lock race (exit code or message), write a fatal error once to the log, and leave `hint` out of MCP error results when `hints` is set; G13 report `connected` only for a live, non-stale connection; G14 say "pinned leases were lost" only when the client held pinned leases, and give `Busy` from a lease its own message ("held by a lease of …; it ends on release or expiry"). Each with a test that fails before the fix. | `context-api/src/{daemon,connect,host,error,client}.rs`, `context-api/src/store/mod.rs`, `context-http/src/{main,daemon}.rs`, `context-mcp/src/{client,server}.rs`, tests | Sonnet 5.5 |
| F3 | 3 | G2 | Tenant limit per token (§4.2, Q2). | `context-http/src/{state,mcp,daemon,admin}.rs`, `context-cli/src/args/mod.rs` (`daemon run`/`serve` flag), `context-api/src/control.rs` (`Configure` field, `ErrorKind`), tests | Sonnet 5.5 |
| F4 | 4 | G3 | `Host::rename_tenant`; `/v1/mcp` renames on `initialize`. | `context-api/src/host.rs` (registry only), `context-http/src/mcp.rs`, tests | Sonnet 5.5 |
| M | after F4 | — | Fix the findings of the daemon plan's manual check (§9 there); one task per finding, appended here. | as found | by finding |
| DOC | last | all | READMEs, `04_CLIENT_SHELL.md`, `05_MCP.md`: tenant end, the limit, tenant names, one token per client, `?token=` removal, build cleanup. Mark this plan done and update INDEX. | docs only | Haiku 5.5 |

Waves exist because tasks share files: F8 changes files of F1 (`error.rs`)
and F2 (`connect.rs`, `client.rs`, `context-mcp/src/client.rs`); F3 changes
`context-http/src/daemon.rs` (also F8); F3 and F4 both change
`context-http/src/mcp.rs`.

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
| F5 | `/v1/ws?token=<valid>` without a header is 401; header and subprotocol auth still work; no doc mentions `?token=`. |
| F6 | The test fails when the daemon answers before dropping its fd (check by temporarily moving the drop after the answer), and passes 50 times in a row. |
| F7 | Two consecutive `cargo test -p context-http` runs with a one-line source change in between leave one build directory per test binary (or the documented cleanup removes the old ones); measured `du -sh target` before and after. |
| F8 | Each reproduction of §2.1 shows the expected result, as an automated test: a store created in process has mode `0700`; a `--daemon start` client works on a store that others can write to, with its socket in the private runtime directory, and the daemon still refuses a runtime directory that others can write to or that another user owns; no build note for binaries of one build, a note for a different build; a 2 min exclusive lease reports ≤ 2 min; one start attempt and one log line for a configuration error, and no `hint` beside `hints` in MCP results; `connected: false` after `stop`; no "pinned leases were lost" without pinned leases; the lease `Busy` message names the lease. |

Manual (for a human, after the agents): repeat steps 8, 9 and 14 of the
daemon plan's §9 and check that a closed chat's tenant disappears from
`context-cli daemon status` at once.

## 7. Delegation

- One background agent per task, on the model in §5.
- After each task: a code review; after F3, F5 and F8 (socket placement) also a security review
  (auth and limits). Every finding is fixed with a regression test that
  fails without the fix.
- Agents stage only their own files and commit per task with the Copilot
  co-author trailer; nothing is pushed.

## 8. Results

(empty)
