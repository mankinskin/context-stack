# context-mcp

MCP server for context-engine graphs. Agents index text into named graphs
and explore them through typed tools over the `context-api` `Session`:
whether and where a string is in the graph, the vertices it is composed of
and the larger vertices (parents) that contain it.

- Library: `context_mcp::{McpConfig, ContextServer, run_stdio}`; the
  `context-mcp` binary is a thin stdio wrapper.
- Every tool returns the `context_api::Response` JSON as compact text:
  `{"ok": {...}}` or `{"error": {"kind", "message", "hint"}}`. API errors are
  tool results with `isError: true` (not protocol errors).
- stdout is reserved for MCP JSON-RPC; logs go to stderr (`RUST_LOG`).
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
| `--daemon MODE` | `start` (env `CONTEXT_DAEMON`) | `off`, `auto`, `connect` or `start`: the server is a client of the store daemon and connects on the first graph tool call (`start` starts `context-http` if none runs); `off` keeps graphs in this process |
| `--daemon-timeout D` | `10s` (env `CONTEXT_DAEMON_TIMEOUT`) | how long a first call waits for the daemon |
| `--allow-fs DIR` | off | allow `files` inputs below `DIR`; relative paths resolve against it |
| `--max-output SIZE` | `32KiB` | byte budget of one tool result (`32768`, `64KiB`, `1MiB`) |
| `--allow-delete` | off | register `context_delete_graph`; allow `overwrite: true` and log deletion |
| `--render-cap N` | `200` | hard vertex cap of `context_render` |

Graphs are held by the store daemon, shared by all agents (tools
`context_daemon`, `context_open_graph`, `context_close_graph`); with
`--daemon off` they stay open in this process (file lock taken only while a
write runs) and every read is saved immediately. Graphs are addressed by store name only (no paths).

## Client configuration

VS Code `.vscode/mcp.json`:

```json
{
  "servers": {
    "context": {
      "type": "stdio",
      "command": "context-mcp",
      "args": ["--store", "${workspaceFolder}/.context-engine", "--allow-fs", "${workspaceFolder}"]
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
| `context_execute` | a raw `context_api::Request` (`{"command": ..., ...}`) | the raw `Response` |
| `context_help` | — | short usage guide |
| `context_delete_graph` | `graph` (only with `--allow-delete`) | `ok.deleted` |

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

Removed by the transport scope cleanup: the search views `contexts` and
`occurrences` (now an `unknown variant` error), the `stats` result of
`context_graph_info` (it returns `ok.graph`) and the `width` parameter
(no longer in the schema; the typed tools ignore arguments outside their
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

A `tools/call` of `context_read`, `context_create_graph` (with texts) or
`context_execute` (`read`/`create` commands) whose request carries a
progress token (`"_meta": {"progressToken": ...}`) gets
`notifications/progress` for that token while the inputs are read:

```json
{"method": "notifications/progress", "params": {"progressToken": 1,
 "progress": 1200, "total": 3601, "message": "input 2/5 chapter-02.txt · ETA ~4m 10s"}}
```

- Units are characters plus **one final unit** for saving the graph:
  `total` = chars of all inputs + 1; while reading `progress` = chars read,
  the saving notification has `progress` = `total` and the message
  `saving graph` (`finishing` when no save follows). The ETA reads
  `ETA estimating…` early on and `ETA ?` when no progress was made for 10 s;
  `2/5` is omitted for a single input.
- At most one notification every 250 ms (intermediate states are
  coalesced), only when `progress` increased.
- All notifications are sent **before** the tool result; none follows it,
  and no terminal notification is synthesized (the result signals
  completion).
- Works for `texts` and `files` (totals then come from the reader's
  events), in local and proxy mode (`context-cli mcp --server URL`, via the
  server's events for that request). Requests without a token get none.

Note: the rmcp client attaches a progress token to every request by
default.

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
`tokio::io::duplex`. `ContextServer::with_backend(Box<dyn Backend + Send>,
config)` is the extension point for proxy mode (stage 4 `RemoteBackend`
forwarding to a running context server); tool code does not change.

Not yet: proxy mode (`--server URL`), server auto-discovery, structured
content / output schemas (the `Response` schema would add ~10 KB per tool to
`tools/list`; text content carries the same JSON).

## Tests

```bash
cargo test -p context-mcp
npx @modelcontextprotocol/inspector cargo run -p context-mcp -- --store ./ctx-store   # manual
```
