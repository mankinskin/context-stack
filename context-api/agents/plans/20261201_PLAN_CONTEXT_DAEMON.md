# Plan: multi-tenant graph daemon and usable transports

**Date:** 2026-12-01 · **Status:** ✅ done (2026-12-03, §10); manual check (§9) run 2026-12-07: three findings (M1–M3), continued in [20261207_PLAN_DAEMON_REDESIGN](20261207_PLAN_DAEMON_REDESIGN/README.md); in-process mode (`off`/`auto`) and the CLI-hosted daemon are removed there ·
**Builds on:** [20261202_PLAN_TRANSPORT_SCOPE](20261202_PLAN_TRANSPORT_SCOPE.md)
(done: transport-side graph algorithms removed, shell fixed) ·
**Scope:** transports only: `context-api` (session, store, client,
protocol types), `tools/http/context-http`, `tools/cli/context-cli`,
`tools/mcp/context-mcp` (a client only; its tool handlers are also hosted
by the daemon's `/v1/mcp`),
`packages/context-types` (generated bindings).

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
   and a future viewer (it has no client yet; the protocol supports it as
   tenant kind `viewer`). Tenants send graph commands and **control
   commands** (load, lease, close, status). The daemon holds a graph while
   it is leased or in use, and drops it after a period of inactivity. A
   tenant can close a graph under an exclusive lease.
2. **MCP servers become thin clients** of the daemon. They share the loaded
   graph safely instead of each loading their own copy.
3. **One connection path:** every front end obtains its backend through
   `context_api::connect`, and the backend depends only on its flags and
   on whether the store's daemon runs (§5.7, §5.9).
4. **Remote clients with their own credentials:** per-client tokens on
   public listeners, and MCP over streamable HTTP (`/v1/mcp`) served by
   the daemon (§5.6).

## 2. Evidence

Measured on the `test` graph (`context-cli create test --recursive --file
context-read`) on 2026-12-01:

| Check | Result |
|---|---|
| contents | 2,428 inputs, 3,849,884 chars, 312,469 vertices; `validate` passes; every input's top vertex text is byte-identical to its file |
| memory | the `.ctx` file is 19 MB; **298 MB** of memory after loading |
| load | **2.2 s** per process (each one-shot CLI command, and each MCP reload) |
| MCP processes | 3 `context-mcp` processes alive (one per chat session); the one that used `test` had 286 MB resident |

## 3. What exists

**Commands** (`context-api/src/command.rs`), shared by all tools through
`Session::execute(Request)`:

- lifecycle: `new`, `list`, `info`, `delete`, `save`, `close`;
- mutation: `read`, `create`;
- queries: `search` (views summary, path, parents), `vertex`, `inputs`,
  `validate`, `render`;
- transfer: `export`, `import`.

**Transports:**

| Transport | Today |
|---|---|
| CLI | One-shot commands that open the graph, run, and close it. `shell` reads commands line by line. Client mode: `--server`, or auto-discovery through `<graph>.ctx.server.json` (`context-cli/src/backend.rs:125`, `context-api/src/client.rs:420`). |
| HTTP server | `context-cli serve` / `context-http` (axum): `/v1/execute`, REST routes, `/v1/ws` events, `/v1/health`, bearer token, origin guard. Keeps graphs open with an **exclusive file lock**. Saves on read, on an interval, or manually. Writes per-graph discovery files (`context-http/src/state.rs`, `sync_discovery`). |
| MCP | stdio `context-mcp`, or `context-cli mcp` in process. With `--server URL` it runs as a proxy (`context-cli/src/mcp.rs:33`). `.mcp.json` starts one process per chat session. |

**Concurrency inside one session.** Queries take only the graph's read
lock. A read stages its edits in an overlay and takes the base write lock
only to add an atom or commit (`context-read/src/stage/overlay/handle.rs:84`
and `:139`), so queries keep running during a long read. Writers queue on
the slot mutex (`GraphSlot::open`, `context-api/src/session.rs:126`). One
process holding a graph can therefore serve many tenants without copying
it.

## 4. Current locking (lease mode) and its limits

Long-lived in-process front ends use `SessionConfig::lease`
(`context-api/src/session.rs:92`); MCP turns it on in
`context-mcp/src/lib.rs:81`.

- graphs are loaded without a lock (`GraphStore::load`,
  `store/mod.rs:308`) and cached per process;
- before each query, `Session::refresh` (`session.rs:421`) compares a
  `FileStamp` (length, mtime, inode) and reloads the whole graph if the
  file changed;
- a mutation goes through `Session::writer` (`session.rs:456`): it takes
  the exclusive file lock with `try_lock` (it fails right away with
  `Locked`, `store/mod.rs:210`), reloads a stale graph, runs, always saves,
  and releases the lock.

Several processes can therefore use one graph, and this is correct
(`leased_sessions_share_graphs`), but every process has its own copy:

| # | Problem |
|---|---|
| P1 | One full copy per MCP process, kept for the life of the process: 298 MB per chat session that used `test`. |
| P2 | Any save makes all other copies stale; each process reloads the whole file (2.2 s) on its next query. |
| P3 | Concurrent writers fail immediately with `Locked` instead of queuing. |
| P4 | `05_MCP.md` §5.3 says local MCP auto-discovers a server like the CLI does; this is not implemented. With `serve` running, MCP processes load their own copies and their writes fail. |
| P5 | Nobody can tell a process holding a graph to let it go; the only way is to kill the process. Discovery is per graph and exists only while the graph is open, so a client cannot find a running server before it has loaded something. |
| P6 | The `context-mcp` README says "Graphs stay open (and file-locked)", which matches neither lease mode nor this design. |

## 5. Design: the store daemon

### 5.1 Process and addressing (no state files)

- **One daemon per store directory:** `context-http daemon run --store DIR`
  (or `context-cli daemon run`).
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
- **Protocol version:** `context_api::PROTOCOL_VERSION`, currently `1`. It
  is raised only explicitly, for a larger breaking change of the wire
  protocol. Additive changes (new optional fields, new controls, events
  and error kinds) keep the version. The rule is strict for requests and
  tolerant for what peers receive:
  - **Requests a daemon executes** (`Command` and `Control`) reject unknown
    fields (`deny_unknown_fields`), so an option an older daemon does not
    know is an error and never silently dropped. A client that sends a
    new optional field to an older daemon therefore gets an
    invalid-input error, which the client reports as a version hint
    (§7 D4).
  - **Everything a peer receives** (replies, control replies, events,
    error responses) ignores unknown fields, and unknown event, error
    kind, reply, wait reason and tenant kind variants map to an `Unknown`
    variant (`#[serde(other)]`), so a newer daemon never breaks an older
    client.
- **Diagnostics:** the daemon writes its log to `<store>/.daemon.log`.
  This is output, not configuration; the error instructions (§5.7) point
  to it. `daemon run --foreground` logs to stderr instead.
- **Starting** (in `context_api::connect`, mode `start`, §5.7):
  - Steps: connect to the socket; if that fails, take
    `<store>/.daemon.start.lock`, try again, spawn, and wait until `hello`
    succeeds (default 10 s, reported as a wait with an estimate, §5.8).
    Several clients starting at once spawn exactly one daemon.
  - **What is spawned:** a daemon host binary, `<binary> daemon run --store
    …`. The daemon hosts are `context-http` and `context-cli` (built with
    its `server` feature); both call `context_http::run_daemon` (§5.9).
    `context-mcp` is only a client and contains no daemon. The binary is
    chosen in this order: the calling binary if it is a daemon host; else
    `context-http` in the calling binary's directory; else `context-http`
    on `PATH`. If none is found, the start fails with
    `DaemonUnavailable` and the hint to install `context-http` (or to use
    `--daemon off`). A daemon of another version is handled by the
    version check below.
  - **Detached:** `setsid`, and **stdin, stdout and stderr redirected** to
    `/dev/null` and `.daemon.log`. An MCP process's stdout is its JSON-RPC
    channel and must never reach the daemon. The daemon outlives the
    client that started it (VS Code may kill the MCP process group).
  - **Configuration:** the daemon gets only store-level settings as flags
    (store, caps, timeouts). Permissions for each client are not daemon
    settings (§5.5).
- **Version mismatch** (for example after `cargo install`):
  - same protocol, different `version` or `build_id`: the client uses the
    daemon and reports the difference once, as a note on the first result
    (with additive changes only, this is the normal case);
  - different protocol, daemon idle (no loaded graphs, no running
    requests), mode `start`: the client asks it to shut down and starts the
    daemon host it finds (above);
  - different protocol otherwise (including mode `auto`): the request fails
    with `DaemonIncompatible` and instructions (§5.7).

  While the protocol stays at `1`, the mismatch paths are exercised by a
  test hook that makes the daemon report protocol `2`.
- **Network access:** the socket only. TCP listeners exist only when `serve`
  asks for them (§5.6).
- **Platforms:** Unix sockets on Linux and macOS. On other platforms no
  daemon can run: mode `auto` runs in process, and the modes `connect` and
  `start` return `DaemonUnavailable` with the instruction to use
  `--daemon off` or `serve` (named pipes are a later step).
- **Exit:** the daemon exits after `--idle-exit` (default 15 min) with
  **no loaded graphs and no running requests**. Connected but idle tenants
  do not keep it alive; clients in mode `start` start it again on demand.
  It saves dirty graphs first, then removes the socket. Connected tenants
  see the connection close and register again on their next call.

### 5.2 Tenants

- A tenant is one client connection with an identity: `hello` with
  `{name, kind: mcp|mcp-http|cli|shell|viewer, pid}` returns a
  `tenant_secret` (random, 128 bits) and a short `public_id`.
- **The tenant secret travels only in the `Authorization` header**
  (`Authorization: Bearer <tenant_secret>`), on every request and on the
  WebSocket handshake; browsers, which cannot set headers on a WebSocket,
  send it in `Sec-WebSocket-Protocol`. It never appears in URLs, request
  bodies, logs or `status`, which show the name and `public_id` only. On a
  public listener the secret replaces the client token after `hello` and
  is bound to that token (§5.6): revoking the token ends its tenants.
- **Tenant lifetime (one rule for every tenant kind).** A tenant is alive
  while its **event channel** is open (the WebSocket `/v1/ws`, or for MCP
  over HTTP the session's `GET /v1/mcp` stream), **or** while it sent a
  request within `--lease-idle` (default 10 min). The daemon sends a
  keep-alive on every open channel every 15 s, so a dead connection is
  noticed. When the channel closes, the tenant is not ended at once: it
  falls back to the idle rule, so a client can reconnect its channel.
  When the tenant ends (idle, `DELETE /v1/mcp`, revoked token, daemon
  exit), the daemon releases all of its leases; a later request with its
  secret gets `UnknownTenant` (`404` on `/v1/mcp`), and the client
  registers again (§5.5).
- One-shot CLI commands need no registration. Each request gets an
  implicit shared lease for its own duration.
- The daemon identifies a request's tenant from its header; request
  bodies carry no identity. Events about a request (progress, waits) go
  to its tenant. `graph_changed`, `saved` and `graph_busy` events go to all
  tenants that lease the graph.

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
  `release`, the end of the tenant, or an optional `ttl`, and **only while
  the tenant's event channel is open**. A tenant without an open channel
  gets a lease whose `ttl` is capped at `lease-idle`, and the reply says
  so; otherwise a client that went away would hold the graph.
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
  `--daemon off` on that graph gets `Locked` with instructions (§5.7);
  under the CLI default `auto` it uses the daemon instead.
- **Unloading:** when the last lease is gone and the graph has been unused
  for `--graph-idle` (default 10 min), the daemon saves the graph if it is
  dirty, unloads it, and releases the file lock.
- **Closing:** `close {save}` always runs under an exclusive lease, even
  when only one tenant uses the graph, so that no request can start
  between the last request and the unload. `close` takes that lease
  itself, as one atomic operation: it enters the writer queue as an
  exclusive request (a lease
  upgrade if the caller holds a shared lease, §5.8), waits for the running
  requests to finish, then saves, unloads, and releases the file lock and
  the lease, for example before an external tool rewrites the file.
  Writers queued behind it and new requests during the close get
  `Closed`. Their tenants' next request loads the graph again. If another
  tenant holds an exclusive lease, `close` gets `Busy`, or waits up to
  its `wait_ms`. Because the lease lives only for the duration of the
  `close` request, one-shot and anonymous callers can close too (the only
  exclusive lease they can take, §5.6).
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
| `hello {name, kind, pid, protocol}` → `{tenant_secret, public_id, daemon: {version, build_id, protocol, pid, started_at}}` | register a tenant; an unsupported `protocol` gets `DaemonIncompatible` with instructions (§5.7) |
| `lease {graph, mode: shared\|exclusive, wait_ms?}` | take or upgrade a lease; loads the graph |
| `release {graph}` | give up a lease (the graph stays loaded until it is idle) |
| `load {graph}` | preload without a lease (warm-up) |
| `close {graph, save: true, wait_ms?, force?}` | take an exclusive lease for the request (§5.3), then save, unload, and drop the file lock and all leases; `Busy` while another tenant holds an exclusive lease, unless `force` after its `exclusive-idle` |
| `status` | daemon: version, pid, uptime, socket, listeners, tenants (names and public ids), token names; per graph: loaded, memory estimate (file size and vertex count), leases and holders, idle time, writer queue with estimates (§5.8) |
| `shutdown {force?}` | refused while other tenants hold leases, unless `force` |
| `configure {graph_idle?, idle_exit?, save?}` | runtime settings |
| `listen {addr, cors}` / `unlisten {addr}` | open or close a public listener (§5.6) |
| `token issue {name, permissions}` → `{token}` / `token revoke {name}` / `token list` | per-client tokens for public listeners (§5.6); the token is returned once and only its hash is kept; `list` shows names and permissions |

CLI: `context-cli daemon start|stop|status|run|listen|unlisten`,
`context-cli daemon token issue|revoke|list`, and
`context-cli lease|release|close`. These always talk to the daemon (they
imply `--daemon connect`; `daemon start` implies `--daemon start`). Shell:
`:status`, `:lease g exclusive`, `:release g`, `:close g`.

MCP tools:

| Tool | Effect |
|---|---|
| `context_daemon` `{action: status\|start\|stop}` | `status` never starts a daemon; it reports `running: false`, the store and the socket path. `start` connects with mode `start`. `stop` sends `shutdown` without `force`, so it is refused while other tenants hold leases. |
| `context_open_graph` `{graph, mode?, ttl?}` | pinned lease; loads the graph |
| `context_close_graph` `{graph, unload?}` | release; with `unload`, `close` the graph (which takes an exclusive lease itself, §5.3) |

### 5.5 MCP as a client

- **Mode:** `context-mcp --daemon off|auto|connect|start` (§5.7). The MCP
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
- **Daemon restarted:** the old tenant secret is unknown to the new daemon.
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

The daemon *is* the HTTP server. `context-http`,
`context-cli serve` and the started daemon become one process type with
one `Session`, one lease table and one event bus per store. They differ
only in how they were started and in which listeners they open.

One process per store means one set of graph file locks, one copy of
each graph in memory, and one event stream, so every tenant sees MCP and
CLI reads live.

**Process roles**

| Started by | Lifetime | Listeners |
|---|---|---|
| a client in mode `start` (MCP, `shell --daemon start`, `context-cli daemon start`) | exits when idle (§5.1) | the store socket only (admin scope) |
| the user: `context-cli serve [--http ADDR] [--token T] [--save …]` / `context-http` | foreground, persistent: never exits when idle | the store socket, plus a **public TCP listener** on `ADDR` with **per-client tokens** (`T`, or a generated one, becomes the token `default`), the existing origin guard and CORS |

- **`serve` on a store whose daemon is already running** does not start a
  second process. It connects to the socket and sends `listen {addr,
  cors}`, `token issue {default}` (with `T` if given) and
  `configure {save}`, stays attached, streams the daemon's log until
  Ctrl-C, then sends `unlisten`. If the running daemon has a different
  protocol and is busy, `serve` fails with `DaemonIncompatible` and its
  instructions.
- **`serve` on a store with no daemon** runs the daemon in the foreground
  with both listeners; Ctrl-C saves and exits.
- **The same router serves all listeners.** Scopes:
  - **admin** (the socket; same user, enforced by file permissions): all
    graph commands and all controls, including `shutdown`, `configure`,
    `listen`, `unlisten` and `token`.
  - **client** (public listener with a per-client token): graph commands,
    `hello`, `lease`, `release`, `close` (lease rules apply) and `status`,
    limited by the token's permissions, but not the daemon-wide controls.
- **Per-client tokens.** Each client of a public listener gets its own
  named token (`token issue {name, permissions}` over the socket, or
  `context-cli daemon token issue`). Tokens are random, returned once, and
  kept **only in the daemon's memory, as hashes**, so the store holds no
  token file; they end with the daemon (`serve` runs in the foreground, so
  the user restarts both together). Permissions: `query` (queries,
  `status`, leases), `write` (`read`, `create`, `import`, `close`),
  `delete` (`delete`, `import --overwrite`); `default` has all three. A
  request outside its token's permissions gets 403. `token revoke` ends
  the token's tenants, releases their leases and refuses the token from
  then on. `status` shows token names, never values.
- **The save policy is per daemon.** A started daemon uses `on-read`;
  `serve --save …` sets it through `configure`.

**HTTP clients**

- The wire protocol stays as it is: `/v1/execute`, the REST routes, and
  `/v1/ws` events, on the socket and on public listeners. New routes are
  added for the controls: `/v1/hello`, `/v1/leases`,
  `/v1/graphs/{g}/close`, `/v1/status`, and admin
  `/v1/daemon/{shutdown,configure,listen,unlisten,tokens}`. All of them
  are also reachable as `Control` requests through `/v1/execute`.
- **Credentials** (§5.2, §5.10): `Authorization: Bearer <token>` before
  `hello` and for anonymous requests, `Authorization: Bearer
  <tenant_secret>` after it; on a WebSocket from a browser, the same value
  in `Sec-WebSocket-Protocol`. A query string is never a credential: a
  `?token=` on `/v1/ws` gets 401 (removed by F5 of the follow-ups, §11).
  All clients in this plan use the header or the subprotocol; the
  protocol is ready for a future viewer.
- **Anonymous clients** (plain `curl`, or a request without a tenant
  secret): each request gets an implicit shared lease for its own
  duration. They cannot take exclusive or pinned leases, because those
  need a tenant whose lifetime the daemon tracks (§5.2); the one
  exception is `close`, whose
  exclusive lease lasts only for the request (§5.3). `curl --unix-socket
  <store>/.daemon.sock` works locally without a token.
- **A viewer** (a browser, so it needs a public listener: `serve`; not
  part of this plan) registers as tenant kind `viewer` and subscribes to
  the events of the graphs it shows. It sees MCP and CLI reads live.

**MCP over streamable HTTP (`/v1/mcp`)**

- The daemon serves the MCP tools at `/v1/mcp` (rmcp's streamable-HTTP
  server transport, mounted on the same axum router), on the socket and on
  public listeners, for agent hosts that can only connect to MCP by URL.
  Hosts that can start a process use the stdio `context-mcp` (§5.5).
- **Crate roles:** `context-mcp` is only a client: its library holds the
  tool handlers (`ContextServer::with_backend`,
  `context-mcp/src/server.rs`) and the stdio server, and it has no daemon.
  `context-http` depends on the `context-mcp` library and runs the same
  handlers against the daemon's `Session`, so both endpoints offer the same
  tools. The dependency points one way: `context-http` → `context-mcp` →
  `context-api`.
- Each MCP session (`Mcp-Session-Id`, created by `initialize`) is a
  tenant of kind `mcp-http`, authenticated by a per-client token on public
  listeners. The session id is a random value of its own, never the tenant
  secret (it is logged, and a secret is a credential). Its lifetime follows the
  tenant rule (§5.2): its event channel is the `GET /v1/mcp` stream; it
  ends on `DELETE /v1/mcp` or by the idle rule, and requests with an ended
  session id get `404`, after which MCP clients start a new session.
- Permissions come from the token, not from client flags: the daemon has
  no `allow_fs`, so `/v1/mcp` offers no `files` parameter (text inputs
  only); `delete` needs the token's `delete` permission; `--max-output`
  becomes a per-session setting with the stdio default.
- Read progress and wait estimates are sent as MCP progress
  notifications on the session's SSE stream. The existing origin and host
  guard applies, as the MCP specification requires for HTTP transports.

**Routing depends only on flags and on whether the daemon runs** (§5.7).
The per-graph discovery files (`<graph>.ctx.server.json`,
`context-http/src/state.rs` `sync_discovery`) and the CLI's discovery of a
server holding a graph (`backend.rs:102`) are retired together in D3; the
socket path takes their place. Between D3 and D4, the CLI reaches a
server only through an explicit `--server URL`.

### 5.7 Connection modes (all front ends)

Every front end takes the same option, `--daemon off|auto|connect|start`
(environment: `CONTEXT_DAEMON`), and the result depends only on that
option and the daemon's actual state.

| Mode | Daemon running | No daemon |
|---|---|---|
| `off` | runs in process; if the daemon holds the graph: `Locked` with instructions | runs in process |
| `auto` | uses it; if it fails (incompatible, not answering, request error): the error with instructions, **never** a run in process | runs in process; starts nothing |
| `connect` | uses it | error `DaemonUnavailable` with instructions |
| `start` | uses it | starts it, then uses it; if that fails: `DaemonUnavailable` with instructions |

**"Running" is decided by the lock, not by a connection attempt.** A
daemon runs while `<store>/.daemon.lock` is held (§5.1). Lock free: no
daemon (a leftover socket is stale). Lock held but the socket does not
answer: the daemon is starting or broken; the client waits up to the
start timeout (with a wait estimate, §5.8), then fails with
`DaemonUnavailable`. So `auto` falls back to in-process only when no
daemon exists, and the same state always gives the same routing. A daemon
that exits between that check and the request is a connection error, not
a fallback.

`--server URL` (`CONTEXT_SERVER`) is an explicit remote target and
excludes `--daemon`.

**Defaults per front end:**

| Front end | Default | Why |
|---|---|---|
| CLI one-shot commands | `auto` | uses the loaded graph of a running daemon (no 2.2 s load, no `Locked` on graphs the daemon holds), and otherwise a direct run that leaves no background process (scripts, CI) |
| `shell` | `auto` | the same; `--daemon start` keeps the graph loaded after the shell ends |
| `daemon …`, `lease`, `release`, `close` | `connect` (`daemon start`: `start`) | they only make sense with a daemon |
| MCP | `start` | agent chats share one loaded graph (§5.5) |
| `serve`, `context-http` | — | they are the daemon |

**In-process lock discipline.** `--daemon off` replaces the CLI's
`--local` flag and MCP's lease-mode configuration. An in-process run
(`off`, or `auto` without a daemon) holds the file lock for as long as
follows from the process's lifetime, not from an option:

- one-shot CLI commands hold the exclusive lock for the command;
- long-lived in-process front ends (`shell` without a daemon, MCP with
  `--daemon off`) use lease mode (`SessionConfig::lease`), taking the lock
  only while a write runs, so they do not block other processes (or a
  daemon started later) for hours.

**Errors with instructions.** A failure to use the requested daemon is an
ordinary error result: a non-zero exit status in the CLI, `isError: true`
in MCP, an error `Response` over HTTP. The process itself keeps running.
The error is structured (`DaemonUnavailable`, `DaemonIncompatible`,
`Locked`) and carries `hints`, which each front end prints:

```text
error: daemon unavailable for store /ws/.context-engine
  socket /ws/.context-engine/.daemon.sock: connection refused
  started `context-http daemon run` (pid 48211); no answer within 10 s
  last lines of /ws/.context-engine/.daemon.log:
    error: graph test.ctx: Locked (held by pid 47102)
to run without a daemon:  context-cli --daemon off search test "foo"
                          (MCP: set "--daemon", "off" in .mcp.json)
to troubleshoot:          context-cli daemon run --store /ws/.context-engine --foreground
                          context-cli daemon status
```

```text
error: daemon incompatible: daemon 0.4.0 (protocol 1, pid 48211), client 0.5.0 (protocol 2)
  the daemon is busy: 2 tenants, read by mcp:chat-2 running (~3m10s left)
to wait:                  rerun when `context-cli daemon status` shows it idle (it is then replaced automatically)
to replace it now:        context-cli daemon stop --force   (drops the other tenants' leases)
to run without a daemon:  --daemon off (queries only while the daemon holds the graph)
```

```text
error: graph test is locked by the store daemon (pid 48211)
to use the daemon:        context-cli search test "foo"   (default --daemon auto)
to release the graph:     context-cli close test
```

The last error occurs only with `--daemon off`; under `auto` the command
uses the daemon.

### 5.8 Wait estimates for all locking operations

Whenever a request has to wait for a lock, the daemon tells the waiting
client why, behind whom, and for about how long. This covers every
locking operation:

| Wait | Holder | Estimate from |
|---|---|---|
| writer queue (read, create, import, delete) | the running write and the writes queued ahead | the running read's progress ETA (`20261128_PLAN_READ_PROGRESS.md`); a queued read: its input length × the graph's last measured read rate; otherwise unknown |
| exclusive lease of another tenant | its holder | the holder's running request ETA; idle: "until released, at most the remaining `exclusive-idle`" |
| lease upgrade to exclusive (including `close`, §5.3) | the running shared requests | their ETAs (maximum) |
| graph loading | the loader | file size ÷ the measured load rate (initially 2.2 s for 19 MB) |
| close and save | the closer | running requests' ETAs + file size ÷ save rate |
| daemon start (also: lock held but socket not answering, §5.7) | the starting client | the start timeout, then the load estimate |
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
  MCP sends progress notifications with the same text; `wait` events
  give a viewer what it needs for a busy badge.
- **Unknown estimates:** when no estimate exists (a queued read on a
  graph without a measured read rate, a running read before its first
  progress sample, a file lock held by another process), `eta_ms` is
  absent, the wait is still reported with its holder and position, and
  the display omits the time (`waiting for test: read by mcp:chat-2,
  1 ahead`). The estimate is added as soon as one exists.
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
  - `auto` → `RemoteBackend` over the store socket if the daemon runs
    (decided by `.daemon.lock`, §5.7), otherwise the in-process `Session`;
  - `connect`/`start` → `RemoteBackend` over the store socket, including
    starting the daemon;
  - `server` → `RemoteBackend` over TCP.
- **HTTP over the socket:** `RemoteBackend` uses `ureq` 3 (replacing
  `ureq` 2 in `context-api/src/client.rs`) with a custom connector for
  `UnixStream`, and `tungstenite` over `UnixStream` for the WebSocket.
  The connector API is in `ureq::unversioned::transport`, which is not
  covered by semver, so `ureq` is pinned to an exact version.
- **Errors and hints** (`ConnectError`, `DaemonUnavailable`,
  `DaemonIncompatible`, `Locked`) and their instruction text are built in
  `context-api`; front ends only print them.
- **The daemon** is one library function, `context_http::run_daemon`,
  used by `context-http daemon run`, `context-http` (persistent, like
  `serve`), `context-cli daemon run` and `context-cli serve`.
  `context-mcp` does not depend on `context-http`.
- **The MCP tools** stay in the `context-mcp` library, used by the stdio
  server over a `Connection` and by the daemon's `/v1/mcp` over its
  `Session` (§5.6).
- **Event rendering** (progress and wait lines) lives in one module in
  `context-cli` and is used by one-shot commands and the shell. MCP maps
  the same event types to progress notifications.
- **Guard:** a test that scans `tools/*/src` and fails if a front end
  constructs `Session`, `RemoteBackend` or a socket client directly instead
  of calling `connect` (in the style of
  `context-trace/src/positioned/tests/guard.rs`). The only allowed
  `Session` construction outside `connect` is the daemon's own, in
  `run_daemon`.

### 5.10 Security

**Trust model.** The socket admits only processes of the daemon's user;
they are trusted as much as that user's shell, and get the admin scope.
Public listeners admit anyone who can reach the address and holds a
per-client token; they get the client scope, limited by that token's
permissions. Graph contents are as sensitive as the files that were read
into them.

| Concern | Measure | Task |
|---|---|---|
| Other local users reach the daemon | socket mode 0600 created under umask 0077; the socket directory must not be group- or world-writable; peer uid checked on accept | D3 |
| A fake daemon receives client data (socket planted in a writable directory) | the client checks the socket's owner and the peer uid (`SO_PEERCRED`) equal its own uid before sending anything; no `/tmp` paths | D4 |
| The daemon reads files on behalf of others | the daemon runs without `allow_fs`: it refuses `Input::File` and graph references by path, and `/v1/mcp` offers no `files` parameter; clients read files under their own `--allow-fs` and send text; graphs are addressed by name inside the store | D3, D5, D7 |
| The spawned daemon inherits the starting client's environment and directory | spawn with a cleared environment (only `PATH`, `HOME`, `XDG_RUNTIME_DIR`, `RUST_LOG`), working directory = store, stdio to `/dev/null` and the log | D4 |
| A different binary is started as the daemon | the daemon host is taken from the caller's own binary or its directory before `PATH` (§5.1); a `PATH` lookup runs with the caller's own `PATH`, so it trusts what the user's shell trusts; `hello` reports the started daemon's version and build | D4 |
| Public listener without a token on a shared host | every public listener requires a per-client token, also on loopback; `serve` without `--token` generates the `default` token and prints it (and the URL) once | D3b |
| One leaked token exposes every remote client | per-client tokens with names and permissions (`query`, `write`, `delete`), kept only as hashes in the daemon's memory; `token revoke` ends that client's tenants and leases without affecting others | D3b |
| Credentials leak through URLs, bodies or logs | tokens and tenant secrets travel only in the `Authorization` header (browser WebSockets: `Sec-WebSocket-Protocol`), never in request bodies; the deprecated `?token=` (`routes.rs:293`) works for this release only, logs a warning, and is removed in the next (§11); the `Authorization` header and query strings are never logged | D1, D3, D3b |
| Token comparison | the existing `constant_time_eq` (`routes.rs:206`), on the token hashes | — |
| Browser attacks on loopback (DNS rebinding, cross-site requests) | the existing origin and host guard (`routes.rs:236`) on every public listener, including `/v1/mcp` | D3b, D7 |
| One tenant acting as another | the tenant secret is random (128 bits), sent only in the `Authorization` header, and bound to the connection's scope and token; `status` shows names and short public ids, never the secret; lease operations check the caller's tenant | D1, D3 |
| An MCP session used with another client's token | a session belongs to the token that created it (the tenant is bound to it, §5.2): a request for that session id with another token gets `404` like an unknown session, `DELETE` included; a revoked token ends its sessions and closes their streams | D7 |
| An MCP session id leaks (rmcp logs it at `info`) | the session id is random and separate from the tenant secret, and only maps to the tenant; every request still needs the token, and a session id as `Authorization` bearer is unknown | D7 |
| Client scope over admin operations | `shutdown`, `configure`, `listen`, `unlisten`, `token` and the log tail only through the socket; `delete` on public listeners (REST and `/v1/mcp`) only with the token's `delete` permission | D3b, D7 |
| Trace-log commands read and delete files | decision: trace-log commands are admin-scope only, and log file names are single `.log` components inside the log directory | D3b |
| Denial of service by a tenant | exclusive leases expire (`exclusive-idle`); at most N queued writes per tenant (default 4); the existing `--max-body` and `render_cap` stay daemon-wide limits | D2, D3 |
| Information about other tenants | events and `status` reveal tenant names, request kinds, input lengths and estimates, never input text; public clients see only graphs they lease | D3 |
| Log contents | `.daemon.log` (mode 0600) records requests by kind, graph and size, never input text or tokens; error hints include its tail only for socket clients | D3, D4 |
| Data loss | saves stay atomic (temporary file, fsync, rename; `store/file.rs:9`); the daemon saves on read by default and before unloading or exiting | — |

**Remaining risks.**

- Every process of the user can read and change every graph in the store.
  This is the same as today's file access, but a daemon makes it reachable
  without touching the files.
- A daemon started by a client keeps graph contents in memory after that
  client exits, until it is idle (at most `graph-idle` plus `idle-exit`).
- Under the CLI default `auto`, a command uses a running daemon that
  another of the user's processes started; it then runs with that
  daemon's version (the version note of §5.1 shows this).
- Per-client tokens live only in the daemon's memory: a restarted `serve`
  issues new ones, and remote clients must be given them again.
- Peer uid checks need Unix; other platforms have no daemon modes in this
  plan (§5.1).
- Wait estimates and `graph_busy` events show other tenants' activity
  (not content) to everyone who leases the same graph.

## 6. Load-time hint

A CLI command that runs in process (`--daemon off`, or `auto` without a
daemon) and whose graph load takes more than 1 s prints one stderr hint:
"graph loaded in 2.2 s; `--daemon start` keeps it loaded" (task D4).

## 7. Tasks

| Id | Task | Depends on | Main files |
|---|---|---|---|
| D1 | Protocol types: `PROTOCOL_VERSION = 1` and the compatibility rule (requests reject unknown fields, received messages ignore them and map unknown event and error variants to `Unknown`, §5.1); `Control` requests and replies (including `listen`/`unlisten`, `token issue/revoke/list`, `close {wait_ms, force}`), `hello` returning `tenant_secret` and `public_id`, lease, token-permission and status types, `wait`/`wait_end`/`graph_busy` events with optional `eta_ms`, `DaemonUnavailable`/`DaemonIncompatible`/`UnknownTenant` errors and `hints`, `eta_ms` on `Busy`/`Locked`/`Closed`; regenerate the TypeScript bindings | — | `context-api/src/command.rs` (or a new `control.rs`), `types/`, `packages/context-types` |
| D2 | Session support: per-graph lease table (shared/exclusive, holders, TTL, pinned leases tied to an open event channel), tenant lifetime rule (§5.2), writers that queue with an optional `wait_ms`, `close` as an atomic exclusive operation that releases the file lock, idle unload; wait estimates from read progress and measured load, save and read rates, absent when unknown (§5.8); lock holder pid from `/proc/locks` | D1 | `context-api/src/session.rs`, `store/mod.rs` |
| D4a | `ureq` 2 → 3 (pinned to an exact version) for the existing TCP client: port `RemoteBackend` and its error handling (`http_status_as_error(false)`), no behavior change; prepares the Unix connector of D4 | D1 | `context-api/Cargo.toml`, `context-api/src/client.rs` |
| D3 | Daemon: `run_daemon` library function and `context-http daemon run`, `.daemon.lock`, derived socket path (and the `$XDG_RUNTIME_DIR` alternative), socket permissions and peer uid checks, stale socket removal, no `allow_fs` in the daemon, random tenant secrets read from the `Authorization` header, per-tenant write queue limit, log without input text or `Authorization` header, tenant registry with event channels and keep-alives (§5.2), control routes, wait events and `graph_busy` broadcast, idle timers, idle exit, shutdown; socket listener with admin scope; remove the per-graph discovery files and the CLI's discovery client (`backend.rs:102`, `client.rs:420`) in the same task | D2, D4a | `context-http/src/{state,routes,ws,lib,main}.rs`, `context-http/tests/lock_and_discovery.rs` (rewritten), `context-cli/src/{daemon,backend}.rs`, `context-api/src/client.rs` |
| D3b | One server per store: public TCP listener with client scope, `listen`/`unlisten`, `serve`/`context-http` as a foreground persistent daemon or attached to a running one, per-daemon save policy through `configure`; per-client tokens (in-memory hashes, permissions, `token` controls and `daemon token` CLI, `serve --token` as `default`, generated when missing), credentials only in `Authorization` or `Sec-WebSocket-Protocol`, `?token=` deprecated with a warning, admin controls and log tail only on the socket | D3 | `context-http/src/{lib,args,routes,state}.rs`, `context-cli/src/{serve,daemon}.rs` |
| D4 | One connection path (§5.9): `context_api::connect` with `DaemonMode` (`off`, `auto`, `connect`, `start`; "running" decided by `.daemon.lock`) and `lifetime`; `UnixStream` connector for `ureq` 3 and `tungstenite` over `UnixStream`; start lock, choice of the daemon host binary (§5.1), detached stdio, `hello` wait, re-`hello` on `UnknownTenant`; version and protocol check (an unknown-field rejection from an older daemon is reported as a version hint); error hints; socket owner and peer uid check, cleared spawn environment; CLI and shell `--daemon` option with default `auto` (replacing `--local`), `daemon`/`lease`/`release`/`close` subcommands, shell commands; shared progress and wait rendering (also without an estimate); the load-time hint (§6); front-end guard test | D3b | `context-api/src/{client,connect}.rs`, `context-cli/src/{backend,args,shell,main,progress,daemon}.rs` |
| D5 | MCP as a client through `connect`: `--daemon off|auto|connect|start` (default `start`), lazy connection per tool call with wait progress, `hello` and implicit leases, `context_daemon`/`open`/`close` tools, error results with hints, client-side `files`, read progress through tenant events, retry policy, `.mcp.json`; `context-mcp` gets no daemon and no dependency on `context-http`; its tool handlers stay usable over any `Backend` (`ContextServer::with_backend`) | D4 | `context-mcp/src/{lib,main,server,params}.rs`, `context-cli/src/mcp.rs`, `.mcp.json` |
| D6 | `--daemon off` hardening: idle eviction in `Session` lease mode; `--wait` polling on a file lock held by another process, reporting the holder pid | D2 | `session.rs`, `store/mod.rs` |
| D7 | MCP over streamable HTTP (§5.6): `/v1/mcp` on the daemon's router (rmcp streamable-HTTP server) hosting the `context-mcp` tool handlers over the daemon's `Session`, MCP sessions as `mcp-http` tenants authenticated by per-client tokens with the tenant lifetime rule (`GET` stream as event channel, `DELETE`, `404` for ended sessions), no `files` parameter, `delete` by token permission, progress and wait notifications on the session stream, origin guard | D5 | `context-http/src/{routes,mcp}.rs`, `context-http/Cargo.toml` (adds `context-mcp`) |
| DOC | Describe the daemon, the `--daemon` modes (CLI default `auto`), which binaries can host the daemon, the error instructions, per-client tokens, `/v1/mcp` and the `.mcp.json` setup in the `context-mcp`, `context-cli` and `context-http` READMEs (fixing P6); note the deprecation of `?token=`; update `05_MCP.md` and `04_CLIENT_SHELL.md` | D7 | READMEs, plan files |

**Order.** The tasks run one after the other in this order: D1, D2, D4a,
D3, D3b, D4, D5, D7, DOC. D6 touches only `session.rs` and `store/mod.rs`
and can run alongside D3 once D2 is done; everything else shares files
with its neighbours.

## 8. Verification

| Task | Tests and checks |
|---|---|
| D1 | Serde round-trip tests for every control request and reply, event and error; a control request with an unknown field is rejected, while a reply, event or error response with unknown fields and an unknown event or error variant still deserializes (to `Unknown`); the bindings change only by additions (`git diff packages/context-types`). |
| D2 | Session unit tests:<br>• two shared holders query concurrently while a read runs (a query returns before the read ends);<br>• a second read queues and succeeds, and receives `wait` events whose `eta_ms` follows the running read's progress ETA (within its tolerance) and which end with `wait_end`;<br>• a third read reports `position: 2` and an estimate at least the second's;<br>• `Busy` for a non-holder while another tenant holds an exclusive lease, with the holder and an estimate, and success after `release`;<br>• an exclusive lease expires after a shortened `exclusive-idle`, and `close {force}` before that time is refused;<br>• an implicit lease expires after `lease-idle` and the graph unloads, while a pinned lease of a tenant with an open event channel keeps it loaded; a pinned lease asked for without an open channel is capped at `lease-idle` and says so;<br>• a long-running request keeps its lease alive;<br>• `close` lets running requests finish, gives queued writers `Closed`, and releases the file lock, so a fresh `GraphStore::open(Exclusive)` succeeds;<br>• `close` by a shared holder while another shared holder runs a query waits (a lease-upgrade `wait`) and then succeeds; while another tenant holds an exclusive lease it gets `Busy` with the holder and an estimate; no request starts between its exclusive lease and the unload (a query sent during the close gets `Closed`);<br>• `close` without any lease taken before (one-shot caller) succeeds;<br>• missing estimates: a queued read on a graph without a measured read rate gets `wait` without `eta_ms`, which gains an `eta_ms` once the running read reports progress; both end with `wait_end`;<br>• tenant lifetime: a tenant whose channel closes stays alive until `lease-idle` without requests and then loses its leases; a reconnected channel within that time keeps them; a request with an ended tenant's secret gets `UnknownTenant`;<br>• a graph locked by another process gives `Locked` with that process's pid (Linux) and no `eta_ms`. |
| D4a | The existing remote-client tests (`context-cli`, `context-http`) pass unchanged with `ureq` 3; the error mapping for HTTP status codes and transport errors is unchanged. |
| D3 | `context-http` integration tests (pattern of `tests/lock_and_discovery.rs`):<br>• only one daemon per store when two are started at once;<br>• the socket is created with mode 0600, and removed on exit; no other file than `.daemon.lock`, `.daemon.sock` and `.daemon.log` is written to the store;<br>• a stale socket (daemon killed with SIGKILL) is replaced by the next daemon;<br>• a store path longer than 108 bytes uses the `$XDG_RUNTIME_DIR` socket;<br>• a dropped WebSocket is noticed through the keep-alive, and the tenant follows the idle rule;<br>• `status` lists tenants, leases, loaded graphs and queues with estimates;<br>• a tenant leasing a graph receives `graph_busy` when another tenant's read starts;<br>• idle exit saves and removes the socket;<br>• `shutdown` is refused while others hold leases, unless forced;<br>• no `<graph>.ctx.server.json` is written, and the CLI no longer looks for one (its client mode works with an explicit `--server URL`);<br>• a connection from another uid is refused (test with a forged peer-uid check hook); a socket directory writable by others makes the daemon refuse to start;<br>• `Input::File` and path graph references sent to the daemon are refused;<br>• the tenant secret is accepted only in the `Authorization` header: in a query string or request body it is ignored (the request is anonymous);<br>• a tenant cannot release or close with another tenant's public id;<br>• the fifth queued write of one tenant gets `Busy`;<br>• `.daemon.log` after a read contains neither the input text, a token nor a tenant secret. |
| D3b | • `serve` on a store whose daemon is running starts no second process, and the public listener answers with the `default` token;<br>• a client token cannot call `shutdown`, `configure`, `listen` or `token` (403), while the socket can;<br>• per-client tokens: two issued tokens work independently; revoking one ends its tenants, releases their leases and gets 403 afterwards, while the other keeps working; a token without `write` cannot `read`, one without `delete` cannot `delete` (403); `status` and `token list` show names, never values;<br>• an anonymous `curl` search (TCP and `--unix-socket`) works and takes no lasting lease;<br>• an anonymous request cannot take an exclusive or pinned lease, but an anonymous `close` succeeds;<br>• a read through MCP produces `graph_changed` on the WebSocket of a `viewer`-kind tenant connected through the public listener with the subprotocol (as a browser would);<br>• `serve` does not exit when idle; after `unlisten` the daemon falls back to the normal idle exit;<br>• `serve --http 127.0.0.1:0` without `--token` prints a generated token and refuses requests without it;<br>• a WebSocket authenticates through the `Authorization` header (native client) and through `Sec-WebSocket-Protocol` (browser);<br>• `?token=` still authenticates, logs a deprecation warning, and the value appears in no log;<br>• the client scope gets no log tail in error hints. |
| D4 | CLI tests:<br>• `auto` (default) on a cold store runs in process and leaves no daemon process;<br>• `auto` with a daemon running uses it: no local load (on `test`, well under the 2.2 s load time) and no `Locked` on a graph the daemon holds;<br>• `auto` with a daemon that is running but incompatible, or whose lock is held while its socket does not answer, fails with the error and hints after the start timeout, and nothing runs in process;<br>• `auto` after the daemon exited (lock free, stale socket left) runs in process;<br>• `--daemon off` with a daemon holding the graph gets `Locked` with the hints;<br>• `--daemon connect` on a cold store fails with `DaemonUnavailable`, exit status non-zero, the hints on stderr, and no process started;<br>• `--daemon start` on a cold store starts one daemon, and a second command with `--daemon connect` finishes without a local load;<br>• the daemon host is found in the caller's own binary, its directory and then `PATH`; without one, `--daemon start` gives `DaemonUnavailable` with the install hint;<br>• a daemon that cannot start (for example a store directory without write permission) gives `DaemonUnavailable` with the log tail and hints, and nothing runs in process;<br>• a protocol mismatch (test hook reporting protocol `2`) with a busy daemon gives `DaemonIncompatible` with hints; with an idle daemon in mode `start` it is replaced; a different `build_id` with the same protocol gives one version note;<br>• a queued read through the daemon prints the wait line with an estimate, and without one when no rate is known;<br>• in process (`off`, or `auto` without a daemon), a load longer than 1 s prints the load-time hint once on stderr, and a shorter one prints nothing;<br>• the guard test: no front end constructs `Session` or `RemoteBackend` outside `connect` (the daemon's own `Session` excepted);<br>• a socket owned by another uid is refused by the client before any request;<br>• the spawned daemon's environment (`/proc/<pid>/environ`) contains only the allowed variables. |
| D5 | MCP tests (`context-mcp/tests/tools.rs`, raw JSON-RPC client):<br>• starting an MCP server starts no daemon;<br>• the first graph tool call starts it and sends progress;<br>• `context_daemon {status}` on a cold store reports `running: false` without starting one;<br>• killing the daemon between calls: the next call starts a new one and registers again;<br>• two MCP servers making their first call at the same moment start one daemon (a `context-http` next to the `context-mcp` binary);<br>• `context-mcp` has no `daemon` subcommand and does not depend on `context-http` (`cargo tree -p context-mcp`);<br>• the spawned daemon writes nothing to the MCP stdout (the JSON-RPC stream stays valid) and survives the MCP process's exit;<br>• two MCP servers share one daemon, and a read through A is visible to B without a reload;<br>• A's read progress reaches only A; B's read queued behind it reports progress with a wait estimate, and a wait without an estimate is reported as progress without a time;<br>• `context_close_graph {unload}` while B holds a shared lease waits for B's running request, then unloads;<br>• `files` inputs outside the MCP server's `--allow-fs` are refused by the MCP server, even if the daemon was started with a wider one;<br>• with a daemon that cannot start, the tool call returns `isError` with the hints, the MCP server keeps serving, and no graph is loaded in the MCP process;<br>• `--daemon connect` without a daemon returns `isError` and starts nothing;<br>• ending A's stdio releases its leases;<br>• `--daemon off` runs the existing lease-mode tests. |
| D7 | `/v1/mcp` tests (rmcp streamable-HTTP client):<br>• initialize, list tools and call `context_search` over the socket and over a public listener with a token;<br>• a missing or revoked token gets 401/403; a foreign `Origin` is refused;<br>• the tool list equals the stdio server's, except for the `files` parameter, which `/v1/mcp` does not offer;<br>• `delete` without the token's `delete` permission returns an error result;<br>• a read through `/v1/mcp` is visible to a stdio MCP tenant without a reload, and sends progress notifications on the session's stream;<br>• ending the session (`DELETE`) releases its leases at once; with the `GET` stream closed and no requests, the session ends after a shortened `lease-idle`, and the next request gets `404`, after which a new `initialize` works;<br>• with the `GET` stream open, the session and its pinned lease survive a shortened `lease-idle` without requests. |
| D6 | The existing `leased_sessions_share_graphs` test, plus eviction tests, and `--wait` on a file locked by another process (it reports the pid and succeeds after the lock is released). |
| all | `cargo test -p context-api -p context-cli -p context-mcp -p context-http`; `cargo build --all-targets` (the workspace's `default-members`; never `--workspace`, which builds the legacy test targets and fills the disk). |

Every task is finished only when its tests and the `all` row pass. The
live check with VS Code is not part of the agent verification; it is
handed to a human afterwards (§9).

## 9. Manual validation (after implementation)

To be done by a human after all tasks pass their tests. It checks what
the tests cannot: real agent hosts, several chats, and timing on a large
graph. Record the results in §10.

**Preparation**

1. Build and install the tools from the workspace root:
   `cargo install --path tools/cli/context-cli`,
   `cargo install --path tools/http/context-http`,
   `cargo install --path tools/mcp/context-mcp`. Confirm that all three
   are on `PATH` and report the same version (`--version`).
2. Create the test graph if it does not exist:
   `context-cli create test --recursive --file context-read`
   (2,428 inputs, about 19 MB; `context-cli validate test` passes).
3. Make sure no daemon runs: `context-cli daemon status` reports
   `running: false`.
4. Check that `.mcp.json` starts `context-mcp` with `"--daemon", "start"`,
   and reload the VS Code window.

**CLI routing**

5. `time context-cli search test "fn main"`: runs in process (about 2 s
   load, the load-time hint appears once on stderr); afterwards no daemon
   runs (`context-cli daemon status`).
6. `context-cli daemon start`, then repeat step 5: the result is the same,
   it finishes clearly faster than the load time, and prints no hint.
7. `context-cli --daemon off search test "fn main"`: fails with `Locked`
   and the hints, once the daemon has loaded `test`.

**Several chats**

8. Open three chat sessions. In each, ask the agent to search `test` for
   a different term. Then run
   `ps -o pid,rss,cmd -C context-cli,context-http,context-mcp`: one
   `daemon run` process with about 300 MB, and one `context-mcp` per chat
   with a few MB each.
9. `context-cli daemon status`: three `mcp` tenants, each with a shared
   lease on `test`; one loaded graph.
10. In chat 1, ask the agent to read a large file (a few hundred KB) into
    `test`. While it runs, search in chat 2: the search answers at once.
11. While the read of chat 1 still runs, ask chat 3 to read another file.
    Its progress shows "queued behind read by mcp:… (~N s)", and the
    estimate is close to the remaining time shown in chat 1.
12. After both reads, search in chat 2 for a word from chat 1's file: it
    is found without a reload (no "loading graph" progress).

**Closing, lifetime and recovery**

Restart the daemon with short timeouts first:
`context-cli daemon stop --force`, then
`context-cli daemon start --lease-idle 1m --graph-idle 1m --idle-exit 2m`.
The chats reconnect on their next call.

13. `context-cli close test`: `daemon status` shows `test` as not loaded.
    The next search in any chat loads it again and shows "loading graph".
14. Close chat 3's session and wait more than a minute: `daemon status`
    no longer lists its tenant.
15. Kill the daemon (`kill <pid>`), then search in chat 1: a new daemon
    starts, the search succeeds, and the chat shows no error.
16. Leave all chats idle for a few minutes: the graph unloads after
    `--graph-idle`, then the daemon exits after `--idle-exit`;
    `.daemon.sock` is gone.

**Remote access (optional)**

17. `context-cli serve --http 127.0.0.1:8787`: it prints a generated
    token. Issue a second one with
    `context-cli daemon token issue reader --permissions query`.
18. With the `reader` token, `curl` a search (works) and a `read`
    (403). Revoke it; the search then gets 403 as well.
19. Add `http://127.0.0.1:8787/v1/mcp` with the default token as an HTTP
    MCP server in VS Code; a search through it returns the same result as
    through the stdio server, and it appears as an `mcp-http` tenant in
    `daemon status`.

Any step that fails is reported with the output of
`context-cli daemon status` and the end of `<store>/.daemon.log`.

## 10. Results

**D1 (protocol types) — done.** `context-api/src/control.rs` holds
`PROTOCOL_VERSION`, `Control`/`ControlReply` (tags `control`/`reply`),
`ControlRequest`/`ControlResponse`, tenant, lease, token, status and
`WaitHolder`/`WaitReason` types. `Event` gains `Wait`, `WaitEnd`,
`GraphBusy` and `Unknown`; `ErrorKind` gains `Closed`, `DaemonUnavailable`,
`DaemonIncompatible`, `UnknownTenant` and `Unknown` (all `#[serde(other)]`).
`ApiError` gains `Closed`, `DaemonUnavailable`, `DaemonIncompatible`,
`UnknownTenant`, and `holder`/`eta_ms`/`pid` fields on `Busy`/`Locked`;
`ErrorResponse` gains optional `hints`, `holder`, `eta_ms` (old wire shapes
unchanged). Choices where the plan was open:
- A `lease` control is always pinned (§5.3), so `LeaseMode` has only
  `shared|exclusive`; `ttl_ms` is its optional ttl and the reply has
  `pinned` and `capped`.
- Durations are `*_ms`, times `since`/`started_at` are Unix milliseconds;
  `configure` uses `graph_idle_ms`, `idle_exit_ms`, `save`
  (`on_read|interval|manual`); `listen.cors` is a list of origins.
- `Busy` keeps `ErrorKind::Locked` on the wire; `since` of a holder is not
  in errors, only in `wait` events and queue entries.
- Wire-additive TS changes: one-line unions (`ErrorKind`, `Topic`, `Event`)
  and `ErrorResponse` gain members.
- Tenant secrets and token values use the `Secret` type, whose `Debug`
  prints `***`; `TokenIssue` takes an optional `token` (absent: generated).
  `Control` rejects unknown fields (`Status` and `TokenList` are empty
  struct variants, because serde does not enforce this on unit variants);
  replies, events and errors ignore them. D3 must still keep secrets out of
  logs that format them as strings. `context-http` maps the new kinds to 409/404/503, the CLI shell
  ignores the new events until D4.

**D2 (session support) — done.** `context-api/src/host.rs`: `Host` wraps
the daemon's `Session` (always `keep_open`, exclusive file locks while
loaded) and is what D3 drives: `hello`/`authenticate`/`touch`,
`open_channel`/`close_channel`/`end_tenant`, `execute(Caller, Request,
ExecOptions{wait_ms, on_event})`, `control` (hello, lease, release, load,
close; other controls are `Unsupported` there), `lease`/`release`/`load`/
`close`, `graph_status`, `tenants`, `reap` (expiries and idle unloads, to
be called periodically), `is_idle`, `set_graph_idle`, and `backend(Caller)`
(a `Backend` for the MCP handlers). `HostTiming` and an injectable `Clock`
shorten `lease-idle`, `exclusive-idle`, `graph-idle` and the wait-event
interval in tests. Locking: one mutex for all coordination state, never
held across graph operations, sinks or session calls; requests are admitted
under it (queries join the running set, writes take FIFO tickets) and run
without it; waiters re-check under the mutex before sleeping on one
condition variable that every change notifies. A queued ticket is held by
a guard until its request holds the run guard, so a failed wait or a
panicking sink removes the ticket (and the `closing` state of a close)
and the run.
- **Sink contract (D3 must follow it).** Event sinks (`on_event`, channel
  sinks, `HostConfig::events`) run synchronously on a request's thread,
  for example in the middle of a read. They must not block and must not
  call back into the `Host` (a sink that closes the graph it gets events
  of would wait for the request that runs it). D3 forwards events to its
  channels asynchronously: the sink only puts them in a queue. Debug builds
  assert that no host call comes from a sink. `Session` loads and creates
graphs under a per-path lock instead of the map lock, and gains `is_open`,
`load`, `unload`, `open_vertex_count`. `Locked` names the holder pid from
`/proc/locks` in every mode. Choices where the plan was open:
- An implicit lease expires `lease-idle` after the tenant's last request
  on *that graph*. A pinned lease (shared or exclusive) granted without an
  open channel is capped at `lease-idle` from its grant; with a channel it
  lasts until `release`, `ttl` or the tenant's end. When the tenant's last
  channel closes, its pinned leases end `lease-idle` later, however active
  the tenant stays; a channel opened before that removes these caps (not a
  cap from the grant). A lease's `ttl` counts from its grant, after any
  upgrade wait and the load, and the reply has the remaining ttl in
  effect. A `lease` that fails after admission (`Locked`, a load error,
  the `wait_ms` deadline) restores the tenant's previous lease, or removes
  the new one.
- An expired exclusive lease is removed (lazily, at the next check), so
  `close {force}` behaves like `close`; before `exclusive-idle` both get
  `Busy`.
- The queue is FIFO; `close`, `delete` and overwriting `new`/`create`/
  `import` are exclusive operations in it. Once such a ticket (or a lease
  upgrade) is first and no write runs, it drains: new requests of others
  wait, or get `Closed` for a close. Tickets already queued wait for a
  draining or running close: when it commits (unloads), it raises the
  graph's epoch and every ticket queued before, closes included, gets
  `Closed`; when it fails (its `wait_ms` passes, or the unload fails),
  they go on. Only the close holding the drain is exempt from the epoch
  check. Writes queued ahead of a close still run.
- `wait_ms` of graph commands is an `ExecOptions` parameter (D3 chooses how
  it travels) and bounds each wait phase. Without it a writer queues as
  long as needed but gets `Busy` at once while another tenant holds an
  exclusive lease; loading, unloading and draining waits are never `Busy`.
- `position` counts the running write. A queued read costs its chars at
  the last measured read rate, else the running read's live rate; a lease
  upgrade has no estimate (queries have none); loads start at 19 MB/2.2 s;
  save rates come from the saving phase of reads and from closes.
- Request events (progress, `wait`, `wait_end`) go to `on_event`, else to
  the tenant's channels; `graph_changed` and `saved` go to all tenants
  leasing the graph, `graph_busy` to all but its holder, and all of them
  to `HostConfig::events`.
- The per-tenant queue limit (default 4) is enforced in the host.

**D4a (`ureq` 3) — done.** `context-api` uses `ureq` `=3.5.2` (no default
features; no other crate used `ureq`). All agents come from one
`build_agent` in `client.rs`, which sets `http_status_as_error(false)` and
`proxy(None)` (v3 reads proxy variables by default, v2 did not); D4 can
replace its `.build().into()` with `Agent::with_parts(config, connector,
resolver)`. Error mapping: the `Error::Status` arm is gone, since non-2xx
replies now arrive as `Ok` and their bodies are parsed into `ErrorResponse`
as before (`401` hint unchanged); every `ureq::Error` is an `unreachable`
`Io` error. Timeouts (connect 10 s, health `timeout_global`), headers and
the 1 MiB health body limit are unchanged.

**D6 (`--daemon off` hardening) — done.** `session.rs` and `store/mod.rs`
only; `host.rs` is unchanged. Both options are `SessionConfig` fields, so
every in-process path can set them:
- `idle_evict: Option<Duration>` (lease mode only): a graph that no command
  used for that long is unloaded, saved first if dirty (a failed save keeps
  it). There is no timer thread: `Session::evict_idle()` (public, returns
  the names) runs when each command starts, and a graph's idle time counts
  from the start and the end of its last command. A graph a command is
  using is never evicted.
- `lock_wait: Option<Duration>` (`--wait`): `GraphStore::with_lock_wait`
  makes every lock attempt (open, create, delete, lease `acquire`, shared →
  exclusive upgrade) poll every 50 ms until the deadline instead of failing
  with `Locked` at once; a timeout still gives `Locked` with the pid. While
  waiting it sends `Event::Wait { reason: FileLock, holder: { pid } }` (when
  the wait begins and when the holder changes) and `WaitEnd` when it ends,
  through the session's event sink (`set_event_sink` also sets the store's).
