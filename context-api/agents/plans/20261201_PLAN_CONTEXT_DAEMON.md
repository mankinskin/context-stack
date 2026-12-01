# Plan: multi-tenant graph daemon and usable transports

**Date:** 2026-12-01 · **Status:** 📋 ready ·
**Scope:** transports only: `context-api` (session, store, client,
protocol types), `tools/http/context-http`, `tools/cli/context-cli`,
`tools/mcp/context-mcp`, `packages/context-types` (generated bindings);
in `context-trace` only the two helpers moved there from `context-api`
(§6.1, S3 and S4).

Out of scope:

- changes to the data model or to the graph algorithms
  (`context-{trace,search,insert,read}`);
- statistical features: counts, ranked contexts, continuation
  distributions, prediction. They will be planned outside this plan. This
  transport layer will carry them later as additive commands, without
  computing them itself;
- any expensive computation in the transport layer. Every change here is
  routing, coordination, formatting, or a bounded read of text that
  already exists.

## 1. Goal

1. **One daemon per store** keeps the graphs in memory and coordinates
   access by several clients (tenants): MCP servers, the CLI, the shell
   and later the viewer. Tenants send graph commands and **control
   commands** (load, lease, close, status). The daemon holds a graph while
   it is leased or in use, and drops it after a period of inactivity. A
   tenant with an exclusive lease can close a graph and give up its lease.
2. **MCP servers become thin clients** of the daemon. They share the loaded
   graph safely instead of each loading their own copy.
3. **The transports stay transports.** Commands that compute graph
   algorithms in `context-api` (occurrence enumeration, statistics, graph
   copies) are removed until the algorithmic crates provide them;
   duplicated graph code moves into `context-trace` (§6.1).
4. **The transports are easier to use**: full vertex text on demand and
   shell parsing that works (§6.2).

## 2. Evidence

Measured on the `test` graph (`context-cli create test --recursive --file
context-read`) on 2026-12-01:

| Check | Result |
|---|---|
| contents | 2,428 inputs, 3,849,884 chars, 312,469 vertices; `validate` passes; every input's top vertex text is byte-identical to its file; `occurrences` totals equal `grep -roF` for 7 queries |
| memory | the `.ctx` file is 19 MB; **298 MB** of memory after loading |
| load | **2.2 s** per process (each one-shot CLI command, and each MCP reload) |
| MCP processes | 3 `context-mcp` processes alive (one per chat session); the one that used `test` had 286 MB resident |
| `stats` output | 16 KB of JSON (about 1,800 histogram rows), half of the 32 KiB MCP output budget |
| budget reporting | `search e --view occurrences` prints "at least 1 occurrence"; `grep` finds 138,792 |

## 3. What exists

**Commands** (`context-api/src/command.rs`), shared by all tools through
`Session::execute(Request)`:

- lifecycle: `new`, `list`, `info`, `delete`, `save`, `close`;
- mutation: `read`, `create`;
- queries: `search` (views summary, occurrences, contexts, parents, path),
  `vertex`, `inputs`, `stats`, `validate`, `render`;
- transfer: `export`, `import`.

**Transports:**

| Transport | Today |
|---|---|
| CLI | One-shot commands that open the graph, run, and close it. `shell` reads commands line by line. Client mode: `--server`, or auto-discovery through `<graph>.ctx.server.json` (`context-cli/src/backend.rs:125`, `context-api/src/client.rs:420`). |
| HTTP server | `context-cli serve` / `context-http` (axum): `/v1/execute`, REST routes, `/v1/ws` events, `/v1/health`, bearer token, origin guard. Keeps graphs open with an **exclusive file lock**. Saves on read, on an interval, or manually. Writes per-graph discovery files (`context-http/src/state.rs`, `sync_discovery`). |
| MCP | stdio `context-mcp`, or `context-cli mcp` in process. With `--server URL` it runs as a proxy (`context-cli/src/mcp.rs:33`). `.mcp.json` (`f2ba6c8`) starts one process per chat session. |

**Concurrency inside one session.** Queries take only the graph's read
lock. A read stages its edits in an overlay and takes the base write lock
only to add an atom or commit (`context-read/src/stage/overlay/handle.rs:84`
and `:139`), so queries keep running during a long read. Writers queue on
the slot mutex (`GraphSlot::open`, `context-api/src/session.rs:126`). One
process holding a graph can therefore serve many tenants without copying
it.

## 4. How locking changed, and why it is not enough

**`ff1f127` (lease mode):** `SessionConfig::lease`
(`context-api/src/session.rs:92`), turned on for MCP in
`context-mcp/src/lib.rs:78`.

- graphs are loaded without a lock (`GraphStore::load`,
  `store/mod.rs:308`) and cached per process;
- before each query, `Session::refresh` (`session.rs:421`) compares a
  `FileStamp` (length, mtime, inode) and reloads the whole graph if the
  file changed;
- a mutation goes through `Session::writer` (`session.rs:456`): it takes
  the exclusive file lock with `try_lock` (it fails right away with
  `Locked`, `store/mod.rs:210`), reloads a stale graph, runs, always saves,
  and releases the lock.

This removed the earlier failure, where the first MCP server's permanent
exclusive lock locked out everyone else. It is correct
(`leased_sessions_share_graphs`), but every process still has its own copy:

| # | Problem |
|---|---|
| P1 | One full copy per MCP process, kept for the life of the process: 298 MB per chat session that used `test`. |
| P2 | Any save makes all other copies stale; each process reloads the whole file (2.2 s) on its next query. |
| P3 | Concurrent writers fail immediately with `Locked` instead of queuing. |
| P4 | `05_MCP.md` §5.3 says local MCP auto-discovers a server like the CLI does; this is not implemented. With `serve` running, MCP processes still load copies and their writes fail. |
| P5 | Nobody can tell a process holding a graph to let it go; the only way is to kill the process. Discovery is per graph and exists only while the graph is open, so a client cannot find a running server before it has loaded something. |
| P6 | The `context-mcp` README still says "Graphs stay open (and file-locked)". |

