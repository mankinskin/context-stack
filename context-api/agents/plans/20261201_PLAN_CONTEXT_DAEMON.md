# Plan: multi-tenant graph daemon and usable transports

**Date:** 2026-12-01 · **Status:** 📋 ready ·
**Scope:** transports only: `context-api` (session, store, client,
protocol types), `tools/http/context-http`, `tools/cli/context-cli`,
`tools/mcp/context-mcp`, `packages/context-types` (generated bindings).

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
3. **The transports are easier to use**: bounded and readable output,
   correct reporting of budget limits, and shell quoting that works.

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

### 5.1 Process and discovery

- **One daemon per store directory:** `context-cli daemon run --store DIR`.
  It is the existing HTTP server plus a tenant and lease layer, so `serve`
  and the daemon share one code base. `serve` stays as the foreground
  variant.
- **Single instance:** the daemon holds an exclusive flock on
  `<store>/.daemon.lock` for its whole life.
- **Discovery:** `<store>/.daemon.json` (mode 0600) holds `url`, `pid`,
  `token`, `version`, `build_id` and `started_at`.
  - Clients read it, check `/v1/health` (with a timeout), and compare
    `version` and `build_id`.
  - The per-graph `<graph>.ctx.server.json` files stay for `serve` and for
    backward compatibility.
- **Auto-start** (shared helper `ensure_daemon(store)` in
  `context-api/src/client.rs`, used by the CLI, the shell and MCP):
  - Steps: read `.daemon.json`; check `/v1/health`; if there is no live
    daemon, take `<store>/.daemon.start.lock`, check again, spawn, and wait
    for the health check (default 10 s). Several clients starting at once
    spawn exactly one daemon.
  - **What is spawned:** the calling binary itself
    (`std::env::current_exe() daemon run --store …`). Both `context-cli` and
    `context-mcp` get a `daemon run` subcommand backed by one library
    function in `context-http`. This works when only `context-mcp` is
    installed, and the daemon has the caller's version.
  - **Detached:** `setsid`, and **stdin, stdout and stderr redirected** to
    `/dev/null` and `<store>/.daemon.log`. An MCP process's stdout is its
    JSON-RPC channel and must never reach the daemon. The daemon outlives
    the client that started it (VS Code may kill the MCP process group).
  - **Configuration:** the daemon gets only store-level settings: store,
    loopback address, token, render and visit caps, timeouts. Permissions
    for each client are not daemon settings (§5.5).
- **Version mismatch** (for example after `cargo install`): if the running
  daemon is idle (no loaded graphs and no running requests; connected
  tenants register again), the client asks it to shut down and starts the
  new binary. Otherwise the client uses it if the protocol is compatible,
  and warns once.
- **Network access:** loopback only, with the token always required. Unix
  domain sockets are an optional later step.
- **Exit:** the daemon exits after `--idle-exit` (default 15 min) with
  **no loaded graphs and no running requests**. Connected but idle tenants
  do not keep it alive, because clients start it again on demand (§5.5).
  It saves dirty graphs first, then removes its discovery file. Connected
  tenants see the connection close and register again on their next call.

### 5.2 Tenants

- A tenant is one client connection with an identity: `POST /v1/tenants`
  with `{name, kind: mcp|cli|shell|viewer, pid}` returns a `tenant_id`.
- The tenant keeps a WebSocket (`/v1/ws?tenant=…`) open as its heartbeat.
  When it closes, or when no heartbeat arrives within the lease TTL
  (default 60 s), the daemon releases all of the tenant's leases.
- One-shot CLI commands need no registration. Each request gets an
  implicit shared lease for its own duration.
- Every request carries `tenant_id` (an additive optional field of
  `Request`). Events about a request go to its tenant. `graph_changed` and
  `saved` events go to all tenants that lease the graph.

### 5.3 Leases and graph residency

| Lease | Grants | Others meanwhile |
|---|---|---|
| `shared` (default) | queries, and reads that queue on the graph's writer slot | other shared tenants query concurrently; their reads queue (no `Locked` error) |
| `exclusive` | everything, including `close`, `delete` and `import --overwrite`; reads without queuing behind others | requests get `Busy { holder, since }`, or wait up to `wait` if the request asks to |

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
  no other process can write behind its back. A one-shot CLI command with
  `--local` gets `Locked`, with the daemon's URL as a hint (the existing
  behaviour of `serve`).
- **Unloading:** when the last lease is gone and the graph has been unused
  for `--graph-idle` (default 10 min), the daemon saves the graph if it is
  dirty, unloads it, and releases the file lock.