- Tests: `leased_sessions_share_graphs` (unchanged), two eviction tests, and
  two wait tests (holder pid reported and success after release; timeout
  gives `Locked`). The lock is held through a second file handle in the
  same process, so the reported pid is the test's own.
- CLI flags (`--wait`, an idle option) are not wired: D4 owns the CLI
  option parsing and `lease`/`context-mcp` configuration, and D6 may not
  touch those files while D3 changes them.

**D3 (daemon) — done.** `context-http` serves one router on the store
socket (admin scope) and on TCP (client scope); both run over one
`context_api::host::Host`. (D3b settled that TCP is a public listener of the
same daemon: `serve` no longer has its own server.) What D3b, D4 and D5
build on:
- **Paths** (`context-api/src/daemon.rs`, no feature gate):
  `socket_path(store)` (reads `$XDG_RUNTIME_DIR`) and
  `socket_path_in(store, runtime)` canonicalize the store (it must exist)
  and return `<store>/.daemon.sock` when it is shorter than `SUN_PATH_LEN`
  (108) bytes, else `<runtime>/context-engine/<16 hex digits of
  sha256(canonical store)>.sock`; without a runtime directory that case is
  `ApiError::DaemonUnavailable` with hints. `lock_path`, `log_path` and the
  `LOCK_FILE`/`SOCKET_FILE`/`LOG_FILE` names complete it. "Running" (D4)
  is a held flock on `lock_path`.