## 5. Design: the store daemon

### 5.1 Process and addressing (no state files)

- **One daemon per store directory:** `context-cli daemon run --store DIR`.
  It is the existing HTTP server plus a tenant and lease layer, so `serve`
  and the daemon share one code base (§5.9).
- **The address is derived from the store.** The daemon listens on the
  Unix socket `<store>/.daemon.sock`. If that path is longer than the
  `sun_path` limit (108 bytes), it uses
  `$XDG_RUNTIME_DIR/context-engine/<sha256(canonical store path)[..16]>.sock`;
  without `$XDG_RUNTIME_DIR` that case is an error with hints (never a
  shared directory such as `/tmp`). Every client computes the same path
  from `--store` alone, so there is nothing to read or configure.
- **Authentication by the operating system.** The socket is created with
  mode 0600 (umask 0077 during `bind`, so it is never briefly open), its
  directory must not be writable by others, and both sides check the
  peer's uid (`SO_PEERCRED` / `getpeereid`). Connections through the
  socket get the admin scope (§5.6) without a token (§5.10).
- **Single instance:** the daemon holds an exclusive flock on the empty
  file `<store>/.daemon.lock` for its whole life. The kernel releases it if
  the daemon dies, so a stale socket is detected without a pid file: if
  `connect` fails and the lock is free, the socket is stale, and the
  starting daemon removes it before binding.
- **Identity comes from the daemon, not from a file:** `hello` and
  `/v1/health` return `version`, `build_id`, `protocol`, `pid` and
  `started_at`.
- **Diagnostics:** the daemon writes its log to `<store>/.daemon.log`.
  This is output, not configuration; the error instructions (§5.7) point
  to it. `daemon run --foreground` logs to stderr instead.
- **Starting** (in `context_api::connect`, mode `start`, §5.7):
  - Steps: connect to the socket; if that fails, take
    `<store>/.daemon.start.lock`, try again, spawn, and wait until `hello`
    succeeds (default 10 s, reported as a wait with an estimate, §5.8).
    Several clients starting at once spawn exactly one daemon.
  - **What is spawned:** the calling binary itself
    (`std::env::current_exe() daemon run --store …`). Both `context-cli` and
    `context-mcp` get a `daemon run` subcommand backed by one library
    function in `context-http`, so starting works when only `context-mcp`
    is installed, and the daemon has the caller's version.
  - **Detached:** `setsid`, and **stdin, stdout and stderr redirected** to
    `/dev/null` and `.daemon.log`. An MCP process's stdout is its JSON-RPC
    channel and must never reach the daemon. The daemon outlives the
    client that started it (VS Code may kill the MCP process group).
  - **Configuration:** the daemon gets only store-level settings as flags
    (store, caps, timeouts). Permissions for each client are not daemon
    settings (§5.5).
- **Version mismatch** (for example after `cargo install`):
  - same protocol: the client uses the daemon and reports the version
    difference once, as a note on the first result;
  - different protocol, daemon idle (no loaded graphs, no running
    requests), mode `start`: the client asks it to shut down and starts its
    own binary;
  - different protocol otherwise: the request fails with
    `DaemonIncompatible` and instructions (§5.7).
- **Network access:** the socket only. TCP listeners exist only when `serve`
  asks for them (§5.6).
- **Platforms:** Unix sockets on Linux and macOS. On other platforms the
  modes `connect` and `start` return `DaemonUnavailable` with the
  instruction to use `--daemon off` or `serve` (named pipes are a later
  step).
- **Exit:** the daemon exits after `--idle-exit` (default 15 min) with
  **no loaded graphs and no running requests**. Connected but idle tenants
  do not keep it alive; clients in mode `start` start it again on demand.
  It saves dirty graphs first, then removes the socket. Connected tenants
  see the connection close and register again on their next call.

### 5.2 Tenants

- A tenant is one client connection with an identity: `hello` with
  `{name, kind: mcp|cli|shell|viewer, pid}` returns a `tenant_id`.
- The tenant keeps a WebSocket (`/v1/ws?tenant=…`, over the socket or a
  public listener) open as its heartbeat. When it closes, or when no
  heartbeat arrives within the lease TTL (default 60 s), the daemon
  releases all of the tenant's leases.
- One-shot CLI commands need no registration. Each request gets an
  implicit shared lease for its own duration.
- Every request carries `tenant_id` (an additive optional field of
  `Request`). Events about a request (progress, waits) go to its tenant.
  `graph_changed`, `saved` and `graph_busy` events go to all tenants that
  lease the graph.

### 5.3 Leases and graph residency

| Lease | Grants | Others meanwhile |
|---|---|---|
| `shared` (default) | queries, and reads that queue on the graph's writer slot | other shared tenants query concurrently; their reads queue (no `Locked` error) and receive wait estimates (§5.8) |
| `exclusive` | everything, including `close`, `delete` and `import --overwrite`; reads without queuing behind others | requests get `Busy { holder, since, eta_ms }`, or wait up to `wait_ms` if the request asks to, with wait estimates |

**How leases are taken and how they expire.** VS Code keeps idle chat
sessions, and so their MCP tenants, alive. A lease that lasted as long as
the tenant would therefore keep a 300 MB graph loaded indefinitely.

- **Implicit lease:** using a graph takes a shared lease that expires after
  `--lease-idle` (default 10 min) without a request from that tenant. The
  next request takes it again (and reloads the graph if it was unloaded).
- **Pinned lease:** an explicit `lease` (`context_open_graph`) lasts until
  `release`, the end of the tenant, or an optional `ttl`.
- **Exclusive leases always expire:** after `--exclusive-idle` (default
  5 min) without a request from the holder, so a tenant that forgets to
  release cannot block everyone. `status` shows the holder and its idle
  time. `close {force: true}` from another tenant is allowed only after
  this idle time.
- **Activity:** a running request (for example a long read) counts as
  activity, so a lease does not expire in the middle of a request.

