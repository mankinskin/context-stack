# context-mcp

MCP server for context-engine graphs. Agents index text into named graphs
and explore them through typed tools. The server is a client of the store
daemon, so its graphs are shared with every other agent, the CLI and the
shell; it holds no graph itself. The tools answer whether and where a string is in the graph, the vertices it is
composed of and the larger vertices (parents) that contain it.

- Library: `context_mcp::{McpConfig, ContextServer, DaemonClient, run_stdio}`;
  the `context-mcp` binary is a thin stdio wrapper.
- No daemon of its own: `context-mcp` has no `daemon` subcommand and does not
  depend on `context-http`. The daemon it starts is the `context-http` next to
  the binary or on `PATH`.
- Every tool returns the `context_api::Response` JSON as compact text:
  `{"ok": {...}}` or `{"error": {"kind", "message", "hint"}}`. API errors are
  tool results with `isError: true` (not protocol errors).
- stdout is reserved for MCP JSON-RPC; logs go to stderr (`CONTEXT_LOG` or `RUST_LOG`; default `context_mcp=info,warn`).
- A public-listener token should be issued per external MCP client. `/v1/mcp`
  names a tenant from the token name and `clientInfo.name`; its live-tenant
  cap and lifecycle are in the [context-http README](../../http/context-http/README.md#store-daemon).
- Telemetry settings and removed legacy logging variables are documented in
  [context-telemetry](../../../context-telemetry/README.md).
- Built on `rmcp` 3: clients may open with `initialize` or with the
  2026-07-28 `server/discover` lifecycle. A `server/discover` probe without
  request `_meta` gets an error and the connection stays open for
  `initialize`.

Plan: `context-api/agents/plans/20261126_PLAN_CONTEXT_TOOLS/05_MCP.md`.

## Run

```bash
cargo run -p context-mcp -- --store ./.context-engine --allow-fs .
```

| Flag | Default | Meaning |
|---|---|---|
| `--store DIR` | `./.context-engine` (env `CONTEXT_STORE`) | directory of `<name>.ctx` graphs |
| `--daemon MODE` | `start` (env `CONTEXT_DAEMON`) | `start`: connect on the first graph tool call and start the daemon if none runs; `connect`: a running daemon is required. There is no in-process mode (`off` and `auto` are rejected); a daemon that fails is an error result, never a fallback |
| `--daemon-timeout D` | `10s` (env `CONTEXT_DAEMON_TIMEOUT`) | how long a first call waits for the daemon to start or answer |
| `--allow-fs DIR` | off | read `files` inputs below `DIR` in this server (relative paths resolve against it); the daemon never reads files |
| `--max-output SIZE` | `32KiB` | byte budget of one tool result (`32768`, `64KiB`, `1MiB`) |
| `--allow-delete` | off | register `context_delete_graph`; allow `overwrite: true` and log deletion |
| `--render-cap N` | `200` | hard vertex cap of `context_render` |

Graphs are addressed by store name only (no paths).

## Store daemon

One daemon per store keeps its graphs loaded for all clients and queues their
writes. Each `context-mcp` process is one client (a tenant) of it.

- **Connect.** The first graph tool call connects (`start`) and starts the
  daemon if none runs. Creating the server touches no store, and
  `context_daemon {action: status}` never starts a daemon.
- **Lifetime.** The daemon exits after `--idle-exit` (15 min) without loaded
  graphs and running requests. Implicit leases end `--lease-idle` (10 min)
  after the client's last request. The server's tenant keeps an event channel
  open, so its pinned leases last while the server runs. When the process
  exits, its graphs are released; the daemon outlives it.
- **Leases.** `context_open_graph {graph, mode, ttl}` keeps a graph loaded for
  this server: `mode` is `shared` (default) or `exclusive` (others get `busy`
  until it is released), and `ttl` is in seconds. `context_close_graph {graph,
  unload}` releases the lease; with `unload` it also saves the graph and
  unloads it, after running requests of other clients have finished.
- **Stop.** `context_daemon {action: stop}` is refused while other clients hold
  leases or run requests (`context-cli daemon stop --force` overrides that).
- **Waits.** A call queued behind another client's write reports the wait as a
  progress message, e.g. `waiting for repo: write by mcp:pid-1234 (1m 10s
  left), 1 ahead`; without an estimate the time is left out.
- **Errors.** A daemon that cannot start or does not answer makes the call return
  `isError: true` with the API's hints (`context-cli daemon status`, the
  daemon's log or its last lines; never `--daemon off`). The server keeps serving and loads no graph itself. A call within 2 s of a failed
  start returns that error again. A daemon of another protocol is replaced only
  when it is idle and the mode is `start`.
- **Files.** `files` inputs are read by this server under `--allow-fs`, and the
  text is sent to the daemon. The daemon never reads files.

## Client configuration

The repository's `.mcp.json` starts one stdio server per chat session. Its
paths are absolute, and the daemon mode is written out (`start` is the
default):

```json
{
  "mcpServers": {
    "context": {
      "type": "stdio",
      "command": "context-mcp",
      "args": [
        "--store", "/absolute/path/to/repo/.context-engine",
        "--daemon", "start",
        "--allow-fs", "/absolute/path/to/repo"
      ]
    }
  }
}
```

`context-mcp` must be on `PATH` (or given as an absolute path in `command`); the
`context-http` that hosts the daemon is found next to it, or on `PATH`.

A client that speaks MCP over HTTP connects to `/v1/mcp` of the store's daemon
instead of starting this binary; see [MCP over HTTP](../../http/context-http/README.md#mcp-over-http-v1mcp).

VS Code `.vscode/mcp.json`:

```json
{
  "servers": {
    "context": {
      "type": "stdio",
      "command": "context-mcp",
      "args": ["--store", "${workspaceFolder}/.context-engine", "--daemon", "start", "--allow-fs", "${workspaceFolder}"]
    }
  }
}
```

Claude Desktop style: the same `command`/`args` under `"mcpServers"`.

## Tools

| Tool | Parameters | Result |
|---|---|---|
| `context_list_graphs` | — | `ok.graphs.graphs[]` |
| `context_graph_info` | `graph` | `ok.graph` (counts stored in the graph header: vertices, atoms, composites, inputs, chars, generation) |
| `context_create_graph` | `graph`, `texts?`, `split?`, `overwrite?` | `ok.graph` (empty graph) or `ok.read` (with texts) |
| `context_read` | `graph`, `texts?`, `files?`, `split?`, `create?` | `ok.read` (per input: id, label, vertex, chars) |
| `context_search` | `graph`, `query`, `view?` (`summary`), `limit?` (20), `label_width?` | `ok.search` |
| `context_vertex` | `graph`, `vertex` (`"#123"` = index, else exact text), `limit?` (parents, default all), `label_width?`, `span?` | `ok.vertex` |
| `context_render` | `graph`, `format?` (`mermaid`), `root?`, `depth?`, `label_width?` | `ok.render`; refused with `too_large` over the render cap |
| `context_delete_graph` | `graph` (only with `--allow-delete`) | `ok.deleted` |
| `context_daemon` | `action?` (`status` default, `start`, `stop`) | `ok.daemon`: `running`, `mode`, `store`, `connected`, `socket` and `status`, or a `hint` |
| `context_open_graph` | `graph`, `mode?` (`shared` default, or `exclusive`), `ttl?` (seconds) | the lease |
| `context_close_graph` | `graph`, `unload?` (save and unload instead of releasing the lease) | the release or close result |
| `context_help` | — | short usage guide |

Search views:

- `summary` — is the query in the graph, and where (a vertex, inside a host
  vertex, a partial match, or not found);
- `parents` — direct parent vertices with offsets, `parents_total` counts
  all of them;
- `path` — the raw search path.

Labels and spans (`context_search`, `context_vertex`, `context_render`):

- `label_width` — a number of chars (default 80) or `"full"` for the whole
  text; a cut label has `"label_truncated": true`;
- `span` (`context_vertex`) — `{"start": A, "end": B}`: the vertex label is
  its chars `A..B` (end exclusive), to read a long text in pieces; a span
  beyond the vertex width is an `invalid_input` error that names the width.

Removed in the transport scope cleanup, so they are not tools any more: the
search views `contexts` and `occurrences` (an `unknown variant` error), the
`stats` result of `context_graph_info` (it returns `ok.graph`) and the `width`
parameter (not in the schema; the typed tools ignore arguments outside their
schema). `context_execute` takes a raw `Request`, whose commands reject
unknown fields; `read` accepts `"dry_run": false` from older clients and
refuses `true` (see
[context-api](../../../context-api/README.md#compatibility)).

Render formats: `mermaid`, `dot`, `ascii`, `ascii_dag`, `json`. The tool never
forces the gate: render a subgraph with `root` and a small `depth` instead.

### Output budget

Results larger than `--max-output` are shortened item-wise (parents,
composition, inputs, graph lists, render text/graph, and long vertex
labels, e.g. after `label_width: "full"`), halving the largest list or
label until the JSON fits, and marked:

```json
{"ok": {...}, "truncated_output": true,
 "truncated_items": {"/ok/vertex/token/label": {"kept_bytes": 16384, "total_bytes": 98304}},
 "truncated_hint": "... ask for fewer items (limit), a smaller label_width, a part of a long vertex text (span), or render a subgraph with root and depth"}
```

A shortened label also gets `"label_truncated": true` in its token; read
the rest with `span`.

The JSON is re-serialized, never cut mid-way (shortened results have sorted
keys). If nothing can be shortened, the result is a `too_large` error.

### Progress

A tool call that sends a progress token (`"_meta": {"progressToken": ...}`)
forwards the daemon's request progress as `notifications/progress`:

```json
{"method": "notifications/progress", "params": {"progressToken": 1,
 "progress": 1.2, "total": 65.2, "message": "reading 2/5 chapter-02.txt · 1m 04s left"}}
```

- `progress` is elapsed seconds; `total` is elapsed plus the daemon's
  remaining-time estimate. The message is the shared `ProgressView` text.
  The daemon phases are `loading`, `reading`, `running`, `saving` and
  `blocked`; `starting` is client-side. Reading amounts are chars, and
  loading/saving amounts are bytes. A blocked request reports why and who
  holds it up; progress counts blocked time too.
- At most one notification per 250 ms is sent; intermediate updates are
  coalesced. `progress` is kept strictly increasing as required by MCP.
  No terminal notification is synthesized; the tool result marks completion.
- A tool call without a progress token gets no notifications. Request
  progress is observed on a per-request WebSocket route with an
  `ObserveToken`; it is not graph-wide or forwarded as a tenant event.
  See [context-api](../../../context-api/README.md#daemon-files) for
  `ProgressView` and the HTTP README for the wire protocol.

### Example calls

```json
{"tool": "context_create_graph", "arguments": {"graph": "repo", "texts": []}}
{"tool": "context_read", "arguments": {"graph": "repo", "files": ["src/lib.rs", "src/main.rs"]}}
{"tool": "context_search", "arguments": {"graph": "repo", "query": "fn parse_"}}
{"tool": "context_search", "arguments": {"graph": "repo", "query": "Result<", "view": "parents", "limit": 5}}
{"tool": "context_vertex", "arguments": {"graph": "repo", "vertex": "#36", "label_width": "full"}}
{"tool": "context_vertex", "arguments": {"graph": "repo", "vertex": "#36", "span": {"start": 0, "end": 2000}}}
{"tool": "context_render", "arguments": {"graph": "repo", "root": "impl Display for", "depth": 1}}
{"tool": "context_execute", "arguments": {"command": "inputs", "graph": "repo", "limits": {"limit": 5, "label_width": 200}}}
{"tool": "context_daemon", "arguments": {"action": "status"}}
{"tool": "context_open_graph", "arguments": {"graph": "repo", "mode": "shared", "ttl": 600}}
{"tool": "context_close_graph", "arguments": {"graph": "repo", "unload": true}}
```

Result of `context_search {"graph": "demo", "query": "bca", "view": "parents"}`
on a graph created from `["abcabca", "bcab"]`:

```json
{"ok":{"search":{"graph":"demo","query":"bca","outcome":{"kind":"vertex","token":{"index":6,"width":3,"label":"bca"}},
 "parents":[{"parent":{"index":4,"width":4,"label":"abca"},"offsets":[1]},{"parent":{"index":7,"width":4,"label":"bcab"},"offsets":[0]}],"parents_total":2}}}
```

## Embedding and transports

`ContextServer::new(config)` builds the handler for any rmcp transport
(`server.serve(transport)`); the tests connect a client over
`tokio::io::duplex`. `ContextServer::with_backend(Arc<dyn Backend>, config)`
serves the same tools over any `Backend`: a `DaemonClient`, a proxy, or the
daemon's own session behind `/v1/mcp`. `with_controls` supplies the controls
of `context_daemon`, `context_open_graph` and `context_close_graph`.

Not yet: structured content / output schemas (the `Response` schema would add
~10 KB per tool to `tools/list`; text content carries the same JSON).

## Tests

```bash
cargo test -p context-mcp   # tests/tools/ (on a context-daemon Host in the test process); tests/daemon/ runs the binary (context-http is built on demand)
npx @modelcontextprotocol/inspector cargo run -p context-mcp -- --store ./ctx-store   # manual
```
