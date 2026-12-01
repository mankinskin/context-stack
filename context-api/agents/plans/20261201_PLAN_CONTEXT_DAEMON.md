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
- **Auto-start:** `context-cli daemon start` (and any client in
  `--daemon auto` mode) takes `<store>/.daemon.start.lock`, checks again,
  spawns `daemon run` detached (setsid, stdio to `<store>/.daemon.log`),
  and waits for the health check. Only one of several clients starting at
  once spawns a daemon.
- **Version mismatch** (for example after `cargo install`): if the running
  daemon is idle (no tenants), the client asks it to shut down and starts
  the new binary. Otherwise the client uses it and warns once.
- **Network access:** loopback only, with the token always required. Unix
  domain sockets are an optional later step.
- **Exit:** the daemon exits after `--idle-exit` (default 15 min) with no
  tenants and no loaded graphs. It saves dirty graphs first, then removes
  its discovery file.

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
| `shared` (default, taken implicitly on first use) | queries, and reads that queue on the graph's writer slot | other shared tenants query concurrently; their reads queue (no `Locked` error) |
| `exclusive` | everything, including `close`, `delete` and `import --overwrite`; reads without queuing behind others | requests get `Busy { holder, since }`, or wait up to `wait` if the request asks to |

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
  file.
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
| `hello {name, kind, pid}` → `{tenant_id, daemon}` | register a tenant |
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

MCP tools: `context_daemon_status`, `context_open_graph` (lease),
`context_close_graph` (release, or close with an exclusive lease). An MCP
server registers as a tenant and leases each graph it uses as shared. When
the stdio session ends, its leases are released.

### 5.5 MCP as a client

- `context-mcp --daemon auto` becomes the default (and goes into
  `.mcp.json`): discover or start the daemon, `hello`, then forward every
  tool call through the existing `RemoteBackend` (the proxy path in
  `context-cli/src/mcp.rs`). The process needs a few MB.
- `--daemon off` keeps today's in-process lease mode. `--server URL` stays
  an explicit proxy.
- **Read progress** reaches the MCP client through the tenant's event
  stream (request id), as in remote CLI reads.
- **If the daemon dies:** the MCP client restarts it once. It retries the
  failed request only if the request is a query; reads are not retried,
  and the error says so.

### 5.6 Rejected alternatives

| Alternative | Why not |
|---|---|
| Keep each process's own copy, plus idle eviction only | still N copies and full reloads after every save (P1, P2) |
| mmap'd shared snapshots | needs a new file format, which is a data-model change |
| MCP streamable HTTP endpoint only (`/v1/mcp`) | agent hosts start stdio servers and cannot start the daemon. It can be added to the daemon later as an extra endpoint. |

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
| D3 | Daemon: `.daemon.lock`/`.daemon.json`, tenant registry with WS heartbeat, control routes, idle timers, idle exit, shutdown | D2 | `context-http/src/{state,routes,ws,lib}.rs`, `context-cli/src/{serve,daemon}.rs` |
| D4 | Clients: store-level discovery, auto-start with the start lock, version check, `RemoteBackend` control calls, CLI `daemon` / `lease` / `release` / `close` subcommands, shell commands | D3 | `context-api/src/client.rs`, `context-cli/src/{backend,args,shell,main}.rs` |
| D5 | MCP as a tenant: `--daemon auto|off`, `hello`/lease per graph used, control tools, progress through tenant events, restart-once policy, `.mcp.json` | D4 | `context-mcp/src/{lib,main,server,params}.rs`, `context-cli/src/mcp.rs`, `.mcp.json` |
| D6 | Fallback hardening: idle eviction and lock waiting in `Session` lease mode | D2 | `session.rs` |
| U | Usability fixes U1–U7 | — (U7 routing after D4) | see §6 |
| DOC | U8, and update `05_MCP.md` and `04_CLIENT_SHELL.md` | D5 | READMEs, plan files |

## 8. Verification

| Task | Tests and checks |
|---|---|
| D1 | Serde round-trip tests for every control request and reply; the bindings change only by additions (`git diff packages/context-types`). |
| D2 | Session unit tests: two shared holders query concurrently while a read runs (a query returns before the read ends); a second read queues and succeeds; `Busy` for a non-holder while another tenant holds an exclusive lease, and success after `release`; `close` by the exclusive holder saves and releases the file lock, so a fresh `GraphStore::open(Exclusive)` succeeds; idle unload after a shortened timeout; an expired TTL releases leases. |
| D3 | `context-http` integration tests (pattern of `tests/lock_and_discovery.rs`): only one daemon per store when two are started at once; `.daemon.json` is written and removed; a dropped WebSocket releases its tenant's leases; `status` lists tenants, leases and loaded graphs; idle exit saves and removes discovery; `shutdown` is refused while others hold leases, unless forced. |
| D4 | CLI tests: auto-start from a cold store; a stale `.daemon.json` (dead pid) is replaced; a version mismatch with an idle daemon restarts it; one-shot commands are routed to the daemon and finish without a local load (on `test`, well under the 2.2 s load time); `--local` against a loaded graph gets `Locked` with the URL hint. |
| D5 | MCP tests (`context-mcp/tests/tools.rs`, raw JSON-RPC client): two stdio MCP servers share one daemon; a read through A is visible to B on its next call, with no reload; A's read progress reaches A only; ending A's stdio releases its leases (`status`); control tools work; `--daemon off` runs the existing lease tests. |
| D6 | The existing `leased_sessions_share_graphs` test, plus eviction and lock-wait tests. |
| U | Unit and snapshot tests per fix; `context-cli --format json stats test` without `--detail` ≤ 2 KB; `vertex g #3` in the shell resolves `#3`; `@3` equals `#3`; `text` of an input equals the file (and its lines, for line ranges). |
| Manual run on `test` | Three VS Code chat sessions use `test`: one daemon at about 300 MB plus MCP clients of a few MB each (`ps -o rss`). A read in one chat does not block searches in another, and none of them reloads. `context-cli daemon status` shows the tenants and leases. Closing the graph from the shell unloads it, and the next search loads it again. |
| all | `cargo test -p context-api -p context-cli -p context-mcp -p context-http`; `cargo build --workspace --all-targets --exclude context-editor-kernel --exclude sandbox-app`. |

## 9. Results

(to be filled during implementation)