- **Library:** `context_http::run_daemon(DaemonConfig, shutdown)`, or
  `Daemon::bind` (lock, socket directory check, stale socket removal, bind
  under umask 0077, then chmod 0600) + `Daemon::socket()` + `Daemon::run`.
  `DaemonArgs` (clap) is the flag set of `context-http daemon run`:
  `--store`, `--save` (on-read), `--lease-idle` (10m), `--exclusive-idle`
  (5m), `--graph-idle` (10m), `--idle-exit` (15m), `--max-queued` (4),
  `--max-body`, `--render-cap`, `--foreground` (log to stderr), hidden
  `--keepalive` (15s); `open_log` opens `.daemon.log` (0600, append). The
  process does not detach (D4 spawns it with `setsid` and redirected
  stdio). A second daemon exits with status 1 and `a daemon already runs
  for store …` on stderr; ready means `/v1/health` answers on the socket.
  `context-cli daemon run` is D4's subcommand over the same `DaemonArgs`.
- **Routes** (both scopes): `/v1/execute`, `/v1/ws`, the `/v1/graphs…`
  routes, `/v1/health` (now with `build_id`, `protocol`, `pid`,
  `started_at`), and the controls `POST /v1/hello`, `POST /v1/leases`
  (lease), `DELETE /v1/leases/{g}` (release), `POST /v1/graphs/{g}/close`,
  `GET /v1/status`, `POST /v1/daemon/shutdown`, `POST
  /v1/daemon/configure`. A REST control body is the `Control` JSON object
  without its `control` tag (and without `graph` where the route names
  it); an empty body is `{}`. `POST /v1/execute` takes a `Request` or, when
  the body has a `control` key, a `ControlRequest`; WebSocket frames take
  the same. Replies are `ControlResponse` with the status of
  `status_for(kind)` (`Busy` → 409 `locked`). `?wait_ms=N` on
  `/v1/execute` (WebSocket: `"wait_ms"` next to `"id"`) is the
  `ExecOptions::wait_ms` of a graph command; `lease` and `close` carry
  their own. `load` is reachable through `/v1/execute` only.