- **Closing:** an exclusive holder (or the only shared holder) can
  `close {save}`. The daemon saves, unloads, and releases the file lock and
  the lease right away, for example before an external tool rewrites the
  file. Requests already running finish first. Queued writers and new
  requests during the close get `Closed`. Their tenants' next request
  loads the graph again.
- **Graph held elsewhere:** if `context-cli serve` or a `--local` process
  holds the file lock, loading fails with `Locked`. The error includes that
  holder's per-graph discovery URL, so clients can route that graph to it
  (the existing `client::discover`).
- **Saving:** the daemon saves after every read by default (`on-read`), so
  a crash loses nothing that a tenant saw as committed. `interval` and
  `manual` stay available for interactive use.
- **Lease mode in `Session`** (`ff1f127`) stays for `--local` MCP, as a
  fallback when no daemon can be started. It gets an idle eviction (D6).

### 5.4 Control commands

These are a new request family `Control`, separate from graph `Command`s.
They are additive, and the data model does not change.

| Control | Effect |
|---|---|
| `hello {name, kind, pid, protocol}` → `{tenant_id, daemon: {version, build_id, protocol}}` | register a tenant; an unsupported `protocol` gets `Incompatible` (the client falls back, §5.5) |
| `lease {graph, mode: shared\|exclusive, wait_ms?}` | take or upgrade a lease; loads the graph |
| `release {graph}` | give up a lease (the graph stays loaded until it is idle) |
| `load {graph}` | preload without a lease (warm-up) |
| `close {graph, save: true}` | save, unload, and drop the file lock and all leases; needs an exclusive lease, or no other holders |
| `status` | daemon: version, uptime, tenants, and per graph: loaded, memory estimate (file size and vertex count), leases and holders, idle time, writer queue length |
| `shutdown {force?}` | refused while other tenants hold leases, unless `force` |
| `configure {graph_idle?, idle_exit?}` | runtime timeouts |

CLI: `context-cli daemon start|stop|status|run`, and
`context-cli lease|release|close` against the daemon. Shell: `:status`,
`:lease g exclusive`, `:release g`, `:close g`.

MCP tools:

| Tool | Effect |
|---|---|
| `context_daemon` `{action: status\|start\|stop}` | `status` never starts a daemon; it reports `running: false` and the store path. `start` runs `ensure_daemon`. `stop` sends `shutdown` without `force`, so it is refused while other tenants hold leases. |
| `context_open_graph` `{graph, mode?, ttl?}` | pinned lease; loads the graph |
| `context_close_graph` `{graph, unload?}` | release; with an exclusive lease and `unload`, close the graph |

An MCP server registers as a tenant on its first graph tool call, not when
it starts (§5.5).

### 5.5 MCP as a client

- **Modes:** `context-mcp --daemon auto|required|off`.
  - `auto` is the default (and goes into `.mcp.json`).
  - `off` keeps today's in-process lease mode.
  - `--server URL` stays an explicit proxy.
- **Starting the daemon from tool calls:**
  - The MCP process does nothing at startup; VS Code starts MCP servers
    for chats that may never use a graph.
  - **Before every graph tool call**, it runs `ensure_daemon`: reuse the
    known connection, or discover the daemon, or start it, then `hello`.
    Every later call after a daemon exit or crash restarts it the same
    way. There is no "restart once" limit; failed start attempts are
    spaced at least 2 s apart.
  - While the daemon starts and loads the graph, the tool call sends MCP
    progress ("starting daemon", "loading graph test (19 MB)").
- **Daemon restarted:** the old `tenant_id` is unknown to the new daemon.
  The client sends `hello` again transparently and takes its implicit
  leases again on use. Pinned leases are lost, and the next tool result
  says so.
- **Retries:** after a connection failure, queries are retried once after
  the restart. Reads are not retried, because they may have been committed
  and saved; the error says to check `inputs`.
- **Start failure** (no daemon within the timeout, or a protocol version
  the client does not support):
  - `auto` falls back to in-process lease mode for this call and later
    ones, and the tool result carries a warning, so the agent knows it now
    has a private copy;
  - `required` returns an error.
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
- **The process stays small:** a few MB; it holds no graph.

### 5.6 CLI and HTTP transports: one server per store

**Decision:** the daemon *is* the HTTP server. `context-http`,
`context-cli serve` and the auto-started daemon become one process type
with one `Session`, one lease table and one event bus per store. They
differ only in how they were started and in which listeners they open.