- **Loading:** the daemon loads a graph on its first lease or request. It
  holds the graph's **exclusive file lock while the graph is loaded**, so
  no other process can write behind its back. A command with
  `--daemon off` on that graph gets `Locked` with instructions (§5.7).
- **Unloading:** when the last lease is gone and the graph has been unused
  for `--graph-idle` (default 10 min), the daemon saves the graph if it is
  dirty, unloads it, and releases the file lock.
- **Closing:** an exclusive holder (or the only shared holder) can
  `close {save}`. The daemon saves, unloads, and releases the file lock and
  the lease right away, for example before an external tool rewrites the
  file. Requests already running finish first. Queued writers and new
  requests during the close get `Closed`. Their tenants' next request
  loads the graph again.
- **Graph held by another process** (a `--daemon off` command, or an older
  `serve`): loading fails with `Locked`. The daemon names the holder's pid
  when the kernel exposes it (Linux: the `FLOCK` line for the file's inode
  in `/proc/locks`), and returns the instructions of §5.7. No holder file
  is written.
- **Saving:** the daemon saves after every read by default (`on-read`), so
  a crash loses nothing that a tenant saw as committed. `interval` and
  `manual` stay available for interactive use.

### 5.4 Control commands

These are a new request family `Control`, separate from graph `Command`s.
They are additive, and the data model does not change.

| Control | Effect |
|---|---|
| `hello {name, kind, pid, protocol}` → `{tenant_id, daemon: {version, build_id, protocol, pid, started_at}}` | register a tenant; an unsupported `protocol` gets `DaemonIncompatible` with instructions (§5.7) |
| `lease {graph, mode: shared\|exclusive, wait_ms?}` | take or upgrade a lease; loads the graph |
| `release {graph}` | give up a lease (the graph stays loaded until it is idle) |
| `load {graph}` | preload without a lease (warm-up) |
| `close {graph, save: true}` | save, unload, and drop the file lock and all leases; needs an exclusive lease, or no other holders |
| `status` | daemon: version, pid, uptime, socket, listeners, tenants; per graph: loaded, memory estimate (file size and vertex count), leases and holders, idle time, writer queue with estimates (§5.8) |
| `shutdown {force?}` | refused while other tenants hold leases, unless `force` |
| `configure {graph_idle?, idle_exit?, save?}` | runtime settings |
| `listen {addr, token, cors}` / `unlisten {addr}` | open or close a public listener (§5.6) |

CLI: `context-cli daemon start|stop|status|run|listen|unlisten`, and
`context-cli lease|release|close`. These always talk to the daemon (they
imply `--daemon connect`; `daemon start` implies `--daemon start`). Shell:
`:status`, `:lease g exclusive`, `:release g`, `:close g`.

MCP tools:

| Tool | Effect |
|---|---|
| `context_daemon` `{action: status\|start\|stop}` | `status` never starts a daemon; it reports `running: false`, the store and the socket path. `start` connects with mode `start`. `stop` sends `shutdown` without `force`, so it is refused while other tenants hold leases. |
| `context_open_graph` `{graph, mode?, ttl?}` | pinned lease; loads the graph |
| `context_close_graph` `{graph, unload?}` | release; with an exclusive lease and `unload`, close the graph |

### 5.5 MCP as a client

- **Mode:** `context-mcp --daemon off|connect|start` (§5.7). The MCP
  default is `start`, and `.mcp.json` states it explicitly. `--server URL`
  stays an explicit remote target.
- **Lazy connection:** the MCP process does nothing at startup; VS Code
  starts MCP servers for chats that may never use a graph. Before every
  graph tool call it connects with its mode: reuse the known connection,
  or connect to the socket, or (mode `start`) start the daemon, then
  `hello`. After a daemon exit or crash, the next call does the same again.
  Failed start attempts are spaced at least 2 s apart; a call inside that
  interval returns the previous error.
- **Progress while waiting:** starting the daemon, loading the graph and
  queuing behind a writer are reported as MCP progress with estimates
  (§5.8): "starting daemon", "loading graph test (19 MB, ~2 s)",
  "queued behind read by shell (~1m10s)".
- **Daemon restarted:** the old `tenant_id` is unknown to the new daemon.
  The client sends `hello` again transparently and takes its implicit
  leases again on use. Pinned leases are lost, and the next tool result
  says so.
- **Retries:** after a connection failure, queries are retried once on the
  restarted daemon. Reads are not retried, because they may have been
  committed and saved; the error says to check `inputs`.
- **Errors:** if the daemon cannot be reached or started, or is
  incompatible, the tool call returns an error result (`isError: true`)
  with the instructions of §5.7. The MCP server keeps running.
- **Per-client permissions:**
  - The MCP client **reads `files` inputs itself**, under its own
    `--allow-fs`, and sends their text with the file path as the label,
    as the CLI already does (`context-cli/src/input.rs`). Today
    `context-mcp/src/server.rs:329` sends `Input::File` paths, which a
    daemon started by another client would resolve under that client's
    `--allow-fs`.
  - `--allow-delete` is checked in the MCP client before forwarding.
  - `--max-output` stays an MCP-side budget, as today.
- **Read progress** reaches the MCP client through the tenant's event
  stream (request id), as in remote CLI reads.
- **The process stays small:** a few MB; it holds no graph unless it runs
  with `--daemon off`.

### 5.6 CLI and HTTP transports: one server per store

**Decision:** the daemon *is* the HTTP server. `context-http`,
`context-cli serve` and the started daemon become one process type with
one `Session`, one lease table and one event bus per store. They differ
only in how they were started and in which listeners they open.

One process per store means one set of graph file locks, one copy of
each graph in memory, and one event stream, so the viewer sees MCP and CLI
reads live.

**Process roles**

| Started by | Lifetime | Listeners |
|---|---|---|
| a client in mode `start` (MCP, `shell --daemon start`, `context-cli daemon start`) | exits when idle (§5.1) | the store socket only (admin scope) |
| the user: `context-cli serve [--http ADDR] [--token T] [--save …]` / `context-http` | foreground, persistent: never exits when idle | the store socket, plus a **public TCP listener** on `ADDR` with the **client token** `T` (required when not loopback) and the existing origin guard and CORS |