- **Scopes:** on the socket every control runs. On TCP the controls are
  limited by the client's token, and the admin controls are 403 (decided in
  D3b, see its entry).
- **Credentials:** on the socket the `identify` middleware maps
  `Authorization: Bearer <tenant_secret>` to `Caller::Tenant`, no header to
  `Caller::Anonymous`, and an unknown secret to 404 `unknown_tenant` (the
  client sends `hello` again). Query strings and bodies are never read for
  credentials: `?token=` on the socket's WebSocket is anonymous, and a
  secret in a control or command body is an unknown field (400).
  `shutdown` is refused with 409 `locked` (holder and hints) while a tenant
  other than the caller holds any lease, implicit ones included, or has a
  request in progress (a lease it still waits for counts); anonymous
  callers count as nobody's. `Host::begin_shutdown` makes this check and
  stops admissions in one critical section of the host, so no lease is
  granted in between; a refused shutdown leaves admissions as they were.
- **Events:** a WebSocket opened with a tenant secret is that tenant's
  event channel (`Host::open_channel` with a sink that only `try_send`s
  into a bounded queue, 1024, overflow reported as `lagged`): it receives
  without subscribing what the host routes to the tenant, i.e. its
  requests' `read_progress`, `wait` and `wait_end` (HTTP requests run
  without `on_event`) and `graph_changed`, `saved` and `graph_busy` of the
  graphs it leases. `subscribe` adds daemon-wide events (all session
  events and `graph_busy`, from `HostConfig::events`); an event arriving
  both ways is sent once. Anonymous sockets only have subscriptions, and
  `subscribe` without topics still means `graph_changed`, `read_progress`
  and `saved` (the `wait` topic must be named). Every WebSocket is pinged
  every `keepalive`; a peer that sends nothing for two intervals is
  dropped (`close_channel`), so its tenant follows the idle rule.