Why not run a separate HTTP server next to the daemon:

- Two processes holding the same store would fight over the graph file
  locks. That is P4 today: `serve` holds a graph and MCP writes fail.
- Two copies in memory, and reloads after every save.
- The viewer could not see MCP reads live, because events come from the
  process that runs the read.

**Process roles**

| Started by | Lifetime | Listeners |
|---|---|---|
| a client (`ensure_daemon`: MCP, shell, `context-cli daemon start`) | exits when idle (§5.1) | the internal loopback listener only: an ephemeral port, with the **admin token** from `.daemon.json` (0600) |
| the user: `context-cli serve [--http ADDR] [--token T] [--save …] [--persistent]` / `context-http` | foreground; never exits when idle with `--persistent` (the default for `serve`) | internal listener, plus a **public listener** on `ADDR` with the **client token** `T` (required when not loopback) and the existing origin guard and CORS |

- **`serve` on a store whose daemon is already running** does not start a
  second process. It sends the control `listen {addr, token, cors}`, so the
  running daemon opens the public listener, and it sets `persistent`.
  `--foreground` stays attached and streams the daemon's log until
  Ctrl-C, then sends `unlisten`. If the running daemon's version or
  protocol does not match and it is busy, `serve` refuses and prints the
  holder (pid, url).
- **`serve` on a store with no daemon** starts the daemon in the
  foreground, writes `.daemon.json`, and opens both listeners.
- **The same router serves both listeners.** Scopes:
  - **admin:** the internal token. All graph commands and all controls,
    including `shutdown`, `configure`, `listen` and `unlisten`.
  - **client:** the public token. Graph commands, `hello`, `lease`,
    `release`, `close` (lease rules apply) and `status`, but not the
    daemon-wide controls.
- **The save policy is per daemon** (`--save`). An auto-started daemon
  uses `on-read`. `serve --save interval=30s` on a running daemon changes
  it through `configure`, which needs the admin token: `serve` reads it
  from `.daemon.json` as the same user.

**HTTP clients**

- The wire protocol stays as it is: `/v1/execute`, the REST routes, and
  `/v1/ws` events. New routes are added for the controls: `/v1/hello`,
  `/v1/leases`, `/v1/graphs/{g}/close`, `/v1/status`, and admin
  `/v1/daemon/{shutdown,configure,listen}`. All of them are also
  reachable as `Control` requests through `/v1/execute`.
- **Anonymous clients** (plain `curl`, or a request without `tenant_id`):
  each request gets an implicit shared lease for its own duration. They
  cannot take exclusive or pinned leases, because those need a tenant with
  a heartbeat.
- **The viewer** registers as tenant kind `viewer` and subscribes to the
  events of the graphs it shows. It sees MCP and CLI reads live.
- **Later:** an MCP streamable-HTTP endpoint (`/v1/mcp`) on the same
  router lets remote agents use the daemon without a stdio process. It is
  not part of this plan's gate.

**CLI routing** (`context-cli/src/backend.rs`)

| Invocation | Behaviour |
|---|---|
| one-shot command, daemon running | always routed to the daemon (any graph, loaded or not), so access stays coordinated and the graph stays cached for the next command |
| one-shot command, no daemon | runs locally as today, and **does not** start a daemon (scripts and CI should not leave background processes). `--daemon start` or `CONTEXT_DAEMON=auto` starts one. Prints the hint from U7 when the load takes more than 1 s. |
| `--local` | runs locally. If the daemon holds the graph, the command gets `Locked` with the URL and the hint `context-cli close <g>` |
| `--server URL` | an explicit remote target (another machine, or a non-default token), as today. It can use controls with the client scope. |
| `shell` | registers as a tenant (kind `shell`), starts the daemon if needed, and shows the daemon's events |
| `context-cli daemon start\|stop\|status\|listen\|unlisten`, `lease`/`release`/`close` | controls on the store's daemon |

**Per-graph discovery files** (`<graph>.ctx.server.json`): the daemon
keeps writing them for loaded graphs (the existing `sync_discovery`), so
older CLIs still find it. New clients use only `.daemon.json`. The
per-graph files are removed in a later plan.

### 5.7 Rejected alternatives

| Alternative | Why not |
|---|---|
| Keep each process's own copy, plus idle eviction only | still N copies and full reloads after every save (P1, P2) |
| mmap'd shared snapshots | needs a new file format, which is a data-model change |
| MCP streamable HTTP endpoint only (`/v1/mcp`) | agent hosts start stdio servers and cannot start the daemon. It can be added to the daemon later as an extra endpoint. |
| A separate HTTP server process next to the daemon | two holders of one store: file-lock conflicts, two copies in memory, and events split between processes (§5.6) |