- **`serve` on a store whose daemon is already running** does not start a
  second process. It connects to the socket and sends
  `listen {addr, token, cors}` and `configure {save}`, stays attached,
  streams the daemon's log until Ctrl-C, then sends `unlisten`. If the
  running daemon has a different protocol and is busy, `serve` fails with
  `DaemonIncompatible` and its instructions.
- **`serve` on a store with no daemon** runs the daemon in the foreground
  with both listeners; Ctrl-C saves and exits.
- **The same router serves all listeners.** Scopes:
  - **admin** (the socket; same user, enforced by file permissions): all
    graph commands and all controls, including `shutdown`, `configure`,
    `listen` and `unlisten`.
  - **client** (public listener with its token): graph commands, `hello`,
    `lease`, `release`, `close` (lease rules apply) and `status`, but not
    the daemon-wide controls.
- **The save policy is per daemon.** A started daemon uses `on-read`;
  `serve --save …` sets it through `configure`.

**HTTP clients**

- The wire protocol stays as it is: `/v1/execute`, the REST routes, and
  `/v1/ws` events, on the socket and on public listeners. New routes are
  added for the controls: `/v1/hello`, `/v1/leases`,
  `/v1/graphs/{g}/close`, `/v1/status`, and admin
  `/v1/daemon/{shutdown,configure,listen,unlisten}`. All of them are also
  reachable as `Control` requests through `/v1/execute`.
- **Anonymous clients** (plain `curl`, or a request without `tenant_id`):
  each request gets an implicit shared lease for its own duration. They
  cannot take exclusive or pinned leases, because those need a tenant with
  a heartbeat. `curl --unix-socket <store>/.daemon.sock` works locally
  without a token.
- **The viewer** (a browser, so it needs a public listener: `serve`)
  registers as tenant kind `viewer` and subscribes to the events of the
  graphs it shows. It sees MCP and CLI reads live.
- **Later:** an MCP streamable-HTTP endpoint (`/v1/mcp`) on the same
  router. It is not part of this plan's gate.

**Routing depends only on flags** (§5.7). The per-graph discovery files
(`<graph>.ctx.server.json`, `context-http/src/state.rs` `sync_discovery`)
and the CLI's discovery of a server holding a graph (`backend.rs:102`) are
retired (D3, D4); the socket path takes their place.

### 5.7 Connection modes (all front ends)

Every front end takes the same option, `--daemon off|connect|start`
(environment: `CONTEXT_DAEMON`), and the result depends only on that
option and the daemon's actual state.

| Mode | Daemon running | No daemon |
|---|---|---|
| `off` | runs in process; if the daemon holds the graph: `Locked` with instructions | runs in process |
| `connect` | uses it | error `DaemonUnavailable` with instructions |
| `start` | uses it | starts it, then uses it; if that fails: `DaemonUnavailable` with instructions |

`--server URL` (`CONTEXT_SERVER`) is an explicit remote target and
excludes `--daemon`.

**Defaults per front end:**

| Front end | Default | Why |
|---|---|---|
| CLI one-shot commands | `off` | a direct, simple run that leaves no background process (scripts, CI) |
| `shell` | `off` | the same; `--daemon start` opts in |
| `daemon …`, `lease`, `release`, `close` | `connect` (`daemon start`: `start`) | they only make sense with a daemon |
| MCP | `start` | agent chats share one loaded graph (§5.5) |
| `serve`, `context-http` | — | they are the daemon |

**In-process lock discipline.** `--daemon off` replaces the CLI's
`--local` flag and MCP's lease-mode configuration. How long the file lock
is held follows from the process's lifetime, not from an option:

- one-shot CLI commands hold the exclusive lock for the command;
- long-lived in-process front ends (`shell`, MCP with `--daemon off`) use
  lease mode (`SessionConfig::lease`), taking the lock only while a write
  runs, so they do not block other processes for hours.

**Errors with instructions.** A failure to use the requested daemon is an
ordinary error result: a non-zero exit status in the CLI, `isError: true`
in MCP, an error `Response` over HTTP. The process itself keeps running.
The error is structured (`DaemonUnavailable`, `DaemonIncompatible`,
`Locked`) and carries `hints`, which each front end prints:

```text
error: daemon unavailable for store /ws/.context-engine
  socket /ws/.context-engine/.daemon.sock: connection refused
  started `context-mcp daemon run` (pid 48211); no answer within 10 s
  last lines of /ws/.context-engine/.daemon.log:
    error: graph test.ctx: Locked (held by pid 47102)
to run without a daemon:  context-cli --daemon off search test "foo"
                          (MCP: set "--daemon", "off" in .mcp.json)
to troubleshoot:          context-cli daemon run --store /ws/.context-engine --foreground
                          context-cli daemon status
```

```text
error: daemon incompatible: daemon 0.4.0 (protocol 3, pid 48211), client 0.5.0 (protocol 4)
  the daemon is busy: 2 tenants, read by mcp:chat-2 running (~3m10s left)
to wait:                  rerun when `context-cli daemon status` shows it idle (it is then replaced automatically)
to replace it now:        context-cli daemon stop --force   (drops the other tenants' leases)
to run without a daemon:  --daemon off (queries only while the daemon holds the graph)
```

```text
error: graph test is locked by the store daemon (pid 48211)
to use the daemon:        context-cli --daemon connect search test "foo"
to release the graph:     context-cli close test
```

### 5.8 Wait estimates for all locking operations

Whenever a request has to wait for a lock, the daemon tells the waiting
client why, behind whom, and for about how long. This covers every
locking operation:

| Wait | Holder | Estimate from |
|---|---|---|
| writer queue (read, create, import, delete) | the running write and the writes queued ahead | the running read's progress ETA (`20261128_PLAN_READ_PROGRESS.md`); a queued read: its input length × the graph's last measured read rate; otherwise unknown |
| exclusive lease of another tenant | its holder | the holder's running request ETA; idle: "until released, at most the remaining `exclusive-idle`" |
| lease upgrade to exclusive | the running shared requests | their ETAs (maximum) |
| graph loading | the loader | file size ÷ the measured load rate (initially 2.2 s for 19 MB) |
| close and save | the closer | running requests' ETAs + file size ÷ save rate |
| daemon start | the starting client | the start timeout, then the load estimate |
| file lock held by another process | its pid (`/proc/locks`) | unknown; reported without an estimate |

- **Event:** `wait {request_id, graph, reason, holder: {tenant, kind,
  request}, position, eta_ms?, since}`. It goes to the waiting tenant when
  the wait begins, whenever the estimate changes by more than 10 %, and at
  most once per second (the throttle used for read progress), and ends with
  `wait_end`.
- **Broadcast:** `graph_busy {graph, holder, eta_ms?}` goes to all tenants
  leasing the graph when a write or an exclusive lease starts, so clients
  know before they send a request.
- **In errors and status:** `Busy`, `Locked`, `Closed` and a `wait_ms`
  timeout carry the same holder and `eta_ms`; `status` lists each graph's
  queue with estimates.
- **Display:** the CLI and shell show a line like the read progress bar
  (`waiting for test: read by mcp:chat-2 42 % (~1m10s left), 1 ahead`);
  MCP sends progress notifications with the same text; the viewer shows a
  busy badge.
- **Cost:** arithmetic over counters that already exist (read progress,
  file sizes, two measured rates per graph). No new work is done to
  estimate.
- **`--daemon off`:** an in-process writer that meets a file lock reports
  the holder's pid and no estimate; with `--wait` it polls (D6).

### 5.9 One connection path for all front ends

Today the choice of backend is made separately in each front end: the CLI
in `context-cli/src/backend.rs` (`LocalBackend`, discovery), MCP in
`context-mcp/src/lib.rs` (its own `Session` configuration). The daemon
modes, the error instructions and the wait display must not be written
three times.

- **`context_api::connect(ConnectOptions) -> Result<Connection, ConnectError>`**
  is the only way front ends obtain a backend. `ConnectOptions` holds
  `store`, `daemon: DaemonMode`, `server: Option<Url>`, `tenant` (name and
  kind) and `lifetime: OneShot|LongLived`. It returns a
  `Connection` with `backend: Box<dyn Backend>` (the existing trait,
  `context-api/src/session.rs:1031`), the event stream (progress, waits,
  graph events), and the control calls.
  - `off` → the in-process `Session`, configured by `lifetime`;
  - `connect`/`start` → `RemoteBackend` over the store socket, including
    starting the daemon;
  - `server` → `RemoteBackend` over TCP.
- **Errors and hints** (`ConnectError`, `DaemonUnavailable`,
  `DaemonIncompatible`, `Locked`) and their instruction text are built in
  `context-api`; front ends only print them.
- **The daemon** is one library function, `context_http::run_daemon`,
  used by `context-cli daemon run`, `context-cli serve`, `context-http` and
  `context-mcp daemon run`.
- **Event rendering** (progress and wait lines) lives in one module in
  `context-cli` and is used by one-shot commands and the shell. MCP maps
  the same event types to progress notifications.
- **Guard:** a test that scans `tools/*/src` and fails if a front end
  constructs `Session`, `RemoteBackend` or a socket client directly instead
  of calling `connect` (in the style of
  `context-trace/src/positioned/tests/guard.rs`).

### 5.10 Security

**Trust model.** The socket admits only processes of the daemon's user;
they are trusted as much as that user's shell, and get the admin scope.
Public listeners admit anyone who can reach the address and holds the
client token; they get the client scope. Graph contents are as sensitive
as the files that were read into them.

| Concern | Measure | Task |
|---|---|---|
| Other local users reach the daemon | socket mode 0600 created under umask 0077; the socket directory must not be group- or world-writable; peer uid checked on accept | D3 |
| A fake daemon receives client data (socket planted in a writable directory) | the client checks the socket's owner and the peer uid (`SO_PEERCRED`) equal its own uid before sending anything; no `/tmp` paths | D4 |
| The daemon reads files on behalf of others | the daemon runs without `allow_fs`: it refuses `Input::File` and graph references by path; clients read files under their own `--allow-fs` and send text; graphs are addressed by name inside the store | D3, D5 |
| The spawned daemon inherits the starting client's environment and directory | spawn with a cleared environment (only `PATH`, `HOME`, `XDG_RUNTIME_DIR`, `RUST_LOG`), working directory = store, stdio to `/dev/null` and the log | D4 |
| Public listener without a token on a shared host | every public listener requires a token, also on loopback; `serve` without `--token` generates a random one and prints it (and the URL) once | D3b |
| Token leaks through URLs | the WebSocket accepts the token in `Sec-WebSocket-Protocol` (browsers can set it) besides the `Authorization` header; the existing `?token=` (`routes.rs:293`) stays for one release and query strings are never logged | D3b |
| Token comparison | the existing `constant_time_eq` (`routes.rs:206`) | — |
| Browser attacks on loopback (DNS rebinding, cross-site requests) | the existing origin and host guard (`routes.rs:236`) on every public listener | D3b |
| One tenant acting as another | `tenant_id` is a random 128-bit secret bound to the connection's scope; `status` shows names and short public ids, never the secret; lease operations check the caller's tenant | D1, D3 |
| Client scope over admin operations | `shutdown`, `configure`, `listen`, `unlisten` and the log tail only through the socket | D3b |
| Denial of service by a tenant | exclusive leases expire (`exclusive-idle`); at most N queued writes per tenant (default 4); the existing `--max-body`, `max_visited_cap` and `render_cap` stay daemon-wide limits | D2, D3 |
| Information about other tenants | events and `status` reveal tenant names, request kinds, input lengths and estimates, never input text; public clients see only graphs they lease | D3 |
| Log contents | `.daemon.log` (mode 0600) records requests by kind, graph and size, never input text or tokens; error hints include its tail only for socket clients | D3, D4 |
| Data loss | saves stay atomic (temporary file, fsync, rename; `store/file.rs:9`); the daemon saves on read by default and before unloading or exiting | — |