- **Timers:** a task calls `Host::reap` every quarter of the shortest of
  `lease-idle`, `exclusive-idle`, `graph-idle` and `idle-exit` (10 ms to
  1 s); after `idle-exit` of `Host::is_idle`, `Host::begin_idle_exit`
  checks again that nothing is loaded or in progress while it stops
  admissions, and the daemon exits like `shutdown`. `--save interval=…`
  saves through `Host::save_dirty` (`Session::save_dirty`): only dirty
  graphs, skipping one a write holds, and without counting as use, so
  graphs still unload after `graph-idle` and the daemon still exits.
- **Exit sequence** (idle exit, `shutdown`, a signal; `serve` uses the
  same one, forced):
  1. the host stops admitting: every new host call (commands, `lease`,
     `load`, `close`) gets `DaemonUnavailable` (503, "the daemon is
     shutting down"); a WebSocket opened now closes at once;
  2. calls admitted before, running or queued, finish
     (`Host::wait_drained`), and WebSocket commands and controls, which
     run as tasks of a `TaskTracker` in `AppState`, send their replies;
  3. the WebSockets close (each waits up to 5 s for its last replies);
  4. `Host::unload_all` saves dirty graphs and unloads them;
  5. the listener stops, the socket is removed and `.daemon.lock`
     released.
  A forced shutdown ends all leases at step 1, so no queued request waits
  for one.
- **Save failures at exit:** a graph that fails to save stays loaded with
  its changes (`Session::close_all` returns the failures; `shutdown` of
  the session returns the first). After the idle exit or an unforced
  `shutdown`, the daemon stays up: it logs the graphs and errors, reports
  them in `status` as `exit_error`, admits requests again, and retries
  the exit after a backoff (from the timer tick, doubling up to 1 min);
  a retry starts only if its condition still holds (idle, or no other
  tenant's lease or request). A forced shutdown (or a signal) exits
  anyway, logs the graphs it could not save, and `run_daemon` returns
  `Error::Shutdown` naming them.
- **Log:** one line per request (`tenant` public id or `anonymous`,
  `command`, `graph`, `bytes` of input text) and per control, failures by
  error kind only; never texts, queries, headers or secrets.
- **Test hooks:** `DaemonConfig::forge_peer_uid` (every connection counts
  as that uid), `keepalive`, `timing` (`HostTiming`), `idle_exit`,
  `runtime_dir`; the binary has the same durations as flags. D4 adds the
  protocol-2 hook (§5.1) on the daemon side.
- **Discovery removed:** no `<graph>.ctx.server.json` is written;
  `context_api::client::discover` and `DISCOVERY_TIMEOUT` are gone, and
  the CLI's `Selection::choose(local, server, token)` goes remote only with
  `--server`/`CONTEXT_SERVER`. `store::ServerInfo`, `server_path`,
  `write_server_info`, `remove_server_info` and the URL in `Locked.holder`
  stay in `store/mod.rs` (D6's file during D3), unused (§11).
- **Choices where the plan was open:** a tenant "using another's public
  id" is tested as a public id sent as the bearer (404) or as a body field
  (400), and `release`/`close` act only for the caller; the "fifth queued
  write" counts writes waiting in queues (the running one excluded), as
  the host does; `status` shows the daemon's own socket (D3b added the
  listeners and token names), and the daemon exits on idle only through its
  own timers (D3b: not while a public listener is open).
- Tests: `tests/lock_and_discovery.rs` (rewritten) covers every bullet of
  the D3 row of §8, in process (`Daemon::bind`) and through the binary
  (two daemons at once, SIGKILL, the log); `tests/client.rs` of
  `context-cli` checks that the CLI uses a server only with `--server`.
  The exit is covered by: a WebSocket write queued behind a running read
  when `shutdown` arrives runs, replies and is saved, while a request sent
  after it gets `daemon_unavailable`; a failed save keeps the daemon, the
  graph and `exit_error`, and the retried exit saves once the cause is
  gone; a forced shutdown exits naming the unsaved graph; with `--save
  interval=20ms` graphs unload and the daemon exits; and in `host.rs`,
  a lease request waiting when `shutdown` is checked makes it refused, and
  after an accepted one no lease is granted.

**D3b (one server per store) — done.** `serve`/`context-http` are the store
daemon with a public listener; no separate `Server` holds graphs any more.
Files: `context-http/src/{lib,args,state,routes,ws,daemon,tokens,admin,attach}.rs`,
`context-cli/src/{tokens,main}.rs`, `context-api/src/{control,session}.rs`.
Decisions:
- **Listeners and scopes.** `listen {addr, cors}` binds a TCP listener inside
  the running daemon (`AppState::listen`, the address bound is returned, so
  port 0 works) with its own origin guard and CORS list; `unlisten {addr}`
  stops accepting, closes that listener's WebSockets and removes it;
  `status.listeners` lists them. The socket has the admin scope; every
  public listener has the client scope. Client scope allows graph commands,
  `hello`, `lease`, `release`, `load`, `close` and `status`, each within the
  token's permissions; `shutdown`, `configure`, `listen`, `unlisten` and
  `token *` give 403 on every route, `/v1/execute` and WebSocket frames.
  New admin routes: `POST /v1/daemon/{listen,unlisten}`, `GET`/`POST
  /v1/daemon/tokens`, `DELETE /v1/daemon/tokens/{name}`. A loopback listener
  also answers only loopback `Host` names (DNS rebinding) besides the origin
  check, now that a token is always required.
- **Trace logs.** Decision: trace-log commands are admin-scope only (403 on every public listener, any token), and log file names are single `.log` components inside the log directory (no separators, `.` or `..`, checked again after canonicalizing).
- **Idle exit.** A daemon with at least one public listener never exits when
  idle (`serve` is a listener of the daemon, so it never exits idle); after
  the last `unlisten` the normal `idle-exit` applies again. The check is
  repeated with admissions stopped, so a `listen` that races the exit keeps
  the daemon.
- **Token model.** A token is a name, permissions and a value shown once
  (`token issue`; absent value: 192 random bits as hex). The daemon keeps
  only SHA-256 hashes in memory (compared with `constant_time_eq`) plus the
  hashes of revoked tokens, so a revoked value gets 403 instead of 401; a
  restart forgets everything. Names are unique (`already_exists`),
  permissions are non-empty and a value is printable ASCII without spaces.
  Permissions are independent, not cumulative: `query` (list, info, search,
  vertex, inputs, validate, render, export, log queries, and the `lease`,
  `load` and `status` controls), `write` (`read`, `create`, `new`, `import`,
  `save`, `close` command and control), `delete` (`delete`, delete of log
  files, and `new`/`create`/`import` with `overwrite`, which need `delete`
  only). `hello` and `release` need only a valid token. A request outside
  the permissions gets 403 `forbidden`.
- **Credentials and tenants.** Public listeners take `Authorization: Bearer
  <credential>` or, on `/v1/ws` only, `Sec-WebSocket-Protocol: context.v1,
  context.bearer.<credential>` (answered with `context.v1`, so the
  credential is never echoed); the socket accepts both too. A credential
  is first matched against the token hashes (an anonymous caller carrying
  that token's permissions), else it is a tenant secret. A tenant is bound
  to the token it registered with (`hello` on a public listener): its
  secret works only on public listeners, with that token's permissions, and
  a secret registered on the socket is refused on TCP (401). A missing or
  unknown credential is 401, a revoked token 403 (`hello` with it too).
  `?token=` on `/v1/ws` was accepted with a deprecation warning at this
  point; F5 of the follow-ups removed it (a query string is never a
  credential, 401). Logs hold token names only.
- **Revocation.** `token revoke {name}` removes the token, ends its tenants
  and releases their leases (`Host::end_tenant`), closes the WebSockets
  that its token or tenants opened, and answers 403 to its value from then
  on; an unknown name is `not_found`.
- **What a client sees.** `status` for a client has the graphs it leases
  (with all holders of such a graph) and the tenants, but no socket path,
  listeners, token names or `exit_error`. Admin `status` has everything,
  token names included, never values. `token list` is admin-only.
- **Log tail.** Failures of the daemon itself (`corrupt`, `io`, `internal`)
  carry the last 8 lines of `.daemon.log` as a hint only on the socket; the
  log holds no input text, token or secret, and a public client gets none.
- **Save policy per daemon.** `Session::set_save_mode` changes when
  `SavePolicy::Auto` saves, and the autosave task is always spawned and
  follows `configure`: it saves dirty graphs every period under `interval`
  and sleeps under the other policies. `Configure` and `DaemonSettings` gain
  the optional `save_interval_ms` (default 30 s; additive, bindings
  regenerated; `DaemonStatus.ts` unchanged). `save_interval_ms` without the
  `interval` policy, or 0, is `invalid_input`, and nothing changes then.
- **How `serve` attaches.** `serve` first tries to become the store's daemon
  (`Serving::bind`: lock, socket, host, a listener on `--http`, the token
  `default` with every permission, preload); `Error::AlreadyRunning` means a
  daemon runs, and `attach` talks to it through its socket
  (`context_http::admin::call`, one control per connection): `configure
  {save}` only if `--save` was given (otherwise the daemon keeps its
  policy), `listen`, `token issue default` (an existing `default` is revoked
  and issued again), `load` per preload graph. It prints the listening line,
  copies the daemon's log to stderr, polls `status` (it ends if the daemon
  stops answering or its listener was closed by someone else) and on Ctrl-C
  sends `unlisten` and revokes `default`. No second daemon process starts;
  the printed `pid` is the daemon's. The listening line
  `{"listening","pid"}` gets `"token"` only when the token was generated.
- **`--allow-fs` is gone** from `serve`/`context-http` (the daemon reads no
  files, §5.10); `--save` is optional (absent: `on-read`, or the running
  daemon's policy). `ServerConfig` lost `allow_fs` and `save_interval`,
  `save` is `Option<SaveArg>`; `Server`, `router` and `AppState::new` are
  replaced by `Serving`, `public_router` (crate-private) and `AppState`
  built by the daemon. `serve` needs Unix (other targets get a config
  error).
- **CLI.** `context-cli daemon token issue NAME [--permissions
  query,write,delete] [--value V]` (value on stdout, default permission
  `query`), `revoke NAME`, `list` (`name<TAB>permissions`) go through the
  store socket; the rest of `daemon …` is D4.
- **Test choices.** There is no MCP server in the daemon before D7: the
  "read through MCP" of §8 is a read of a tenant of kind `mcp` on the
  socket, seen by a `viewer` tenant that registered and leased through the
  public listener and opened its channel with the subprotocol. Test
  harnesses start `serve` with the token `test-token`; a store directory
  that others can write to is refused by the daemon, so tests chmod
  pre-created stores to 0700.
- Tests: the D3b bullets of §8 are in `context-http/tests/lock_and_discovery.rs`
  (attach and generated token through the `context-http` binary, scopes,
  tokens and revocation, `curl` anonymous requests, the subprotocol viewer,
  idle exit and `unlisten`, `?token=` and the log, log tail, `configure
  save`), plus `context-cli/tests/client.rs` (`daemon token …`).

**D4 (one connection path) — done.** Files: `context-api/src/{connect,client,daemon,host,session,lib}.rs`,
`context-http/src/{daemon,state}.rs` (test hooks; review fixes: `daemon.rs`
socket path before the lock, `routes.rs` body read before `unknown_tenant`),
`context-cli/src/{args,backend,daemon,main,mcp,output,progress,runtime,shell,tokens}.rs`
(`runtime.rs` is the former `daemon.rs`), tests `context-cli/tests/{daemon,guard}.rs`.
What D5 builds on:
- **API** (`context_api::connect`, feature `client`): `connect(ConnectOptions)
  -> Result<Connection, ErrorResponse>`; the connect error is the
  `ErrorResponse` (kind, message, `hints`), which front ends print.
  `ConnectOptions::new(store, program, tenant_kind)`, then:
  `daemon: DaemonMode` (`Off|Auto|Connect|Start`, `FromStr`, `NAMES`),
  `server`/`token` (an explicit server; no daemon logic), `tenant_name`,
  `tenant_kind`, `lifetime: Lifetime` (`OneShot|LongLived`), `local:
  LocalOptions {allow_fs, allow_graph_paths, render_cap, idle_evict}`, `wait`
  (in process `SessionConfig::lock_wait`; on the daemon `?wait_ms=` on every
  graph command), `start_timeout` (10 s), `self_hosts` (the caller runs
  `daemon run` itself), `daemon_args` (flags of a daemon it starts),
  `program` (named in hints), `events`, `load_hint_after` (1 s),
  `accept_other_protocol`. `connect::daemon_running(store)` (a held
  `.daemon.lock`) and `connect::parse_duration` are public.
- **`Connection`:** `route()` (`InProcess`, `Daemon {socket, daemon:
  DaemonInfo}`, `Server {url}`), `backend() -> Arc<dyn Backend>`, `remote()`
  (the `RemoteBackend`, for streamed reads), `control(Control)`,
  `register()`, `watch(Option<graph>, topics, on_event)`, `take_notes()`,
  `load_hint()`, `close()` (an in-process session saves), and for D5's
  long-lived front ends `open_channel(on_event)`, `channel_lost()` and
  `reconnect()` (below).
- **Lifetime.** `OneShot`: in process `keep_open: false`, save on write; on
  the daemon anonymous requests (no `hello`). `LongLived`: in process lease
  mode (`keep_open`, `lease`, `idle_evict`); on the daemon the client
  registers at `connect`, on an explicit `--server` with its first request
  (`RemoteBackend::register_lazily`: starting stays without a round trip),
  and every request carries the tenant secret. MCP (D5) uses `LongLived`
  with kind `mcp`.
- **Re-`hello` and retry policy (decision).** A request is resent only when
  it is known not to have run:
  - on `UnknownTenant` (also a 404 at the WebSocket handshake), which the
    daemon answers before the request runs, the client sends `hello` once
    more and resends the request; `take_notes` then says "registered again
    (pinned leases were lost)";
  - the renewal is serialized with the choice of credential: the old secret
    stays until the new registration is there, concurrent requests wait for
    the running `hello` and then use the new secret, and one `hello` serves
    them all (a registration generation tells whether a rejected secret was
    renewed meanwhile). A registered client never sends a request without
    its secret; `hello` itself carries only the token;
  - a transport failure is never retried. If it happened after the request
    was (perhaps) sent — anything but a failure to connect — a request that
    may change state (a mutating command, a streamed read, a control other
    than `status`) fails with `Io` whose message says that its outcome is
    uncertain (it may or may not have run) and that it was not retried;
    the caller decides after checking the graph;
  - so that "not sent" is known, the socket client keeps no idle
    connections (each request opens a fresh, checked connection), and the
    daemon reads a request's body before it answers `unknown_tenant`
    (`routes.rs` `identify`): closing the connection while the client still
    sent the body made the client see a broken pipe instead of the
    rejection.
- **Reconnect (decision, for D5).** A `Connection` keeps its route; a
  long-lived front end recovers at a request boundary (an MCP tool call):
  `channel_lost()` reports that the event channel opened by
  `open_channel(on_event)` broke (the watcher stores the error, logs it and
  ends; `EventWatcher::disconnected()` gives it for channels from `watch`),
  and `reconnect(&mut self)` routes anew by the mode (`start` starts the
  daemon again, `connect`/`auto` use a running one, `auto` runs in process
  only if none runs now, `off` opens a new session after the old one
  saved), registers again (a note says the pinned leases were lost) and
  reopens the event channel with the same handler. It resends nothing.
- **Events and waits.** A request's own events (`read_progress`, `wait`,
  `wait_end`) come through `Backend::execute_observed(request, sink)`: on the
  daemon or a server the client watches a WebSocket (topics `read_progress`
  and `wait`) for the events tagged with a fresh wire id, and when the reply
  arrives it still delivers what the socket already received; in process
  the session's progress. Waits that belong to no observed request go to
  `ConnectOptions::events`: the daemon starting or not answering yet
  (`wait` with reason `daemon_start`, graph `""`, `eta_ms` the remaining
  start timeout, at most once per second, then `wait_end`), and in-process
  file locks (`file_lock`, holder pid, no estimate). `watch(None, …)` opens
  a registered tenant's event channel without subscriptions (its pinned
  leases last while it is open). Host change: the `wait`/`wait_end` of an
  anonymous request go to `HostConfig::events` (subscribers of the `wait`
  topic), as its read progress already did.
- **Errors and hints**, built in `context-api`:
  - `DaemonUnavailable`: `daemon unavailable for store S: <reason>`;
    hints: details (the socket's error, `started <host> daemon run (pid
    P)`), the last 8 lines of `.daemon.log` when a started daemon failed or
    a running one does not answer, `to run without a daemon: P --daemon off
    …`, `to troubleshoot: P daemon run --store S --foreground; P daemon
    status`; plus `to start one` (mode `connect`) or `install context-http
    … next to <exe> or on PATH` (no daemon host).
  - `DaemonIncompatible`: daemon and client version, protocol and pid; hints:
    why it is busy (tenants, loaded graphs), `to wait`, `to replace it now:
    P daemon stop --force`, `--daemon off`.
  - In process, `Locked` on a graph while the daemon runs: `graph g is
    locked by the store daemon (pid P)`, hints: run without `--daemon off`,
    `P close g`.
  - An `invalid_input` naming an unknown field or variant (requests deny
    unknown fields) gets a version hint naming the daemon's and the client's
    versions and `daemon stop`.
- **Socket checks** (`client::unix::connect_checked`, on every HTTP and
  WebSocket connection to the socket, before anything is sent): the path is
  a socket owned by the expected uid (lstat), and the peer runs as that uid
  (`SO_PEERCRED` / `getpeereid`). A mismatch fails `connect` with
  `DaemonUnavailable` at once.
- **"Running" and probing (decision).** A shared try-lock on
  `.daemon.lock`; the lock is checked before the socket path is derived, so
  a free lock means no daemon (even where no socket path can exist: a long
  store path without `XDG_RUNTIME_DIR`), and a socket left there is never
  connected to. Lock held but no answer: wait up to the start timeout, then
  `DaemonUnavailable` with the log tail. Once the lock was seen held, a
  lock that becomes free during the wait means that daemon stopped: modes
  `auto` and `connect` fail with `DaemonUnavailable` ("held … and stopped
  before it answered", with hints), never a run in process; mode `start`
  starts a new one. `context-http`'s `Daemon::bind` likewise derives the
  socket path before it creates `.daemon.lock`, so a start that cannot have
  a socket leaves no lock file.
- **Start.** Create the store (0700) if missing, take
  `.daemon.start.lock` (polled up to the start timeout), probe again, choose
  the host (the caller if `self_hosts`, else `context-http` in the caller's
  directory, else the first on `PATH`, made absolute), spawn `<host> daemon
  run --store <canonical store> <daemon_args>` with `setsid`, stdin and
  stdout on `/dev/null`, stderr appended to `.daemon.log` (0600), the store
  as working directory and only `PATH`, `HOME`, `XDG_RUNTIME_DIR`,
  `RUST_LOG`; wait until `/v1/health` answers; a thread reaps the child. If
  the child exits and no daemon answers, it is spawned once more (a
  concurrent probe of the lock can make a starting daemon see it taken),
  then `DaemonUnavailable` with the log tail.
- **Version check** on `/v1/health`: another protocol is replaced only in
  mode `start` when idle (`status`: no loaded graph, no running or queued
  request) by an unforced `shutdown`, a wait for the lock, and a start;
  otherwise `DaemonIncompatible`. Same protocol, another version or
  `build_id`: one note. `context_api::daemon::build_id()` is shared by the
  daemon and the client. Test hooks (hidden): `daemon run --report-protocol N
  --report-build-id ID` (`DaemonConfig::report_protocol`,
  `report_build_id`); `Host::hello` compares with the reported protocol.
- **CLI.** Global `--daemon` (env `CONTEXT_DAEMON`, default `auto`; replaces
  `--local`), `--wait` and `--daemon-timeout` (env `CONTEXT_DAEMON_TIMEOUT`).
  Subcommands `daemon start|stop|status|run|listen|unlisten|token`, `lease`,
  `release`, `close`; shell `:daemon MODE`, `:local` (`:daemon off`),
  `:status` (with the daemon's status), `:lease G [shared|exclusive]`,
  `:release G`, `:close G`; `shell --graph-idle D` (`idle_evict`). Progress
  and wait lines are drawn by one display per command (`progress.rs`); the
  shell forwards connection waits through a `Relay`. Debug-build test hooks
  (environment): `CONTEXT_TEST_NOT_A_DAEMON_HOST`, `CONTEXT_TEST_LOAD_HINT_MS`,
  `CONTEXT_TEST_SOCKET_UID`.
- **Choices where the plan was open:**
  - `--daemon` on the command line wins over `CONTEXT_SERVER`; `--server`
    and `--daemon` both on the command line are a usage error.
  - `daemon stop` and `daemon status` connect with `accept_other_protocol`
    (a note instead of `DaemonIncompatible`), so the hint `daemon stop
    --force` works on an incompatible daemon; they ignore `--server`, like
    `lease`, `release`, `close` and the other `daemon` commands.
  - A one-shot `lease` registers a tenant for the command; without an event
    channel the daemon caps the lease at `lease-idle`, which the output says.
    `release` acts only for its own tenant (leases belong to the client), so
    both are mainly useful in the shell, whose channel stays open.
  - `daemon start` passes `--save`, `--lease-idle`, `--exclusive-idle`,
    `--graph-idle`, `--idle-exit`, `--max-queued` to a daemon it starts; a
    running daemon keeps its settings (a note says so).
  - `context-cli daemon run` takes the flags of `context-http daemon run` as
    trailing arguments, the store being the global `--store`.
  - The in-process shell runs in lease mode, so `:save` is gone: every write
    saves.
  - Wait line: `waiting for G: write by KIND:NAME (~ETA left), N ahead`
    (`N` is the event's `position`); without an estimate the time is
    omitted; a pid holder is `pid N`, an anonymous one `an anonymous
    client`; the daemon starting is `waiting for the daemon to start (~Ns
    left)`. On a terminal it is redrawn in place, otherwise each new wait
    is printed as a line; progress is drawn only on a terminal. Errors
    carrying a holder print `held by: …` with its estimate.
  - The load-time hint is printed once per command, and once per shell
    session.
  - `context-cli mcp` keeps its in-process and `--server` modes until D5.
  - The guard (`tests/guard.rs`) scans `tools/*/*/src` without test modules
    (a `#[cfg(test)]` attribute followed by `mod tests { … }` or `mod
    tests;`; other `#[cfg(test)]` items do not hide the code after them)
    for `Session::new(`, `RemoteBackend::{new,unix}`, `UnixStream::connect(`,
    `EventStream::connect`, `Agent::with_parts(`; it allows the daemon
    crate's own client (`context-http/src/admin.rs`, `serve` attaching) and
    `context-mcp/src/lib.rs`'s `Session` until D5, and fails on a stale
    exception.
- Tests: `context-cli/tests/daemon.rs` covers every bullet of the D4 row of
  §8 (plus re-registration after a daemon restart, `--wait` in process, a
  daemon that stops while `auto` waits for it, a free lock on a long store
  path, and a lost event channel followed by `reconnect`);
  `tests/guard.rs` (with a unit test of the test-module stripping); unit
  tests of the wait text and line mode (`progress.rs`), of the version
  hint, of concurrent requests during a re-`hello` and of an uncertain
  write (`client.rs`, against a mock HTTP server), and of the lazy
  registration on a server (`connect.rs`). Updated tests use
  `--daemon off` where they used `--local`, and an in-process command that
  meets `serve`'s lock now needs `--daemon off` (under `auto` it uses the
  daemon).

