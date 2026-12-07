# Plan: store daemon follow-ups

**Date:** 2026-12-04 · **Status:** ⛔ closed (2026-12-07): F1–F8 done; M1–M3 and DOC moved to [20261207_PLAN_DAEMON_REDESIGN](20261207_PLAN_DAEMON_REDESIGN/README.md) (M3 → A1, M1/M2 → the new progress model, DOC → C6) ·
**Builds on:** [20261201_PLAN_CONTEXT_DAEMON](20261201_PLAN_CONTEXT_DAEMON.md)
(done; manual check §9 run 2026-12-07, see its §10) ·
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
| G1 | After an MCP server's stdio ends (or a CLI shell exits), `shutdown()` releases its leases, but the tenant stays listed in `status` until `lease-idle`. There is no control to end the own tenant. | `context-mcp/src/client/mod.rs` (`shutdown`), `context-api/src/daemon/control/mod.rs` (`Control`), `Host::end_tenant` exists (`context-api/src/daemon/host/tenants.rs`) |
| G2 | No limit on tenants per token: every `hello` and every `/v1/mcp` `initialize` registers one; sessions without `initialize` live 60 s (rmcp init timeout). | `context-http/src/state/tenants.rs` (`AppState::register`), `context-http/src/mcp/` |
| G3 | `/v1/mcp` tenants are named `mcp-http:<token name>` with pid 0, because `clientInfo` is unknown at registration and `Host` cannot rename a tenant. Waits and `status` cannot tell two sessions of one token apart. | `context-http/src/mcp/`, `context-api/src/daemon/host/` |
| G4 | `/v1/ws` still accepts the deprecated `?token=` query parameter (with a warning). No release has been tagged (all crates are at 0.1.0), so "removed in the next release" has no date. | `context-http/src/routes/` (`deprecated_query_token`, removed) |
| G5 | `ApiError::Locked { holder: Option<String> }` (a server URL) is never written since server discovery was removed. | `context-api/src/error.rs` |
| G6 | The root `README.md` shows `--view occurrences` (removed) and describes `serve` as a separate server that later commands use (it is the daemon). | `README.md` |
| G7 | Two context-http tests retry on `locked` for up to 60 s, because a child spawned by a parallel test holds a copy of a lock fd between fork and exec. The retries would also hide a production bug where `delete` or `new overwrite` answers before the daemon dropped its own fd. A comment in `daemon/run.rs` claims that awaiting the aborted tasks drops their `Host`, but a running `spawn_blocking` closure keeps it until it returns. | `context-http/tests/lock_and_discovery/`, `context-http/src/daemon/run.rs` (comment) |
| G8 | `target/debug/build/<crate>/<hash>/` keeps one directory per build of each tool test binary (about 160 for `context-http`); the tool crates reached 27 GB. Only `cargo clean -p context-http -p context-cli -p context-mcp -p context-api` frees it. | nightly cargo build-dir layout |
| G9 | A store directory created in process (`--daemon off`, `create_dir_all`) inherits the parent's mode or default ACL; under `/workspaces` in a codespace it is `777`. The daemon then refuses it (`check_socket_dir`), so every `--daemon start` client fails until the user runs `chmod go-w`. Only the daemon start path creates the store with `0700` (`DirBuilder` in `create_store`). | `context-api/src/store/graphs.rs`, `context-api/src/daemon/connect/reach/start.rs`, `context-api/src/daemon/paths/mod.rs` (`socket_path_in`), `context-http/src/daemon/bind.rs` (`check_socket_dir`, no longer present) |
| G10 | Every connection to the daemon reports "the daemon runs version 0.1.0 (build A); this client is version 0.1.0 (build B)", even when all binaries come from one commit: `build_id()` hashes the size and mtime of the *running* executable, and `context-mcp`, `context-cli` and `context-http` are different executables. The CLI prints it on every command, MCP once per connection. | `context-api/src/daemon/{paths,connect,control,client}/` (`build_id`, removed; version note), `tools/http/context-http/src/{state,routes,daemon}/` |
| G11 | The wait estimate for an exclusive lease ignores its ttl: a lease with `ttl` 2 min is reported as "~5m left" (the exclusive idle time), while `status` already uses the earlier of the two. | `context-api/src/daemon/host/state.rs` (`lease_estimate`, ~line 307, vs. the `status` computation in `context-api/src/daemon/host/status.rs` ~line 47) |
| G12 | A failed daemon start is reported twice over: (a) `connect::start` spawns the host a second time even when the first exited with a configuration error (the retry is meant for the lock race only); (b) `context-http`'s `main` writes each fatal error both with `tracing::error!` and `eprintln!`, and both go to `.daemon.log`, so each line appears twice per attempt (4 lines in total); (c) the MCP error result carries the log tail in `hint` and again as `hints[0]` (`hint` is the compatibility copy of the first hint). | `context-api/src/daemon/connect/reach/start.rs` (`start`, retry loop), `context-http/src/main.rs`, `context-mcp/src/server/results.rs` (error result) |
| G13 | `context_daemon stop` reports `"connected": true` next to `"running": false`: `is_connected()` only checks that a connection object exists, also when it is marked stale. | `context-mcp/src/client/mod.rs` (`is_connected`), `context-mcp/src/client/daemon.rs` (`report`) |
| G14 | Messages say more than is true: (a) after any reconnect the note says "pinned leases were lost", also when the client held none; (b) `busy` caused by a lease says "is in use by another command; retry when it finishes", although no command runs and the holder releases it by `release`/expiry. | `context-api/src/daemon/connect/connection.rs` (`reconnect`), `context-api/src/daemon/client/requests.rs` (re-hello note), `context-api/src/error.rs` (`Busy` message) |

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