**Remaining risks.**

- Every process of the user can read and change every graph in the store.
  This is the same as today's file access, but a daemon makes it reachable
  without touching the files.
- A daemon started by a client keeps graph contents in memory after that
  client exits, until it is idle (at most `graph-idle` plus `idle-exit`).
- A public listener shares one client token among all of its clients;
  per-client tokens are a later step.
- Peer uid checks need Unix; other platforms have no daemon modes in this
  plan (§5.1).
- Wait estimates and `graph_busy` events show other tenants' activity
  (not content) to everyone who leases the same graph.

## 6. Transport scope and usability

### 6.1 Graph algorithms in the transport layer

`context-api` is the interface to the graph. Graph algorithms belong in
the algorithmic crates (`context-{trace,search,insert,read}`), where they
are general and optimized. An inventory of every function in
`context-api/src/ops` and the front ends (`context-cli`, `context-http`,
`context-mcp`) found graph traversal only in `context-api/src/ops`; the
front ends format results and pass requests through.

| # | Code | What it does | Problem | Change |
|---|---|---|---|---|
| S1 | `ops/search.rs`: `enumerate`, `Reach`, `contexts`, `occurrences`, `LineCounter`, `query_len`; `text::snippet` | breadth-first climb over all parent occurrences from the match, deduplicated by `(ancestor, offset)`, bounded by `max_visited` (100,000); the `contexts` and `occurrences` search views list and count the result | a naive occurrence enumeration and count. Occurrence counts are planned as per-vertex data in the graph, maintained by the algorithmic crates (a later plan); this recomputes them per request, unbounded in cost except by the budget, and reports wrong totals when the budget is hit | **remove** the views `contexts` and `occurrences`, the types `ContextList`, `ContextItem`, `OccurrenceList`, `OccurrenceItem`, `Snippet`, `Limits::{context_width, max_depth, max_visited}`, `SessionConfig::max_visited_cap` and the server's `--max-visited`; the CLI options `--view contexts\|occurrences`, `--width`, `--max-depth`; the MCP parameters; `context-api/tests/acceptance/contexts.rs` (except the `parents` test) and the matching parts of `search.rs`. `search` keeps `summary`, `path` and `parents`. |
| S2 | `ops/info.rs`: `stats` | scans every vertex per request for a width histogram, a parent-count histogram and the average composition size | graph statistics computed by a full scan in the transport | **remove** the `stats` command (CLI `stats`, MCP `context_graph_info {stats}`, HTTP route) and `GraphStats`. `info` keeps the counts stored in the graph header (`GraphSummary`). |
| S3 | `ops/info.rs`: `validate`, `retention_violations` | re-implements the retention check G6 that `context-trace` has as `PositionedGraph::validate_retention` (`committed/graph.rs:133`, test builds only) | two implementations of one invariant | **move:** `context-trace` gets a release-build `retention_violations(inputs) -> Vec<VertexIndex>`, and `validate_retention` uses it; `validate` calls it. |
| S4 | `ops/text.rs`: `read_range` | reads a char range of a vertex by descending through covering occurrences | duplicates `Navigate::read_interval` (`context-trace/src/positioned/store/navigate.rs`), whose `read_into` scans occurrences from the first one | **move:** one range read in `context-trace` (the covering descent, which is cheaper for ranges far from the start), used by `read_interval`, `string_repr` and `context-api` |
| S5 | `ops/read.rs`: `copy` (dry-run reads) | clones the whole graph (about 300 MB for `test`) for each `read --dry-run` | expensive work in the transport | **remove** `dry_run` from `read` (CLI `--dry-run`, MCP, HTTP, `ReadReport::dry_run`) until `context-read` can run a read whose staged overlay is discarded |
| S6 | `ops/render.rs`: `subgraph` | breadth-first walk over stored children from a root, down to `depth`, bounded by the render gate | a bounded walk of stored edges for display | **keep** |

Kept as they are, since they delegate to the algorithmic crates or only
read stored data:

- `search::find`: atom lookups and `find_ancestor`;
- `path_info`: converts the search response;
- `info::parents` and `vertex`: a vertex's stored parents and composition;
- `text::resolve_vertex`: `find_ancestor`;
- `export` and `import`: the `context-trace` interchange format, and
  `find_ancestor` for the corpus texts;
- `read_items`: `context_read::read_observed`.

### 6.2 Usability fixes

These cover formatting and parsing only.

| # | Problem | Where | Fix |
|---|---|---|---|
| U1 | No way to print a vertex's full text; labels are cut at 80 chars (`ops/text.rs:29`) | `Limits`, CLI, MCP | Arguments on the commands that show vertices, no new command: `--label-width full` (MCP `"full"`); `vertex --span A..B` reads chars `A..B` of the vertex (`Limits::span`, through the read of S4); `inputs` gets `--label-width` and returns each input's vertex as a `TokenInfo`. Output stays bounded by the MCP `--max-output`. |
| U2 | Shell: in `vertex g #36` the `#36` is dropped, because `shell_words::split` (`context-cli/src/shell.rs:401`) treats a word starting with `#` as a comment. With a default graph the retry then runs `vertex g g`. | `shell.rs` | The shell keeps POSIX quoting and escapes, but a `#` starts a comment only at the start of a line. A line starts with a command name, so comments and vertex references cannot collide. In bash, where the shell's rule applies, a missing `<VERTEX>` gets the hint to quote it: `'#36'`. |
| U3 | `show --depth` lists the composites it stopped at under "Atoms:" | `context-api/src/ascii_graph.rs:74` | "Leaves (not expanded):" when depth-limited. |
| U4 | `vertex` shows overlapping children without explanation | CLI output | A header line: "composition: N children (overlapping cover)". |
| U5 | Each one-shot command pays the 2.2 s load | CLI | With `--daemon off`, print one stderr hint when the load takes more than 1 s: "graph loaded in 2.2 s; `--daemon start` keeps it loaded". |
| U6 | Outdated `context-mcp` README, `05_MCP.md` §5.3 | docs | Describe the daemon, the `--daemon` modes, the error instructions, the `.mcp.json` setup, and the removed commands. |