## 6. Transport usability fixes

These cover formatting, reporting and parsing only, with no new
computation.

| # | Problem | Where | Fix |
|---|---|---|---|
| U1 | `stats` prints about 1,800 histogram rows (16 KB) | `context-api/src/ops/info.rs:57`; CLI and MCP output | Group the already computed maps into power-of-two ranges for text and MCP output (`1`, `2–3`, `4–7`, …). The exact maps stay available in JSON with `--detail`. |
| U2 | When the budget is hit, "at least N" uses N = items shown | `ops/search.rs:431` (`total: None`), `context-cli/src/output/search.rs:170` | Return the number of offsets already found as `total_lower_bound`, and print "at least 9,812 occurrences (work budget hit; raise with --max-visited)". Expose the existing `Limits::max_visited` in the CLI and MCP, capped by the session's `max_visited_cap`. |
| U3 | No way to print a vertex's or an input's full text; labels are cut at 80 chars (`ops/text.rs:29`) | CLI, MCP | A `text` command and MCP tool `context_text`: the text of `#index`, or of an input with an optional line range or offset and length. Cost O(chars returned), bounded by `--max-output`. |
| U4 | Shell: `vertex g #36` loses the argument, because `shell_words` treats a `#` that starts a word as a comment (`context-cli/src/shell.rs:401`). In bash, `#36` needs quoting. | shell, `VertexRef` parsing | Comments only at the start of a line (as at `shell.rs:398`). Also accept `@36` as an index reference. |
| U5 | `show --depth` lists the composites it stopped at under "Atoms:" | `context-api/src/ascii_graph.rs:74` | "Leaves (not expanded):" when depth-limited. |
| U6 | `vertex` shows overlapping children without explanation | CLI output | A header line: "composition: N children (overlapping cover)". |
| U7 | Each one-shot command pays the 2.2 s load | CLI | Auto-route to the daemon (5.1). Without a daemon, print one stderr hint when the load takes more than 1 s. |
| U8 | Outdated `context-mcp` README, `05_MCP.md` §5.3 | docs | Describe the daemon, lease mode as the fallback, and the `.mcp.json` setup. |

## 7. Tasks

| Id | Task | Depends on | Main files |
|---|---|---|---|
| D1 | Protocol types: `Control` requests and replies, `tenant_id` on `Request`, lease and status types; regenerate the TypeScript bindings | — | `context-api/src/command.rs` (or a new `control.rs`), `types/`, `packages/context-types` |
| D2 | Session support: per-graph lease table (shared/exclusive, holders, TTL), writers that queue with an optional `wait`, `close` that releases the file lock, idle unload | D1 | `context-api/src/session.rs`, `store/mod.rs` |
| D3 | Daemon: `.daemon.lock`/`.daemon.json`, tenant registry with WS heartbeat, control routes, idle timers, idle exit, shutdown; internal listener with admin scope | D2 | `context-http/src/{state,routes,ws,lib}.rs`, `context-cli/src/{serve,daemon}.rs` |
| D3b | One server per store: public listener with client scope, the `listen`/`unlisten` control, `serve`/`context-http` as a foreground or persistent daemon (attaching to a running one), per-daemon save policy through `configure` | D3 | `context-http/src/{lib,args,routes,state}.rs`, `context-cli/src/serve.rs` |
| D4 | Clients: store-level discovery; `ensure_daemon` (start lock, spawning `current_exe`, detached stdio, health wait); version check; `RemoteBackend` control calls; `daemon run` subcommand in both binaries; CLI `daemon` / `lease` / `release` / `close` subcommands; shell commands | D3 | `context-api/src/client.rs`, `context-http/src/lib.rs`, `context-cli/src/{backend,args,shell,main}.rs`, `context-mcp/src/main.rs` |
| D5 | MCP as a tenant: `--daemon auto|required|off`, lazy `ensure_daemon` per tool call with start progress, `hello` and implicit leases, `context_daemon`/`open`/`close` tools, client-side `files`, progress through tenant events, retry policy, `.mcp.json` | D4 | `context-mcp/src/{lib,main,server,params}.rs`, `context-cli/src/mcp.rs`, `.mcp.json` |
| D6 | Fallback hardening: idle eviction and lock waiting in `Session` lease mode | D2 | `session.rs` |
| U | Usability fixes U1–U7 | — (U7 routing after D4) | see §6 |
| DOC | U8, and update `05_MCP.md` and `04_CLIENT_SHELL.md` | D5 | READMEs, plan files |