Expected after the fix: no note while the daemon's binary is unchanged.
After `cargo install --path tools/http/context-http` (with the daemon
still running), the next command notes that the daemon's binary was
replaced.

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

### 2.2 Causes and fixes of G9–G14

Line numbers are those of commit `f6df45c` and only guide the search.

**G9: store mode.**

- *Cause.* Two code paths create the store with different modes:
  - The daemon start path (`connect::start` in
    `context-api/src/daemon/connect/reach/start.rs` ~184, and `create_store`
    in `context-api/src/daemon/paths/mod.rs` ~56) uses `DirBuilder::mode(0o700)`.
  - The in-process path (`GraphStore::lock` in
    `context-api/src/store/graphs.rs` ~224) uses `fs::create_dir_all`,
    which asks for mode `0777`. The umask or the parent's default ACL
    decides the result; under `/workspaces` that is `777`.
  - `socket_path_in` (`context-api/src/daemon/paths/mod.rs` ~223) always puts the
    socket into the store when the path fits. `Daemon::bind` then refuses
    the store as the socket directory (`check_socket_dir`, no longer
    present).
- *Fix* (Q4):
  1. Move `create_store` into `context-api/src/daemon/paths/mod.rs` (unix:
     `DirBuilder` with `recursive(true)` and `mode(0o700)`; other
     platforms: `create_dir_all`). Use it in `Store::lock`, `connect::start`
     and context-http (`Daemon::bind`, `open_log`). With a default ACL, the
     mode argument masks the inherited entries, so new directories are
     `700`. Existing directories are not changed; their permissions are the
     user's.
  2. `socket_path_in` takes the runtime directory when the store is not
     private (owner ≠ uid, or `mode & 0o022 != 0`), as it already does for
     long paths. Without `$XDG_RUNTIME_DIR` it uses
     `/tmp/context-engine-<uid>/`, created with `0700`. `check_socket_dir`
     still refuses that directory when another user owns it or can write to
     it, with a hint to remove it.
  3. The client and the daemon compute the path with the same function.
     The client's probe (`context-api/src/daemon/connect/reach/probe.rs`,
     `probe`/`answer`) also tries the
     other candidate, so a `chmod` of the store while a daemon runs does
     not hide that daemon.
  4. Update the doc comment of `socket_path_in` ("a shared directory such
     as `/tmp` is never used" no longer holds).
- *Tests.*
  - `daemon/paths/tests.rs` unit tests: the path choice for a private store, a
    group-writable store and a long path.
  - The `/tmp` fallback refuses a directory owned by another uid or with
    mode `777`.
  - `store` test: a store created in process under a parent with mode `777`
    has mode `700`. Set the umask to 0 in the test to simulate the ACL.
  - context-http test: a daemon starts on a store with mode `777` and binds
    its socket in the runtime directory; its lock and log stay in the
    store.
- *Security review:* the `/tmp` fallback (squatting, symlinks), and lock and
  log files in a store that others can write to. A user who can write the
  store can already change the graphs, so this adds no new risk; record
  that judgment.

**G10: build note on every connection.**

- *Cause.* `build_id()` (`context-api/src/daemon/`, removed) hashes the size
  and mtime of `current_exe()`. The daemon reports the id of
  `context-http` (`AppState`, `tools/http/context-http/src/state/mod.rs` ~156).
  `connect::attach` (`context-api/src/daemon/connect/reach/mod.rs` ~207)
  compares it with the id of the
  client's own executable (`context-cli` or `context-mcp`). Those are
  always different files, so the note appears on every connection.
- *Purpose of the check.* `PROTOCOL_VERSION` already decides whether a
  client and a daemon are compatible, and `CARGO_PKG_VERSION` notes a
  release mismatch. The build check exists for one case only: after
  `cargo install`, the old daemon keeps running old code (with a public
  listener it never exits on idle). The client should say "restart the
  daemon to use the new binary". Comparing ids of different executables
  cannot answer that, and neither can any per-executable id (size/mtime or
  the ELF build id). Cargo and rustc expose no build hash at compile time,
  and a `build.rs` is not wanted.
- *Fix: the daemon reports whether its binary was replaced* (decided).
  1. Remove `build_id()` and its uses:
     - `DaemonInfo.build_id` (`context-api/src/daemon/control/status.rs`, removed);
     - `Health.build_id` (`context-api/src/daemon/client/mod.rs`, removed);
     - `AppState` (`context-http/src/state/mod.rs` ~156);
     - `/health` (`context-http/src/routes/mod.rs` ~238);
     - the test hooks `report_build_id` (context-http `daemon/` and
       `state/mod.rs`, removed).

     The protocol stays at version 1 (the release has not shipped).
  2. At startup, the daemon records its executable path (`current_exe()`)
     and the file's identity (device, inode, size, mtime) in
     `BinaryIdentity` (`context-api/src/daemon/paths/identity.rs`).
     `BinaryIdentity::replaced()` stats the path again. It returns true
     when the path is gone or any of the fields differs. `cargo install`
     replaces the file, which changes the inode.
  3. `DaemonInfo` and `Health` get `binary_replaced: bool`
     (`#[serde(default)]`). It is computed on every `/health`, `hello` and
     `status`, at the cost of one `stat`.
  4. `connect::attach` (`context-api/src/daemon/connect/reach/mod.rs` ~207) keeps the version note. In
     place of the build note, it notes:
     > the daemon (pid N) runs a binary that was replaced since it started
     > (`<path>`); restart it with `<program> daemon stop`

     `daemon status` and `context_daemon` show the flag.
- *Tests.*
  - `daemon/paths/tests.rs` unit tests on a temporary file: not replaced after
    recording; replaced after a rename-over, after rewriting it with a new
    size or mtime, and after removing it.
  - context-http test with an injected `BinaryIdentity` that points to a
    temporary file: `/health` reports `binary_replaced: false`, then `true`
    after the file is replaced.
  - `daemon/connect/tests.rs`: no note for `false`, one note for `true`, and the version
    note for a different version.

**G11: the estimate ignores the ttl.**

- *Cause.* `Graph::lease_estimate` (`context-api/src/daemon/host/state.rs` ~307) returns
  `exclusive_idle - idle`. It never calls `Lease::expiry()` (~95). The
  `status` builder (`context-api/src/daemon/host/status.rs`) computes the
  minimum of the idle time and the expiry inline. The same rule lives in
  two places, and one copy is incomplete.
- *Fix.* Add one method, `Lease::expires_in(now, timing) -> Option<Duration>`,
  holding the match from `status`:
  - exclusive: `exclusive_idle`;
  - shared and not pinned: `lease_idle`;
  - shared and pinned: none;
  - in every case, the minimum with `expiry()`.

  Call it from `lease_estimate` (the idle branch) and from `status`. The
  branch where the holder is writing keeps the writer estimate.
- *Tests* (`context-api/src/daemon/host/tests/`, with the test clock): an exclusive lease with a 2 min
  ttl gives a `Busy` `eta_ms` ≤ 120 000. The same value appears in the wait
  event and in `status`.

**G12: double start, double log lines, duplicate hint.**

- *Cause (a).* `connect::start` (`context-api/src/daemon/connect/reach/start.rs` ~209) runs
  `for attempt in 0..2` after every child exit. The retry exists for one
  race only: the child found the lock still held by a daemon that was
  exiting. The client cannot tell that case apart, because context-http's
  `main` exits with code 1 for every error (`main.rs` ~92). A configuration
  error therefore starts a second child.
- *Cause (b).* `run_daemon` in `tools/http/context-http/src/main.rs` (~90)
  writes the fatal error with `tracing::error!`, which goes to `.daemon.log`
  (or to stderr with `--foreground`), and again with `eprintln!`. The
  spawned daemon's stderr is appended to `.daemon.log` (`connect::spawn`),
  so each line is logged twice.
- *Cause (c).* `ErrorResponse::from` (`context-api/src/error.rs` ~304) sets
  `hint = hints[0]`. This copy is kept on the wire for older peers. The MCP
  server (`tools/mcp/context-mcp/src/server/results.rs`, `result` ~57 and
  `rewrite_hint` ~20) serializes both fields, so the model reads the log
  tail twice.
- *Fix.*
  - (a) Add `pub const EXIT_ALREADY_RUNNING: i32 = 75` (`EX_TEMPFAIL`) in
    `context-api/src/daemon/paths/mod.rs`. context-http's `main` exits with it for
    `Error::AlreadyRunning` (`lib.rs` ~201), and with 1 otherwise.
    `connect::start` retries only when `exited.code() ==
    Some(EXIT_ALREADY_RUNNING)`.
  - (b) Drop the `eprintln!` after `tracing::error!`. The only `eprintln!`
    left is the one that runs before a subscriber exists (the log cannot be
    opened).
  - (c) In the MCP result (not on the wire), leave out `hint` when `hints`
    is not empty and `hint == hints[0]`. `rewrite_hint` keeps replacing
    `hint` when it sets a tool-specific one. In that case, put the new
    text into `hints[0]` and leave `hint` out as well.
- *Tests.*
  - `context-api/src/daemon/connect/tests.rs`: a fake host script that exits 1 is spawned once; one that
    exits 75 is spawned twice.
  - context-http: a configuration error writes its message once to the log.
  - context-mcp: an error result carries no `hint` beside `hints`.

**G13: `connected: true` after `stop`.**

- *Cause.* `DaemonClient::is_connected` (`tools/mcp/context-mcp/src/client/mod.rs`
  ~105) returns `connection.is_some()`. `stop` (`client/daemon.rs` ~97) only sets
  `state.stale = true` and keeps the connection object, and `report`
  (`client/daemon.rs` ~49) reads `is_connected()`. `backend()`
  (`client/connect.rs` ~52) already uses the correct test
  (`!stale && channel_lost().is_none()`), but that test is not shared.
- *Fix.* Add one helper, `State::live() -> Option<&Connection>`, with the
  test from `backend()`. Use it in `backend()` and `is_connected()`.
- *Tests* (`tools/mcp/context-mcp/tests/daemon/start.rs`): after
  `context_daemon stop`, the report has `connected: false`. After the next
  graph call, it has `connected: true`.

**G14: messages that claim too much.**

- *Cause (a).* Both reconnect notes print "pinned leases were lost"
  whenever the client was registered: `Connection::reconnect`
  (`context-api/src/daemon/connect/connection.rs` ~156) and the re-hello in `RemoteBackend`
  (`context-api/src/daemon/client/requests.rs` ~61). The client does not track whether it
  holds pinned leases.
- *Fix (a).* `RemoteBackend` keeps the set of graphs it holds pinned leases
  on:
  - `control()` adds the graph after a `ControlReply::Lease { pinned: true, .. }`
    and removes it after `ControlReply::Released`;
  - `reconnect` and the re-hello take the set and clear it.

  The note says "pinned leases on g1, g2 were lost; lease them again" only
  when the set is not empty. It says "reconnected; registered again" when
  the set is empty. A lease that expired on the daemon may still be listed
  (the client sees no expiry); the wording "were lost" stays true for it.
- *Cause (b).* `ApiError::Busy` has one fixed message (`context-api/src/error.rs` ~28),
  "is in use by another command; retry when it finishes". Five sites build
  it:
  - an exclusive lease of another tenant (`context-api/src/daemon/host/admission.rs` ~99 and ~309);
  - a wait timeout (`context-api/src/daemon/host/wait.rs` ~248), which knows `pending.reason`;
  - the per-tenant queue cap (`context-api/src/daemon/host/admission.rs` ~200);
  - `Session::release_slot` (`context-api/src/session/slots.rs` ~190).
- *Fix (b).* Add `reason: Option<WaitReason>` to `Busy`. Format the message
  per reason:
  - `ExclusiveLease`: "graph 'g' is held by an exclusive lease of
    `<tenant>`; it ends when the holder releases it or after ~N";
  - the queue cap: "too many queued requests of this client on 'g'";
  - otherwise: the current text.

  The wire format does not change (`message` is a string; `holder` and
  `eta_ms` stay). The CLI's `--wait` hint stays.
- *Tests.*
  - `context-api/src/daemon/client/tests.rs`: a reconnect without pinned
    leases gives no "pinned" note; with a pinned lease, the note names the
    graph.
  - `context-api/src/daemon/host/tests/leases.rs`: `Busy` from an exclusive
    lease names the lease and its holder; a timeout behind a writer keeps
    the command message.
  - Adjust `context-api/src/daemon/control/tests/` (`wire.rs` ~148,
    `compat.rs` ~101), which build `Busy` literals.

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
existing store is writable by others, place the socket in the private
directory `/tmp/context-engine-<uid>/` (mode `0700`, owner check). This
directory does not depend on the environment, so clients with and without
`$XDG_RUNTIME_DIR` (a desktop terminal, cron, ssh, `docker exec`) find the
same lock. `$XDG_RUNTIME_DIR` is used only for the long-path socket of a
private store, whose lock and log stay in the store. The daemon lock,
the start lock and the log move there too (named by the store hash), so no
file the daemon opens lies in a directory that others can write to (a
planted `.daemon.log` symlink would otherwise redirect the log into a
victim's file). Clients probe both locations (in the store and outside),
and a daemon refuses to start while either location's lock is held, so a
`chmod` of the store never hides a running daemon or allows a second one.
The daemon still refuses a socket directory that others can write to.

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
| F1 | 1 | G5, G6, G7 (comment) | Remove `ApiError::Locked`'s `holder` and its message suffix; regenerate the TypeScript bindings if `ts-gen` covers it. Fix the root README (no `--view occurrences`; `serve` is the daemon). Correct the comment in `daemon/run.rs`. | `context-api/src/error.rs` and its callers, `packages/context-types`, `README.md`, `context-http/src/daemon/run.rs` (comment only) | Haiku 5.5 |
| F2 | 1 | G1 | `Control::End {}` and `ControlReply::Ended` (§4.1); daemon handler; `Connection::close()` sends it; MCP, shell and `context-cli mcp` exits use it. | `context-api/src/daemon/{control,connect,client}/`, `context-http/src/state/control.rs`, `context-mcp/src/client/`, `context-cli/src/{shell/,mcp.rs}`, tests | Sonnet 5.5 |
| F5 | 1 | G4 | Remove `deprecated_query_token` and its warning; a `?token=` request is treated as having no token (401). Update the docs that mention the deprecation and the daemon plan's §11. | `context-http/src/routes/` (WebSocket auth only), `context-http/tests/*` (the `?token=` tests), the READMEs and `05_MCP.md` lines about it | Haiku 5.5 |
| F6 | 1 | G7 | A test without child processes (its own test binary, so no parallel test spawns children) that checks, for `delete`, `new` with `overwrite` and `close`, that an exclusive `flock` on the graph file succeeds immediately after the daemon answered. | `context-http/tests/lock_release.rs` (new) | Sonnet 5.5 |
| F7 | 1 | G8 | Find why each build of the tool test binaries gets a new `build/<crate>/<hash>` directory (changing fingerprint inputs, `RUSTFLAGS`/env differences between runs, or the nightly build-dir layout). Fix the cause in the workspace configuration if possible; else add a documented cleanup command. | `Cargo.toml`, `.cargo/config.toml`, `README.md` (build section) | Sonnet 5.5 |
| F8 | 2 | G9–G14 | Fix the live-test problems as designed in §2.2 (reproductions in §2.1): G9 one `create_store` (`0700`) for every path, the socket in a private runtime directory when the store is not private, and probing both candidates; G10 remove `build_id`; the daemon reports `binary_replaced` (identity of its executable recorded at start, checked per `/health`/`hello`/`status`); G11 one `Lease::expires_in` for estimates and `status`; G12 exit code `EXIT_ALREADY_RUNNING` (75) gates the retry, no `eprintln!` beside `tracing::error!`, and no `hint` beside `hints` in MCP results; G13 one `State::live()` for `backend()` and `is_connected()`; G14 a pinned-lease set in `RemoteBackend` and `Busy { reason }` with a message per reason. Each with a test that fails before the fix. | `context-api/src/daemon/`, `context-api/src/error.rs`, `context-api/src/session/`, `context-api/src/store/`, `tools/http/context-http/src/{main.rs,lib.rs,daemon/,state/,routes/}`, `tools/mcp/context-mcp/src/{client,server}/`, tests | Sonnet 5.5 |
| F3 | 3 | G2 | Tenant limit per token (§4.2, Q2). | `context-http/src/{state/,mcp/,daemon/,admin.rs}`, `context-cli/src/args/mod.rs` (`daemon run`/`serve` flag), `context-api/src/daemon/control/` (`Configure` field, `ErrorKind`), tests | Sonnet 5.5 |
| F4 | 4 | G3 | `Host::rename_tenant`; `/v1/mcp` renames on `initialize`. | `context-api/src/daemon/host/tenants.rs` (registry only), `context-http/src/mcp/`, tests | Sonnet 5.5 |
| M | after F4 | — | Fix the findings of the daemon plan's manual check (§9 there); one task per finding, appended here (M1–M3, §5.1). | as found | by finding |
| M1 | M | §9 step 11 | Queued read: no fake read progress while waiting (§5.1). | `context-mcp/src/server/progress.rs` (`forward_progress`, `Observed`), tests | Sonnet 5.5 |
| M2 | M | §9 step 13 | "loading graph" progress for every graph tool (§5.1). | `context-api/src/daemon/host/execute.rs` (`ensure_loaded`), `context-mcp/src/server/tools.rs` (tool handlers), `context-api/src/progress/text.rs` (`Loading` text, shared by CLI and MCP), tests | Sonnet 5.5 |
| M3 | M | §9 step 19 | Tenant names without a doubled kind; no `pid 0` (§5.1). | `context-http/src/mcp/names.rs` (tenant name), `context-cli/src/daemon/status.rs` (status line), tests | Haiku 5.5 |
| DOC | last | all | READMEs, `04_CLIENT_SHELL.md`, `05_MCP.md`: tenant end, the limit, tenant names, one token per client, `?token=` removal, build cleanup. Mark this plan done and update INDEX. | docs only | Haiku 5.5 |

Waves exist because tasks share files: F8 changes files of F1 (`error.rs`)
and F2 (`context-api/src/daemon/{connect,client,control}/`, `context-mcp/src/client/`); F3 changes
`context-http/src/daemon/` (also F8); F3 and F4 both change
`context-http/src/mcp/`.

### 5.1 Findings of the manual check (M1–M3)

File paths refer to the layout after the transport refactoring ([20261207_PLAN_TRANSPORT_REFACTOR](20261207_PLAN_TRANSPORT_REFACTOR.md)).

Found on 2026-12-07 (daemon plan §10). M1 and M2 both change
`context-mcp/src/server/`, so they run one after the other.

**M1 — fake read progress while queued.** Reproduce: two MCP stdio clients
send `context_read` of a large file (e.g. `Cargo.lock`) on `test` one after
the other, both with a `progressToken`. The second one's notifications
alternate "waiting for test: write by mcp:… (~N left), 1 ahead" (progress n,
no total) with "input · ETA estimating…" (progress n, total n+1). Cause:
`observe` sets `Observed.reading` from `reads(&command)` before any read
event, and `forward_progress` passes the number of waits sent as `offset` to
`notification`; every wait raises the offset, so the unchanged empty read
snapshot counts as new progress and is sent again. Fix: send read progress
only while no wait is pending (a `waiting` flag set by `Wait`, cleared by
`WaitEnd`), so a queued read sends only wait messages. Test: a
`forward_progress` test with `Wait`, `Wait`, `WaitEnd`, `ReadProgress`
events expects two wait messages and then read progress, and no "input"
message before the `WaitEnd`.

**M2 — no "loading graph" progress.** Reproduce: `context-cli close test`,
then `context_search` on `test` from an MCP client with a `progressToken`:
the call takes about 4 s and sends no notification; two concurrent searches
send none either. The plan's §5.8 promises "loading graph test (19 MB,
~2 s)". Causes: (a) only `context_create_graph`, `context_read` and
`context_execute` pass a `ProgressTarget` to `typed_with`; search, vertex,
render, info, inputs, open and the other graph tools call `typed` without
one, so their waits and loads never reach the client. (b)
`Host::ensure_loaded` sends `Wait { reason: Loading }` only to requests that
wait for another request's load; the request that loads sends nothing.
Fix: (a) every graph tool takes `Meta` and `Peer` and passes
`ProgressTarget::new`; (b) the loading request sends `Wait { reason:
Loading, holder: None, eta: file size / load rate }` before
`session.load` and `WaitEnd` after it (through the same `Waiter`), and
the shared `wait_text` (`context-api/src/progress/text.rs`, used by CLI and
MCP) shows it as "loading graph test (24 MB, ~4s)". Tests:
a host test that a request loading a closed graph gets `Wait(Loading)` and
`WaitEnd`; a context-mcp test that `context_search` with a progress token
forwards a wait.

**M3 — tenant names in `daemon status`.** Reproduce: `context-cli serve
--http 127.0.0.1:8787`, `initialize` on `/v1/mcp` with `clientInfo.name`
"Visual Studio Code" and call a tool; `context-cli daemon status` shows
`mcp-http:mcp-http:default:Visual Studio Code (…), pid 0`. Causes: F4
puts the kind into the name (`mcp-http:<token>:<client>`) and
`holder_text` prefixes the kind again (also in wait messages); the status
line prints `tenant.pid` even when it is 0 (no process). Fix: name the
tenant `<token>:<client>` (the kind is shown from `TenantKind`), keeping
the 64-char cap on the client part; omit `pid` when it is 0. Tests: the F4
rename test expects `default:<client>`; a status formatting test for a
tenant without pid.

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
| F8 | Each reproduction of §2.1 shows the expected result, as an automated test: a store created in process has mode `0700`; a `--daemon start` client works on a store that others can write to, with its socket in the private runtime directory, and the daemon still refuses a runtime directory that others can write to or that another user owns; no build note while the daemon's binary is unchanged, a note after it was replaced; a 2 min exclusive lease reports ≤ 2 min; one start attempt and one log line for a configuration error, and no `hint` beside `hints` in MCP results; `connected: false` after `stop`; no "pinned leases were lost" without pinned leases; the lease `Busy` message names the lease. |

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

| Task | Commits | Reviews |
|------|---------|---------|
| F1 | aab56df | code: no findings |
| F2 | 78b31d4 | code: no findings |
| F5 | 31a8816, cfa013e (stale `?token=` text in the daemon plan) | code: one stale doc, fixed; security: no findings |
| F6 | e6e95e3 | fails when the lock is dropped after the answer; 50 runs pass |
| F7 | ef0335d | cause: features unified per `-p` selection, and debuginfo of `context-trace-macros` differing between `build --all-targets` and `test -p`; fixed with workspace feature unification (`.cargo/config.toml`) and `debug = false` for the proc-macro. `context-http` stays at 16 build directories (was 46–76) |
| F8 | 069d895, 10e5c21, 12ecffa | security (MEDIUM): lock and log in a store others can write to followed planted symlinks → all daemon files of such a store live in `/tmp/context-engine-<uid>/` (Q4); code: a `chmod` of the store hid the running daemon → both places are probed; code (HIGH): lock location depended on `XDG_RUNTIME_DIR`, allowing two daemons → the directory is environment-independent |
| F3 | 39c4f7a, d594406 | security: no findings; code: `max_tenants_per_token` was required in replies, so new clients could not read an older daemon's `status` → optional |
| F4 | 1a81a63, 7522ed8 | code: the 64-character cap cut long token names → it limits only the client part |

Closed: M1–M3 and DOC continue in [20261207_PLAN_DAEMON_REDESIGN](20261207_PLAN_DAEMON_REDESIGN/README.md); §5.1 keeps the reproductions and causes.
