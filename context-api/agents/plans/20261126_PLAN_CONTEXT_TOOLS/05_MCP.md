# Stage 5 — MCP server

Part of [20261126_PLAN_CONTEXT_TOOLS](README.md). This is the as-built
reference; tool schemas, launch options and examples are in the
[context-mcp README](../../../../tools/mcp/context-mcp/README.md).

## 5.1 Client architecture

`context-mcp` is a client of the store daemon. It does not host graphs and
does not depend on `context-http`; when it starts a daemon, it starts the
`context-http` binary. Stdio requests and `/v1/mcp` use the same tools and
`context_api::Backend`. The HTTP transport is hosted by `context-http`,
which runs `context-daemon::Host` and `Graphs`.

The daemon receives text inputs; file resolution is client-side. Stdio MCP
may read files below its configured `--allow-fs` directory; `/v1/mcp` has
no `files` argument. A call that reads or creates from several inputs is one
request, with the framed route used for large transport bodies.

## 5.2 Progress notifications

When an MCP tool call includes a progress token in `_meta`, the server maps
each observed daemon `progress` event to `notifications/progress`:

- `progress` is elapsed seconds;
- `total` is elapsed plus the daemon's remaining-time estimate;
- `message` is the shared `ProgressView` display text.

Updates are coalesced to at most one every 250 ms, and `progress` remains
strictly increasing. The daemon phases are `loading`, `reading`, `running`,
`saving` and `blocked`; `starting` is client-side. Reading amounts are
characters, loading/saving amounts are bytes, and blocked time is included.
Progress is scoped to the tool request by an `ObserveToken`; no graph-wide
event feed is forwarded to the MCP model. See the
[context-mcp progress section](../../../../tools/mcp/context-mcp/README.md#progress)
and [context-api](../../../../context-api/README.md#daemon-files).

## 5.3 HTTP sessions and tokens

Each `/v1/mcp` session is one daemon tenant; on public listeners it is bound
to the bearer token that created it. Its name is
`<token name>:<clientInfo.name>`, or just the client name without a token;
the kind prefixes status and wait displays. Issue one public-listener token
per external client; each token defaults to a maximum of 64 live tenants.
The session ends on `DELETE`, idle expiry, token revocation or daemon exit.
Stdio long-lived connections end their tenant with `Control::End` when they
close.

Credentials use `Authorization: Bearer …`; `?token=` is not an
authentication mechanism. Exact names, limits, and HTTP behavior are in
the [context-http README](../../../../tools/http/context-http/README.md#store-daemon).
The `context-mcp` README is the source for tool options, output limits,
stdio and HTTP configuration, and tests.
