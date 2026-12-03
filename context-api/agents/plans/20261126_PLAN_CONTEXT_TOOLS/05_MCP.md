# Stage 5 — MCP server

Part of [20261126_PLAN_CONTEXT_TOOLS](README.md). Depends on
[stage 1](01_CORE_API.md); proxy mode on [stage 4](04_CLIENT_SHELL.md)
`RemoteBackend`.

> **Update 2026-12-02:** the `occurrences` and `contexts` views, the
> `width` parameter and the `stats` result of `context_graph_info` were
> removed by [20261202_PLAN_TRANSPORT_SCOPE](../20261202_PLAN_TRANSPORT_SCOPE.md); `context_vertex` gained `label_width: "full"` and `span`.
>
> **Update 2026-12-03:** the tools (§5.2), the modes (§5.3) and the client
> configuration are those of the store daemon and `/v1/mcp` ([20261201_PLAN_CONTEXT_DAEMON](../20261201_PLAN_CONTEXT_DAEMON.md)).
> The text below describes the current state.

## 5.1 What changes in `tools/mcp/context-mcp`

| Today | Fate |
|---|---|
| rmcp 0.14 stdio server (`src/server.rs`), `ContextServer { Arc<Mutex<WorkspaceManager>> }` | keep rmcp and stdio; state becomes `Box<dyn Backend + Send>` (local `Session` or remote) |
| tool `execute` (any `Command` JSON) | keep as an escape hatch (`context_execute`), schema = `Request` |
| tools `help`, `workflow` with hand-written help text (`server/help/*`, `workflow.rs`, ≈1 100 lines) | **replace** by typed tools whose JSON schemas (schemars) document themselves; keep a short `context_help` returning usage guidance |
| `main.rs` bin | thin wrapper over `context_mcp::run(config)`; `context-cli mcp` calls the same function |

## 5.2 Tools

Typed tools are easier for agents than one generic `execute` (the model sees
parameter schemas directly):

| Tool | Parameters | Result |
|---|---|---|
| `context_list_graphs` | — | `ok.graphs` |
| `context_graph_info` | `graph` | `ok.graph` (counts stored in the graph header) |
| `context_create_graph` | `graph`, `texts?: [string]`, `split?`, `overwrite?` | `ok.graph` (empty) or `ok.read` (with texts) |
| `context_read` | `graph`, `texts?: [string]` or `files?: [path]` (read by this server under its `--allow-fs`), `split?`, `create?` | `ok.read` (per input: id, label, vertex, chars) |
| `context_search` | `graph`, `query`, `view?` (`summary` default, `path`, `parents`), `limit?` (default 20), `label_width?` | `ok.search` |
| `context_vertex` | `graph`, `vertex` (index or text), `limit?`, `label_width?`, `span?` | `ok.vertex` |
| `context_render` | `graph`, `format?` (`mermaid` default), `root?`, `depth?`, `label_width?` | `ok.render`; hard cap `--render-cap` (200 vertices), no `force` |
| `context_execute` | a raw `Request` | the raw `Response` |
| `context_help` | — | short usage guide |
| `context_delete_graph` | `graph` | only with `--allow-delete`; the token's `delete` permission applies on `/v1/mcp` |
| `context_daemon` | `action?`: `status` (default), `start`, `stop` | the daemon's state; `status` never starts one, `stop` is refused while other clients hold leases |
| `context_open_graph` | `graph`, `mode?` (`shared` default, or `exclusive`), `ttl?` (seconds) | a pinned lease for this server |
| `context_close_graph` | `graph`, `unload?` | releases the lease; with `unload` saves the graph and unloads it |

All tools return the `Response` JSON as text content; additionally as
structured content with an output schema if the pinned rmcp version
supports it (verify when implementing; upgrade rmcp only if needed).

Output budget: results larger than `--max-output` (default 32 KiB) are
truncated at item granularity with `truncated_output: true` and a hint
(narrower `limit`, a smaller `label_width`, `span`, or a subgraph `root`),
never cut mid-JSON.

No delete tool by default (destructive); enabled with `--allow-delete`.

## 5.3 Modes

```text
context-mcp [--store DIR] [--daemon start|connect|auto|off] [--allow-fs DIR] [--max-output 32KiB]
context-cli mcp [the same flags]                                  # the same tools through the CLI
context-cli mcp --server http://127.0.0.1:7878 --token T          # proxy: forward to a running server
context-http: POST, GET, DELETE /v1/mcp                           # streamable HTTP, sessions as tenants, no files
```

`--daemon start` is the default of `context-mcp` and `context-cli mcp`: graphs
are kept by the store's daemon, shared by every client of the store (other MCP
servers, the shell, `/v1/mcp` sessions). `off` keeps graphs in the MCP process,
without file locks between calls; `auto` uses a running daemon and otherwise
the process; `connect` needs a running daemon. A daemon that fails is an error
result, never a fallback. The daemon's lifetime and the tenant rule are in the
[daemon plan](../20261201_PLAN_CONTEXT_DAEMON.md).

Proxy mode lets an agent and a human shell share one served graph: the
agent's reads appear as `graph_changed` events in the shell.

`/v1/mcp` serves the same tools over MCP's streamable HTTP transport, from the
daemon's router. A session is a tenant authenticated by a per-client token, and
its tools have no `files` parameter (see the
[context-http README](../../../../tools/http/context-http/README.md#mcp-over-http-v1mcp)).

stdout stays reserved for MCP JSON-RPC; logs to stderr (unchanged).

Example client configuration (VS Code `mcp.json` / Claude Desktop style):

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

## 5.4 Tests

Port the existing in-process tests (`server/tests/{execute,workflow,help}.rs`)
to an rmcp client connected through an in-memory duplex transport:

| Test | Asserts |
|---|---|
| `list_tools_schemas` | every tool has an input schema; schemas validate the example arguments |
| `create_read_search` | create → read texts → search parents equals the CLI result for the same corpus |
| `render_cap` | `context_render` on a large graph returns the gate error with hint |
| `files_require_allow_fs` | `files` refused without `--allow-fs`, accepted below DIR |
| `output_budget` | a search with many parents is truncated with `truncated_output: true` and valid JSON |
| `proxy_mode` | MCP in proxy mode against an in-test server: same results as local; a read emits `graph_changed` on a WebSocket subscriber |
| `execute_escape_hatch` | `context_execute` with a raw `Request` returns the same JSON as `/v1/execute` |

```bash
cargo test -p context-mcp
# manual, with the MCP inspector
npx @modelcontextprotocol/inspector context-cli mcp --store /tmp/ctx
```