**D5 (MCP as a client) — done.** Files: `context-mcp/src/{client,lib,main,params,server}.rs`
(`client.rs` is new), `context-mcp/Cargo.toml` (`context-api` with feature
`client`; no `context-http`), `context-cli/src/mcp.rs`, `.mcp.json`
(`--daemon start`), tests `context-mcp/tests/{daemon,tools}.rs`,
`context-cli/tests/{guard,mcp_proxy}.rs` (the `context-mcp` exception is gone).
What D7 and DOC rely on:
- **Binary and config.** `context-mcp --daemon off|auto|connect|start`
  (env `CONTEXT_DAEMON`, default `start`), `--daemon-timeout` (env
  `CONTEXT_DAEMON_TIMEOUT`, default 10 s), `--allow-fs`, `--max-output`,
  `--allow-delete`, `--render-cap`. No `daemon` subcommand and no dependency
  on `context-http`; the daemon it starts is the `context-http` next to the
  binary or on `PATH`. `McpConfig` gained `daemon`, `start_timeout` and
  `tenant_name` (default `pid-<pid>`; the name other tenants see in waits:
  `mcp:pid-1234`). `context-cli mcp` takes `--daemon` (default `start` for
  it, not `auto`) and still proxies `--server`.
- **`ContextServer`.** `new(config)` builds a `DaemonClient` (backend and
  `Controls`); `with_backend(backend, config)` serves the same tools over any
  `Backend` (proxy, or D7's daemon `Session`). Without
  `with_controls(Arc<dyn Controls>)`, `context_daemon`, `context_open_graph`
  and `context_close_graph` return an error. `Controls` (`daemon(action)`,
  `control(Control)`, `take_notes()`, `shutdown()`) is the seam a host
  implements for its own tenant. `serve_stdio(server)` serves any server and
  calls `server.shutdown()` at the end (releases leases).
- **Tools added:** `context_daemon {action: status|start|stop}` (`status`
  never starts a daemon: `ok.daemon` has `running`, `mode`, `store`,
  `connected`, `socket`, and `status` or a `hint`), `context_open_graph
  {graph, mode, ttl}` (a pinned lease), `context_close_graph {graph,
  unload}` (`release`, or `close` with save, which waits for running
  requests). `context_delete_graph` is unchanged (`--allow-delete`, checked
  in the client).
- **Connection.** `DaemonClient` connects lazily before the first graph tool
  call (`ConnectOptions`, kind `mcp`, `LongLived`), so starting the server
  touches no store. Before every call a lost event channel or an unreachable
  daemon makes it `reconnect()`/connect anew; a request that failed with
  `Io` "cannot reach …" (not sent) is repeated once, an uncertain `Io` (sent,
  then broken) is returned as is and never retried. Failed start attempts
  are spaced 2 s (mode `start`): a call inside the interval returns the
  previous error. Errors are `isError` results with the API's `hints` plus a
  hint for `--daemon off` in `.mcp.json`; the server keeps serving and holds
  no graph. Reconnect and re-`hello` notes become extra `note: …` text
  blocks after the result.
- **Progress.** A call with a progress token gets `notifications/progress`
  from its own request's events only: read progress (`input 2/5 · ETA …`)
  and waits as messages without total (`waiting for the daemon to start (~8s
  left)`, `waiting for g: write by mcp:pid-1234 (~1m 10s left), 1 ahead`;
  no time when there is no estimate). Read progress of one client never
  reaches another.
- **Policies in the client.** `files` are read by the MCP server under its
  `--allow-fs` (relative paths below it; `..` and absolute paths outside are
  `forbidden`) and sent as texts labelled with the path; the daemon never
  sees `Input::File`. `--allow-delete` and `--max-output` as before; graph
  names must be plain store names.
- **End of the process.** `shutdown()` releases the graphs the server used
  and closes the connection; the daemon outlives it. The tenant itself stays
  listed (without event channel) until its idle time; only its leases are
  released.
- **Tests.** `context-mcp/tests/daemon.rs` drives the real binary with a raw
  JSON-RPC client (every stdout line must parse): one test per D5 bullet of
  §8 (`--daemon off` runs the in-process tests of `tests/tools.rs`, which use
  `McpConfig { daemon: Off }`). They need `context-http` next to the binary
  (built on demand by the test if absent). Unloaded graphs disappear from
  the daemon's `status`.

**D7 (MCP over HTTP) — done.** Files: `context-http/src/{mcp,routes,state,daemon,lib}.rs`
(`mcp.rs` is new), `context-http/Cargo.toml` (adds `context-mcp` and `rmcp`
with the streamable-HTTP server transport; `cargo tree -p context-mcp -e
normal` has no `context-http`), `context-mcp/src/server.rs`, test
`context-http/tests/mcp_http.rs`. What DOC relies on:
- **Route.** `/v1/mcp` (any method) is in the shared route table, so the
  socket (admin scope, `identify`) and every public listener (`auth` with a
  client token, then the origin and host guard) serve it. rmcp's own host
  check is off (the listener's guard decides); its body limit is `--max-body`
  and its SSE keep-alive is the daemon's keep-alive.
- **Sessions are tenants.** `initialize` registers a tenant of kind
  `mcp-http` through the same `AppState::register` as `hello` (bound to the
  request's token; name `<token name>:<client>`, `<client>` without a token,
  pid 0); the `Mcp-Session-Id` is a separate random value (`tokens::generate`)
  that `Sessions` maps to the tenant, and it is removed with the tenant
  (DELETE, reaper, revoke, sweep), so the map does not grow. rmcp logs the
  id; the tenant secret is never given to it. The `Authorization` header
  carries the client token on every request, never the session id, and a
  session id sent as a bearer credential is refused.
  `Sessions` is the rmcp session manager over rmcp's local session workers
  with their own keep-alive off, so only the host's tenant rule ends a
  session (§5.2): the `GET` stream is the tenant's event channel
  (`Host::open_channel`, closed when the stream is dropped; a `GET` with
  `Last-Event-ID` for the standalone stream, which rmcp routes to `resume`,
  opens a channel too, while resumes of a request's stream do not; the
  host counts channels one by one, so the old stream closing after the new
  one opened leaves the tenant's channel open), every request
  counts as activity, `DELETE` ends the tenant and releases its leases
  before it answers `202`, and an ended session (`DELETE`, idle, revoked
  token, daemon exit) is `404` for `POST`, `GET` and `DELETE`, after which
  `initialize` starts a new one. The reaper tick also removes sessions whose
  tenant ended, so their workers and streams stop; a revoked token or a
  stopped listener also cuts the streams of its requests; the exit sequence
  ends all sessions after the WebSockets close. A session id with another
  token than its creator's is `404` (§5.10).
- **Tools.** `ContextServer::for_backend` (new, on a template built once) is
  built per rmcp `get_service` call over the session's backend: commands go
  through `AppState::execute_blocking` (the code of `execute_as`, now shared:
  token permission, trace-log refusal, log line), so `delete` and overwrites
  need the token's `delete` permission, writes `write`, and on the socket
  every command runs. `McpConfig` is the daemon's: `allow_delete` on (the
  tool is listed; the token decides), `allow_fs` off, the stdio defaults for
  `--max-output`, the daemon's `--render-cap`. `ContextServer::without_files`
  (new) removes the `files` property from every tool schema; a `files`
  argument sent anyway is refused (`forbidden`). The tool list otherwise
  equals the stdio server's (same descriptions).
  `context_open_graph`/`context_close_graph` are controls of the session's
  tenant within the token's permissions (`lease`, `release`, `close`);
  `context_daemon` reports `status` (as the token may see it) and answers
  `start` the same way; `stop` is refused (use the socket).
- **Events.** Read progress and waits reach the client as
  `notifications/progress` of its call (a progress token is needed, as with
  stdio), delivered by rmcp on that call's stream. The `GET` stream is the
  tenant's liveness: the host's other events for the tenant (`graph_changed`,
  `saved`, `graph_busy`) are not forwarded as MCP messages, since the plan
  defines no MCP form for them (not invented); the stream carries rmcp's
  priming event and keep-alives.
- **Protocol versions.** `initialize` always creates a session (rmcp serves
  it statefully). A client that negotiates only the stateless 2026-07-28
  protocol has no session: its requests run as anonymous callers with the
  token's permissions (an implicit lease per request).
- **Choices where the plan was open.** Tenant name and pid as above (the
  client's `clientInfo` is not available when the tenant is registered, and
  `Host` cannot rename); the session is created before the handshake, and a
  session without `initialize` ends by rmcp's 60 s init timeout.
- Tests: `tests/mcp_http.rs`, one per D7 bullet of §8: initialize, list and
  `context_search` with rmcp's client over the socket and over a listener
  with a token; missing, unknown and revoked tokens and foreign `Origin`
  values; the tool list against a stdio `ContextServer` (equal after
  removing `files`) and `files` refused; `delete` and overwrite without the
  `delete` permission, writes without `write`; a read through `/v1/mcp` seen
  by a stdio-mode tenant (`DaemonMode::Connect`) without a reload, with
  progress notifications at the rmcp client; `DELETE` releasing the leases
  at once and 404 afterwards; the idle session ending after a shortened
  `lease-idle` (404, then a new `initialize` works); an open `GET` stream
  keeping session and pinned lease alive for four `lease-idle` periods, and
  the session ending after the stream closes; the daemon exiting with a
  stream open; a `GET` reconnected with `Last-Event-ID: 0` keeping
  `channel_open` and the pinned lease for several `lease-idle` periods
  (also when the old stream closes after the new one opened), then `DELETE`
  releasing it; at the default log level the daemon log holds no token, a
  session id is refused as a bearer credential on `/v1/execute` and `/v1/mcp`,
  and without the token it gives no access.

**DOC — done.** The READMEs of `context-api`, `context-cli`, `context-http`
and `context-mcp`, and `04_CLIENT_SHELL.md` and `05_MCP.md`, describe the
store daemon and its lifetime, the `--daemon` modes (CLI default `auto`,
`context-mcp` and `context-cli mcp` `start`), the daemon hosts, the error
hints, `context-cli daemon start|stop|status|run`, per-client tokens and their
`query`/`write`/`delete` permissions, `/v1/mcp` (sessions, `GET`, `DELETE`,
`404`, no `files`), the `.mcp.json` setup and the `?token=` deprecation
(removed in the next release). `PROTOCOL_VERSION` stays 1. Every flag, route
and tool name was checked against the binaries' `--help`, the route table and
the tool definitions. The `context-mcp` README's lock statement (P6) is
replaced by the lease and file-lock behaviour.

**Manual validation (§9) — run 2026-12-07 from a VS Code chat.** Tools
installed from `main` at 36cb9b5 (all `0.1.0`). Chat 1 was the VS Code chat's
own `context-mcp` (stdio, `.mcp.json`); chats 2 and 3 (and a fourth for the
second read) were further `context-mcp` processes with the same arguments,
driven over stdio with progress tokens; the HTTP MCP client of step 19 was
`curl` speaking streamable HTTP. Steps 10–12 read `Cargo.lock` (274 KB) and
`research/20261127_HASSE_RESEARCH/CONVERSATION.md` (173 KB) into `test`
(inputs 2428 and 2429; the graph grew to 387,964 vertices).

| Step | Result |
|------|--------|
| 1–4 | ✅ same version, `test` present, no daemon, `.mcp.json` uses `start` |
| 5 | ✅ in process, 2.2 s, load hint once, no daemon afterwards |
| 6 | ✅ first call 2.0 s (the daemon loads `test`), then 6 ms, no hint |
| 7 | ✅ `Locked` by the daemon with both hints, exit 1 |
| 8 | ✅ one `daemon run` (≈ 290 MB), three `context-mcp` (≈ 11 MB each) |
| 9 | ✅ three `mcp` tenants, each with a shared lease, one loaded graph |
| 10 | ✅ a search during the 274 KB read answered in 0.0 s |
| 11 | ✅ "waiting for test: write by mcp:pid-… (~2m 15s left), 1 ahead", equal to the reader's own ETA; ❌ the queued request's progress interleaves "input · ETA estimating…" with a growing total (M1) |
| 12 | ✅ text of the new input found in 0.0 s without a reload |
| 13 | ✅ `close test` unloads; ❌ the reloading search (4.4 s) sends no "loading graph" progress (M2) |
| 14 | ✅ the closed chat's tenant is gone at once (F2), not only after `--lease-idle` |
| 15 | ✅ after `kill`, chat 1's search starts a new daemon and succeeds ("reconnected; registered again") |
| 16 | ✅ graph unloaded ≈ 75 s after the last request, daemon exited 2 min later, `.daemon.sock` removed |
| 17 | ✅ `serve` prints the generated token; `token issue reader --permissions query` works |
| 18 | ✅ `reader`: search 200, `read` 403; after `revoke` 403; no token 401 |
| 19 | ✅ `/v1/mcp` search equals the stdio result, tenant ends on `DELETE`; ❌ `daemon status` shows `mcp-http:mcp-http:default:…` and `pid 0` (M3) |

The findings are tasks M1–M3 of
[20261204_PLAN_DAEMON_FOLLOWUPS](20261204_PLAN_DAEMON_FOLLOWUPS.md) §5.
Not checked here: VS Code's own rendering of progress, and an HTTP MCP server
added in VS Code itself (step 19 used `curl`).

## 11. Follow-ups

Planned in [20261204_PLAN_DAEMON_FOLLOWUPS](20261204_PLAN_DAEMON_FOLLOWUPS.md):
removing `ApiError::Locked`'s `holder`, ending a tenant when its client exits, a tenant limit per token,
`/v1/mcp` tenant names from `clientInfo`, the root
`README.md`, a lock-release test, and stale build directories.

Done (decision Q1 of the follow-ups, F5): the `?token=` query credential of
`/v1/ws` is removed. A query string is never a credential; such a request is
treated as having no token (401 on a public listener).

Not planned yet: Windows named pipes for the daemon modes (§5.1).