## 8. Verification

| Task | Tests and checks |
|---|---|
| D1 | Serde round-trip tests for every control request and reply; the bindings change only by additions (`git diff packages/context-types`). |
| D2 | Session unit tests:<br>• two shared holders query concurrently while a read runs (a query returns before the read ends);<br>• a second read queues and succeeds;<br>• `Busy` for a non-holder while another tenant holds an exclusive lease, and success after `release`;<br>• an exclusive lease expires after a shortened `exclusive-idle`, and `close {force}` before that time is refused;<br>• an implicit lease expires after `lease-idle` and the graph unloads, while a pinned lease keeps it loaded;<br>• a long-running request keeps its lease alive;<br>• `close` lets running requests finish, gives queued writers `Closed`, and releases the file lock, so a fresh `GraphStore::open(Exclusive)` succeeds;<br>• an expired heartbeat releases a tenant's leases. |
| D3 | `context-http` integration tests (pattern of `tests/lock_and_discovery.rs`):<br>• only one daemon per store when two are started at once;<br>• `.daemon.json` is written and removed;<br>• a dropped WebSocket releases its tenant's leases;<br>• `status` lists tenants, leases and loaded graphs;<br>• idle exit saves and removes discovery;<br>• `shutdown` is refused while others hold leases, unless forced. |
| D3b | • `serve` on a store whose daemon is running starts no second process, and the public listener answers with the client token;<br>• the client token cannot call `shutdown`, `configure` or `listen` (403), while the admin token can;<br>• an anonymous `curl` search works and takes no lasting lease;<br>• an anonymous request cannot take an exclusive lease;<br>• a read through MCP produces `graph_changed` on a viewer's WebSocket opened through the public listener;<br>• `serve --persistent` does not exit when idle, and after `unlisten` the daemon falls back to the normal idle exit;<br>• a non-loopback `--http` without a token is refused (existing check). |
| D4 | CLI tests:<br>• auto-start from a cold store with `--daemon start`; a plain one-shot command on a cold store runs locally and leaves no daemon process;<br>• with a daemon running, one-shot commands are routed to it for loaded and unloaded graphs, and finish without a local load (on `test`, well under the 2.2 s load time);<br>• a stale `.daemon.json` (dead pid) is replaced;<br>• a version mismatch with an idle daemon restarts it;<br>• `--local` against a loaded graph gets `Locked` with the URL and the `close` hint;<br>• an older client that uses only per-graph discovery still finds the daemon. |
| D5 | MCP tests (`context-mcp/tests/tools.rs`, raw JSON-RPC client):<br>• starting an MCP server starts no daemon;<br>• the first graph tool call starts it and sends progress;<br>• `context_daemon {status}` on a cold store reports `running: false` without starting one;<br>• killing the daemon between calls: the next call starts a new one and registers again;<br>• two MCP servers making their first call at the same moment start one daemon;<br>• the spawned daemon writes nothing to the MCP stdout (the JSON-RPC stream stays valid) and survives the MCP process's exit;<br>• two MCP servers share one daemon, and a read through A is visible to B without a reload;<br>• A's read progress reaches only A;<br>• `files` inputs outside the MCP server's `--allow-fs` are refused by the MCP server, even if the daemon was started with a wider one;<br>• `required` with a daemon that cannot start returns an error, and `auto` falls back with a warning;<br>• ending A's stdio releases its leases;<br>• `--daemon off` runs the existing lease-mode tests. |
| D6 | The existing `leased_sessions_share_graphs` test, plus eviction and lock-wait tests. |
| U | Unit and snapshot tests per fix; `context-cli --format json stats test` without `--detail` ≤ 2 KB; `vertex g #3` in the shell resolves `#3`; `@3` equals `#3`; `text` of an input equals the file (and its lines, for line ranges). |
| Manual run on `test` | Three VS Code chat sessions use `test`: one daemon at about 300 MB plus MCP clients of a few MB each (`ps -o rss`). A read in one chat does not block searches in another, and none of them reloads. `context-cli daemon status` shows the tenants and leases. Closing the graph from the shell unloads it, and the next search loads it again. |
| all | `cargo test -p context-api -p context-cli -p context-mcp -p context-http`; `cargo build --workspace --all-targets --exclude context-editor-kernel --exclude sandbox-app`. |

## 9. Results

(to be filled during implementation)