## 7. Tasks

| Id | Task | Depends on | Main files |
|---|---|---|---|
| D1 | Protocol types: `Control` requests and replies (including `listen`/`unlisten`), `tenant_id` on `Request`, lease and status types, `wait`/`wait_end`/`graph_busy` events, `DaemonUnavailable`/`DaemonIncompatible` errors and `hints`, `eta_ms` on `Busy`/`Locked`/`Closed`; regenerate the TypeScript bindings | — | `context-api/src/command.rs` (or a new `control.rs`), `types/`, `packages/context-types` |
| D2 | Session support: per-graph lease table (shared/exclusive, holders, TTL), writers that queue with an optional `wait_ms`, `close` that releases the file lock, idle unload; wait estimates from read progress and measured load, save and read rates (§5.8); lock holder pid from `/proc/locks` | D1 | `context-api/src/session.rs`, `store/mod.rs` |
| D3 | Daemon: `run_daemon` library function, `.daemon.lock`, derived socket path (and the `$XDG_RUNTIME_DIR` alternative), socket permissions and peer uid checks, stale socket removal, no `allow_fs` in the daemon, random tenant secrets, per-tenant write queue limit, log without input text, tenant registry with WS heartbeat, control routes, wait events and `graph_busy` broadcast, idle timers, idle exit, shutdown; socket listener with admin scope; remove per-graph discovery files | D2 | `context-http/src/{state,routes,ws,lib}.rs`, `context-cli/src/daemon.rs` |
| D3b | One server per store: public TCP listener with client scope, `listen`/`unlisten`, `serve`/`context-http` as a foreground persistent daemon or attached to a running one, per-daemon save policy through `configure`; token required on every public listener (generated when missing), WebSocket token in `Sec-WebSocket-Protocol`, admin controls and log tail only on the socket | D3 | `context-http/src/{lib,args,routes,state}.rs`, `context-cli/src/serve.rs` |
| D4 | One connection path (§5.9): `context_api::connect` with `DaemonMode` and `lifetime`; HTTP and WebSocket client over the Unix socket (`ureq` 2 has no socket transport: upgrade to `ureq` 3 with a custom transport, or a minimal HTTP/1.1 exchange; `tungstenite` runs over any stream); start lock, spawning `current_exe`, detached stdio, `hello` wait; version and protocol check; error hints; `daemon run` in both binaries; socket owner and peer uid check, cleared spawn environment; CLI `--daemon` option (replacing `--local`), retirement of per-graph discovery, `daemon`/`lease`/`release`/`close` subcommands, shell commands; shared progress and wait rendering; front-end guard test | D3 | `context-api/src/{client,connect}.rs`, `context-http/src/lib.rs`, `context-cli/src/{backend,args,shell,main,progress}.rs`, `context-mcp/src/main.rs` |
| D5 | MCP as a tenant through `connect`: `--daemon off|connect|start` (default `start`), lazy connection per tool call with wait progress, `hello` and implicit leases, `context_daemon`/`open`/`close` tools, error results with hints, client-side `files`, read progress through tenant events, retry policy, `.mcp.json` | D4 | `context-mcp/src/{lib,main,server,params}.rs`, `context-cli/src/mcp.rs`, `.mcp.json` |
| D6 | `--daemon off` hardening: idle eviction in `Session` lease mode; `--wait` polling on a file lock held by another process, reporting the holder pid | D2 | `session.rs`, `store/mod.rs` |
| S | Scope cleanup S1–S5: remove the `contexts`/`occurrences` views, `stats` and `--dry-run` with their options, types, tests and docs; move the retention check and the range read into `context-trace`; regenerate the bindings | — | `context-api/src/{ops,types,session}.rs`, `context-api/tests/acceptance`, `context-trace/src/positioned/{committed/graph,store/navigate}.rs`, CLI, MCP, HTTP, `packages/context-types` |
| U | Usability fixes U1–U5 | S (U1 uses the read of S4); U5 after D4 | see §6.2 |
| DOC | U6, and update `05_MCP.md` and `04_CLIENT_SHELL.md` | D5 | READMEs, plan files |

## 8. Verification

| Task | Tests and checks |
|---|---|
| D1 | Serde round-trip tests for every control request and reply, event and error; the bindings change only by additions (`git diff packages/context-types`). |
| D2 | Session unit tests:<br>• two shared holders query concurrently while a read runs (a query returns before the read ends);<br>• a second read queues and succeeds, and receives `wait` events whose `eta_ms` follows the running read's progress ETA (within its tolerance) and which end with `wait_end`;<br>• a third read reports `position: 2` and an estimate at least the second's;<br>• `Busy` for a non-holder while another tenant holds an exclusive lease, with the holder and an estimate, and success after `release`;<br>• an exclusive lease expires after a shortened `exclusive-idle`, and `close {force}` before that time is refused;<br>• an implicit lease expires after `lease-idle` and the graph unloads, while a pinned lease keeps it loaded;<br>• a long-running request keeps its lease alive;<br>• `close` lets running requests finish, gives queued writers `Closed`, and releases the file lock, so a fresh `GraphStore::open(Exclusive)` succeeds;<br>• an expired heartbeat releases a tenant's leases;<br>• a graph locked by another process gives `Locked` with that process's pid (Linux). |
| D3 | `context-http` integration tests (pattern of `tests/lock_and_discovery.rs`):<br>• only one daemon per store when two are started at once;<br>• the socket is created with mode 0600, and removed on exit; no other file than `.daemon.lock`, `.daemon.sock` and `.daemon.log` is written to the store;<br>• a stale socket (daemon killed with SIGKILL) is replaced by the next daemon;<br>• a store path longer than 108 bytes uses the `$XDG_RUNTIME_DIR` socket;<br>• a dropped WebSocket releases its tenant's leases;<br>• `status` lists tenants, leases, loaded graphs and queues with estimates;<br>• a tenant leasing a graph receives `graph_busy` when another tenant's read starts;<br>• idle exit saves and removes the socket;<br>• `shutdown` is refused while others hold leases, unless forced;<br>• no `<graph>.ctx.server.json` is written;<br>• a connection from another uid is refused (test with a forged peer-uid check hook); a socket directory writable by others makes the daemon refuse to start;<br>• `Input::File` and path graph references sent to the daemon are refused;<br>• a tenant cannot release or close with another tenant's public id;<br>• the fifth queued write of one tenant gets `Busy`;<br>• `.daemon.log` after a read contains neither the input text nor a token. |
| D3b | • `serve` on a store whose daemon is running starts no second process, and the public listener answers with the client token;<br>• the client token cannot call `shutdown`, `configure` or `listen` (403), while the socket can;<br>• an anonymous `curl` search (TCP and `--unix-socket`) works and takes no lasting lease;<br>• an anonymous request cannot take an exclusive lease;<br>• a read through MCP produces `graph_changed` on a viewer's WebSocket opened through the public listener;<br>• `serve` does not exit when idle; after `unlisten` the daemon falls back to the normal idle exit;<br>• `serve --http 127.0.0.1:0` without `--token` prints a generated token and refuses requests without it;<br>• a WebSocket authenticates through `Sec-WebSocket-Protocol`;<br>• the client scope gets no log tail in error hints. |
| D4 | CLI tests:<br>• a one-shot command on a cold store runs in process and leaves no daemon process;<br>• with a daemon running, a one-shot command without `--daemon` still runs in process (and gets `Locked` with the hints if the daemon holds the graph): routing depends only on flags;<br>• `--daemon connect` on a cold store fails with `DaemonUnavailable`, exit status non-zero, the hints on stderr, and no process started;<br>• `--daemon start` on a cold store starts one daemon, and a second command with `--daemon connect` finishes without a local load (on `test`, well under the 2.2 s load time);<br>• a daemon that cannot start (for example a store directory without write permission) gives `DaemonUnavailable` with the log tail and hints, and nothing runs in process;<br>• a protocol mismatch with a busy daemon gives `DaemonIncompatible` with hints; with an idle daemon in mode `start` it is replaced;<br>• a queued `--daemon connect` read prints the wait line with an estimate;<br>• the guard test: no front end constructs `Session` or `RemoteBackend` outside `connect`;<br>• a socket owned by another uid is refused by the client before any request;<br>• the spawned daemon's environment (`/proc/<pid>/environ`) contains only the allowed variables. |
| D5 | MCP tests (`context-mcp/tests/tools.rs`, raw JSON-RPC client):<br>• starting an MCP server starts no daemon;<br>• the first graph tool call starts it and sends progress;<br>• `context_daemon {status}` on a cold store reports `running: false` without starting one;<br>• killing the daemon between calls: the next call starts a new one and registers again;<br>• two MCP servers making their first call at the same moment start one daemon;<br>• the spawned daemon writes nothing to the MCP stdout (the JSON-RPC stream stays valid) and survives the MCP process's exit;<br>• two MCP servers share one daemon, and a read through A is visible to B without a reload;<br>• A's read progress reaches only A; B's read queued behind it reports progress with a wait estimate;<br>• `files` inputs outside the MCP server's `--allow-fs` are refused by the MCP server, even if the daemon was started with a wider one;<br>• with a daemon that cannot start, the tool call returns `isError` with the hints, the MCP server keeps serving, and no graph is loaded in the MCP process;<br>• `--daemon connect` without a daemon returns `isError` and starts nothing;<br>• ending A's stdio releases its leases;<br>• `--daemon off` runs the existing lease-mode tests. |
| D6 | The existing `leased_sessions_share_graphs` test, plus eviction tests, and `--wait` on a file locked by another process (it reports the pid and succeeds after the lock is released). |
| S | • `cargo test -p context-api` (acceptance suite without the removed views) and `-p context-trace`;<br>• `retention_violations` agrees with `validate_retention` on the oracle fixtures, and `validate` on `test` reports the same result as before;<br>• the shared range read equals `string_repr` slices for every vertex of the oracle fixtures (all ranges for small vertices, random ranges for large ones), and a Criterion or `read_scaling` comparison shows it is not slower than either old implementation;<br>• `search --view occurrences`, `stats` and `read --dry-run` are rejected as unknown by the CLI, MCP (schema) and HTTP;<br>• `git diff packages/context-types` removes only the listed types and fields;<br>• no remaining reference: `grep -rn "max_visited\|OccurrenceList\|GraphStats\|dry_run" context-api/src tools/*/*/src` is empty. |
| U | Unit and snapshot tests per fix; `vertex g '#3' --label-width full` prints the whole text; `vertex --span` equals the slice of the full text; `inputs --label-width full --limit 1` equals the first file; the shell line `vertex g #3` resolves `#3`, with and without a default graph; `# comment` lines are skipped. |
| Manual run on `test` | Three VS Code chat sessions use `test`: one daemon at about 300 MB plus MCP clients of a few MB each (`ps -o rss`). A read in one chat does not block searches in another, and none of them reloads. `context-cli daemon status` shows the tenants and leases. A read started in one chat while another chat's read runs shows "queued behind read … (~N s)" in its progress, and the estimate is within the read progress tolerance. Closing the graph from the shell unloads it, and the next search loads it again. |
| all | `cargo test -p context-api -p context-cli -p context-mcp -p context-http`; `cargo build --workspace --all-targets --exclude context-editor-kernel --exclude sandbox-app`. |

## 9. Results

(to be filled during implementation)
