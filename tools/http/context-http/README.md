# context-http

HTTP and WebSocket server of the context API: the **store daemon** with a
public TCP listener. It keeps graphs open in one
`context_daemon::Host` (a `Graphs` registry coordinated with tenant
sessions, graph access, leases and writer queues), so shells, scripts, agents and viewers do not reload a large graph
per command, and executes the same `Request`s as the CLI: every transport
returns identical `Response` JSON. `context-http daemon run` runs the same
routes on the store's Unix socket only ([below](#store-daemon)); `context-http
serve` (also `context-http` without a subcommand) runs that daemon in the
foreground with a public listener, or attaches to the daemon already running
on the store.

Plans: [`03_SERVER.md`](../../../context-api/agents/plans/20261126_PLAN_CONTEXT_TOOLS/03_SERVER.md),
[`20261201_PLAN_CONTEXT_DAEMON.md`](../../../context-api/agents/plans/20261201_PLAN_CONTEXT_DAEMON.md).

## Running

```bash
cargo run -p context-http -- serve --store ./.context-engine corpus
# {"listening":"http://127.0.0.1:7878","pid":12345}
```

Once listening, the server prints exactly one JSON line to stdout (logs go
to stderr, filter with `CONTEXT_LOG` or `RUST_LOG`; a debug build also writes
the maximal trace to the daemon's process trace directory (normally
`<store>/.daemon.trace/`), see
[context-telemetry](../../../context-telemetry/README.md)). Use `--http 127.0.0.1:0` for an
ephemeral port and read the URL from that line. Without `--token` a token is
generated and printed once in the line (`"token"`).

`serve` **is the store's daemon** (lock, socket and graphs), in the
foreground, and never exits when idle. If a daemon already runs on the store
(started by a client or by `context-http daemon run`), `serve` starts no
second process: it asks that daemon, through its socket, to listen on ADDR
and to create the token `default` (and `--save` is set if given), shows the
daemon's log, and on Ctrl-C closes the listener and revokes the token. A
daemon with a public listener does not exit when idle; after `unlisten` the
normal idle exit applies again.

Every request to the public listener needs a **per-client token** (also on
loopback), and the daemon has no `--allow-fs`: clients read files and send
text.

| Flag | Default | Meaning |
|---|---|---|
| `GRAPH...` | — | graphs opened at start (others open on first use) |
| `--http <ADDR>` | `127.0.0.1:7878` | listen address (`HOST:PORT` or a bare port) |
| `--store <DIR>` | `.context-engine` (env `CONTEXT_STORE`) | graph store directory |
| `--save <POLICY>` | `on-read` | `on-read` (save after every mutation), `interval=30s` (save dirty graphs periodically; `ms`/`s`/`m`/`h`), `manual` (only on `save`). Every policy saves dirty graphs on shutdown; for a running daemon, only a given `--save` changes its policy |
| `--token <TOKEN>` | env `CONTEXT_TOKEN`; generated | value of the token `default` (all permissions) |
| `--max-body <SIZE>` | `64MiB` | request body / WebSocket message limit (`B`, `KB`, `KiB`, `MB`, `MiB`, ...) |
| `--max-read-total <SIZE>` | `1GiB` | all inputs of one framed read together |
| `--render-cap <N>` | `2000` | hard vertex cap of render/export; `force` cannot exceed it |
| `--cors-origin <ORIGIN>` | none | allowed CORS origin of the public listener (repeatable); no CORS headers by default |
| `--static <DIR>` | — | serve a frontend for non-`/v1` paths (SPA fallback to `index.html`) |

Ctrl-C / SIGTERM shut down gracefully: in-flight requests finish, dirty
graphs are saved and locks released.

### As a library

```rust
let mut config = context_http::ServerConfig::new("./.context-engine");
config.addr = "127.0.0.1:0".parse()?;
context_http::serve(config, async { let _ = tokio::signal::ctrl_c().await; }).await?;
```

`ServeArgs` (clap `Args`, `into_config()`) are the flags of `context-http
serve`; other binaries can embed them. `Serving::bind` + `Serving::run` separate
binding from serving (tests use them to learn the port and the token);
`context_http::admin::call(socket, control)` sends one control to a store
daemon with the admin scope.

### Scopes and tokens

- **admin** (the store socket, same user): every command and control.
- **client** (a public listener): graph commands, `hello`, `lease`,
  `release`, `close` and `status`, limited by the token's permissions;
  never `shutdown`, `configure`, `listen`, `unlisten` or `token` (403), and
  no log tail in error hints.
- A token has a name and permissions: `query` (queries, `status`, leases),
  `write` (`read`, `create`, `new`, `import`, `save`, `close`) and `delete`
  (`delete`, and `new`/`create`/`import` with `overwrite`). It is created
  through the socket (`POST /v1/daemon/tokens`, or `context-cli daemon token
  issue NAME --permissions query,write`); issue a distinct token per
  external client so its permissions and tenant names stay separate. Its
  value is shown once, and the
  daemon keeps only its hash in memory: a restart forgets all tokens.
  `DELETE /v1/daemon/tokens/{name}` revokes a token: its tenants end, their
  leases are released, its WebSockets close and it gets 403 from then on.
  `status` and `token list` show names, never values.
- Credentials travel in `Authorization: Bearer <credential>` (a token, or the
  tenant secret of `hello` afterwards) or, on `/v1/ws` from a browser, in
  `Sec-WebSocket-Protocol: context.v1, context.bearer.<credential>`. A query
  string never carries a credential: `?token=` is not read for authentication,
  so a request with only that gets 401 on a public listener (and strict routes
  may reject it as an unknown parameter).
- An MCP session of `/v1/mcp` on a public listener is a tenant bound to the
  token that created it: the `Authorization` header carries the token on
  every request. The `Mcp-Session-Id` header only selects the session. It is
  not a credential, and sent as a bearer credential it is refused.

## Routes

All routes are under `/v1`. Unless noted, the body is the `Response` JSON
(`{"id":..,"ok":{...}}` or `{"id":..,"error":{"kind","message","hint"}}`).

| Route | Command |
|---|---|
| `POST /v1/execute` | body `Request` (`{"id":1,"command":"info","graph":"g"}`) → `Response`; every command, including the log commands |
| `GET /v1/ws` | WebSocket, see below |
| `POST`, `GET`, `DELETE /v1/mcp` | MCP over streamable HTTP, see [MCP over HTTP](#mcp-over-http-v1mcp) |
| `GET /v1/health` | `{"status":"ok","version":..,"protocol":1,"pid":..,"started_at":..,"binary_replaced":false,"graphs_open":[..]}` (no auth) |
| `GET /v1/graphs` | `list` |
| `GET /v1/graphs/{g}` | `info` |
| `GET /v1/graphs/{g}/search?q=&view=&limit=&label_width=` | `search` (`view`: `summary`, `path`, `parents`) |
| `GET /v1/graphs/{g}/vertex/{ref}?label_width=&span=` | `vertex`; digits select an index, anything else the vertex text; `span=A..B` labels the vertex with its chars `A..B` |
| `GET /v1/graphs/{g}/render?format=&root=&depth=&force=&label_width=` | `render`; raw body: `dot` → `text/vnd.graphviz`, `ascii`/`ascii_dag`/`mermaid` → `text/plain; charset=utf-8`, `json` → the `Response` JSON |
| `POST /v1/graphs/{g}/read?label=&split=&create=&id=` | `read` of the `text/plain` body (UTF-8) as one input source (`split`: `none`, `lines`, `paragraphs`); `id` (a `u64`, optional) tags the response (an invalid id → 400 `invalid_input`) |
| `POST /v1/graphs/{g}/read` with `Content-Type: application/x-context-inputs` | one `read` of all inputs of a [framed body](#framed-read-body); the options are in its header, the route then takes no query parameters |
| `POST /v1/graphs/{g}/save` | `save` |
| `POST /v1/hello`, `POST /v1/leases`, `DELETE /v1/leases/{g}`, `POST /v1/graphs/{g}/close`, `GET /v1/status` | the controls `hello`, `lease`, `release`, `close`, `status`; the body is the control's JSON object without `control` (and without `graph` where the route names it), the reply a `ControlResponse` (`{"ok":{"reply":"lease",...}}`). On both listeners, within the token's permissions |
| `POST /v1/daemon/{shutdown,configure,listen,unlisten}`, `GET`/`POST /v1/daemon/tokens`, `DELETE /v1/daemon/tokens/{name}` | the admin controls (`configure` takes `save`, `save_interval_ms`, `graph_idle_ms`, `idle_exit_ms`, `max_tenants_per_token`); only on the daemon socket, a public listener answers 403 |

`label_width` is a number of chars (default 80) or `full`. `/v1/execute`
and the `/v1/graphs…` routes reject query parameters they do not know
with 400 `invalid_input`
(`unknown query parameter width; expected q, view, limit, label_width`);
routes without parameters (`/v1/graphs`, `/v1/graphs/{g}`, `save`,
`execute`) take none. `read` still accepts `dry_run=false` from older
clients; `dry_run=true` is refused (400, "`dry_run` was removed: reads
always commit"). `POST /v1/execute` and the WebSocket follow the
[context-api compatibility rules](../../../context-api/README.md#compatibility):
unknown command fields are refused, unknown `limits` fields are ignored.

### Framed read body

A read of several (large) inputs is one request: `POST
/v1/graphs/{g}/read` with `Content-Type: application/x-context-inputs`
(`context_api::framed`). The body is one header line of JSON ended by
`\n`, then the raw UTF-8 bytes of the inputs, in order, without
separators:

```text
{"id":42,"split":"lines","create":false,"save":"auto","inputs":[{"label":"a.txt","chars":5,"bytes":6},{"label":"b.txt","chars":3,"bytes":3}]}\n
äbcde
xyz
```

(the line break after `äbcde` is only for display: input 0 is the 6
bytes `äbcde`, input 1 starts right after them). Header fields: `id`
(optional, tags the request like `?id=`), `split` (default `none`),
`create` (default `false`), `save` (`auto`, `now`, `defer`; default
`auto`), `inputs` (`label` optional, `chars`, `bytes`); unknown fields are
refused. The daemon checks the header before it reads the body:

- the header line has at most 1 MiB (`MAX_FRAMED_HEADER`) and at most
  10 000 inputs (`MAX_FRAMED_INPUTS`), else 400;
- each input has at most `--max-body` bytes and all inputs together at
  most `--max-read-total` bytes, else 413 `too_large` with a hint naming
  the flag, sent without reading the body;
- the token must allow `write`, checked before the body is read (403).

Then it streams the body: each input must have exactly its `bytes`, be
valid UTF-8 (a char split between two inputs is not) and have exactly its
`chars`; a body that ends early or has bytes after the last input is
refused. Every mismatch is 400 `invalid_input`, and nothing is read. The
inputs then run as ONE `read` (the same as `/v1/execute` with these
inputs), with one report and one request id for the progress events.

Status codes by error kind: `invalid_input` 400, `forbidden` 403,
`not_found` 404, `already_exists`/`locked` 409, `too_many_tenants` 429 (a
token's live-tenant limit), `too_large` 413 (render gate
or body limit), `unsupported` 501, `corrupt`/`io`/`internal` 500; a missing or
wrong token gives 401, a revoked one 403.

```bash
URL=http://127.0.0.1:7878
curl -s $URL/v1/health
curl -s $URL/v1/execute -d '{"command":"new","graph":"corpus"}'
curl -s --data-binary @book.txt "$URL/v1/graphs/corpus/read?label=book.txt&split=paragraphs"
curl -s $URL/v1/graphs/corpus | jq .ok.graph
curl -s "$URL/v1/graphs/corpus/search?q=brown%20fox&view=parents&limit=10" | jq
curl -s "$URL/v1/graphs/corpus/vertex/36?label_width=full" | jq -r .ok.vertex.token.label
curl -s "$URL/v1/graphs/corpus/vertex/36?span=0..200" | jq -r .ok.vertex.token.label
curl -s "$URL/v1/graphs/corpus/render?format=dot&root=brown%20fox&depth=2" | dot -Tsvg > fox.svg
curl -s -X POST $URL/v1/graphs/corpus/save
# every request of a public listener needs a token
curl -s -H "Authorization: Bearer $CONTEXT_TOKEN" $URL/v1/graphs
```

## WebSocket protocol (`/v1/ws`)

Text frames, one JSON message per frame. Authentication: the
`Authorization: Bearer` header, or the subprotocol `context.bearer.<credential>`
(browsers). A query string is never a credential.

```jsonc
// client → server
{"id": 1, "command": "search", "graph": "corpus", "query": "brown fox", "view": "parents"}
{"id": 2, "subscribe": {"graph": "corpus", "topics": ["graph_changed", "saved"]}}
{"id": 3, "observe": {"token": "128-bit-token"}}
{"id": 4, "command": "read", "graph": "corpus", "inputs": [{"kind": "text", "text": "..."}], "observe_token": "128-bit-token"}
{"id": 5, "unsubscribe": {"graph": "corpus"}}

// server → client
{"id": 1, "ok": {"search": {...}}}
{"id": 2, "ok": {"subscribed": ["graph_changed", "saved"]}}
{"id": 5, "ok": {"unsubscribed": "corpus"}}
{"event": "progress", "request_id": 7, "graph": "corpus", "phase": "reading",
 "elapsed_ms": 1200, "remaining_ms": 3400, "amount": {"done": 120000, "total": 500000, "unit": "chars"},
 "item": {"index": 1, "count": 5, "label": "chapter-02.txt"}}
{"event": "graph_changed", "graph": "corpus", "generation": 42, "vertex_count": 18304, "new_inputs": [3]}
{"event": "saved", "graph": "corpus", "generation": 42}
{"event": "lagged", "skipped": 17}
```

- Requests run concurrently; responses carry the request `id` and may arrive
  out of order (a query finishes before an earlier long read).
- `subscribe` without `topics` subscribes to all graph topics
  (`graph_changed`, `saved`). `graph_busy` has its own opt-in topic;
  request `progress` is never part of graph-wide subscriptions. Unknown
  topic names are ignored; the old `wait` topic is accepted as an alias for
  `graph_busy`.
- `observe` registers a 128-bit request token on this WebSocket. A command
  carries the same value in `observe_token`; progress is then delivered only
  to that observer. `/v1/execute` and the framed read route accept it in the
  `X-Context-Observe` header. The event reports its phase, elapsed and
  remaining milliseconds, optional amount and item, and blocked reason,
  holder and queue position. A connection can observe at most 16 live
  requests. It needs `query` permission on a public listener and does not
  require a tenant registration.
- `trace` subscribes to live trace/v1 records of requests that start while
  subscribed. It is not part of the default topics and is available only on
  the store socket to a caller with `query` permission. Each record includes
  a host-unique `trace` stream id (span ids repeat across request streams);
  it matches the request-trace file header. Its bounded queue can lag
  independently of ordinary graph events. Stored request traces and the
  `list_logs`/`get_log`/`query_log`/`search_logs`/`analyze_log`/
  `delete_log`/`delete_logs` commands are listed in
  [context-api](../../../context-api/README.md#commands); storage is
  described in [context-daemon](../../../context-daemon/README.md#storage),
  and trace formats in [context-telemetry](../../../context-telemetry/README.md).
- Ordinary graph events come from a bounded broadcast channel (1024); a
  subscriber that falls behind receives `{"event":"lagged","skipped":N}`
  instead of slowing the server.
- Malformed messages are answered with
  `{"id": <id or null>, "error": {"kind": "invalid_input", ...}}`.

```bash
websocat ws://127.0.0.1:7878/v1/ws
{"id":1,"subscribe":{"graph":"corpus"}}
{"id":2,"command":"read","graph":"corpus","inputs":[{"kind":"text","text":"hello world"}]}
```

## Execution model

- Every command runs in `tokio::task::spawn_blocking` on one shared
  `Host`: writes of a graph queue in its FIFO writer queue, queries run
  concurrently and see committed reader steps. Algorithm panics are caught
  by the session (error response, unsaved changes dropped).
- The daemon holds the exclusive file lock of every loaded graph; CLI
  commands use the daemon (the default `--daemon start` starts it). No discovery
  file is written: clients reach a server through an explicit URL or the
  store daemon's socket.

## Store daemon

```bash
context-cli daemon start --store ./.context-engine   # starts it unless it runs
context-cli daemon status                            # clients, leases, loaded graphs, queues
context-cli daemon stop                              # refused while others hold leases (--force)
context-http daemon run --store ./.context-engine    # the same daemon, in the foreground
curl -s --unix-socket .context-engine/.daemon.sock http://localhost/v1/status | jq
```

`context-cli daemon start` (and every client in mode `start`) spawns
`context-http daemon run --store <store>`, with the `context-http` next to the
client or on `PATH` (see the CLI README); `context-http daemon run` runs it in
the foreground. Its logs go to `<store>/.daemon.log` (see below when the store is
not private).

- One daemon per store: it holds an exclusive flock on
  `<store>/.daemon.lock` for its whole life; a second one exits with
  `a daemon already runs`, also when a daemon holds the lock of the other
  place (below). A socket left by a killed daemon is removed by the next
  one.
- Socket `<store>/.daemon.sock`, or
  `$XDG_RUNTIME_DIR/context-engine/<sha256(store)[..16]>.sock` when that
  path does not fit a socket address. When other users can write to the
  store (not owned by the user, or mode `& 022`), the socket is
  `/tmp/context-engine-<uid>/<sha256(store)[..16]>.sock` (created with mode
  0700; never chosen by the environment, so clients with and without
  `$XDG_RUNTIME_DIR` find the same daemon)
  (`context_api::daemon::socket_path`). In that case the lock, the client's
  start lock and the log move there too, named like the socket
  (`<hash>.lock`, `<hash>.start.lock`, `<hash>.log`), so another user cannot
  plant a symlink for the daemon to follow; a private store keeps all four
  files in itself. Clients, `serve` and new daemons look at both places, so a
  `chmod` of the store while a daemon runs hides nothing. Stores are created with mode 0700 on every path. Exit code 75
  (`EXIT_ALREADY_RUNNING`) means another daemon holds the lock, 1 any other
  failure. `/v1/health`, `hello` and `status` report `binary_replaced`: the
  daemon's executable was replaced (e.g. by `cargo install`) since it
  started. Mode 0600 (bound under umask 0077); the daemon refuses a daemon directory
  that other users can write to, and drops connections of other uids.
- No file access: `{"kind":"file"}` inputs and graph references by path are
  refused; clients read files and send text.
- Tenants register with `POST /v1/hello` (`{"name","kind","pid","protocol"}`)
  and send `Authorization: Bearer <tenant_secret>` on every request and on
  the WebSocket; a secret anywhere else is ignored. Without it a request is
  anonymous (an implicit lease for the request). A WebSocket of a tenant is
  its event channel: its requests' `progress` and the
  `graph_changed`/`saved`/`graph_busy` events of graphs it leases arrive
  without subscribing. A tenant can keep at most 16 event channels open;
  another WebSocket is closed with a policy violation. Closing the last
  channel caps its pinned leases at `--lease-idle`; an explicit `End` control
  ends the tenant and releases its leases immediately. The daemon pings every
  15 s and drops a peer silent for two intervals.
- At most `--max-tenants-per-token` (64) live tenants per token, counting
  `hello` tenants and `/v1/mcp` sessions (one that never sends `initialize`
  counts for 60 s); `hello` and `initialize` over it fail with 429
  `too_many_tenants` and hints (end sessions with `DELETE /v1/mcp`, or raise
  the limit with the flag or `configure`). The socket is not limited.
- At most `--max-queued` (4) queued writes per tenant; the next gets `locked`
  (`Busy`). `POST /v1/execute?wait_ms=N` (WebSocket: `"wait_ms"` next to
  `"id"`) bounds a command's waits.
- Idle timers end tenants and leases (`--lease-idle 10m`,
  `--exclusive-idle 5m`) and save and unload unused graphs
  (`--graph-idle 10m`); with no loaded graph and no running request for
  `--idle-exit` (15m) the daemon saves, removes the socket and exits.
  `shutdown` does the same, refused (409) while other tenants hold leases
  unless `{"force": true}`.
- The log (mode 0600; `--foreground` logs to stderr) records requests by
  command, graph, input size and tenant public id, never input text,
  headers or secrets.
- Tenant display names are `<token name>:<clientInfo.name>` on `/v1/mcp`,
  or `<clientInfo.name>` without a token; without a client name they fall
  back to the token name or `unnamed`. Client names are printable ASCII,
  at most 64 characters. Status and wait messages prefix the tenant kind,
  e.g. `mcp-http:laptop:Visual Studio Code`. Use a separate token per
  external client.

Telemetry uses `CONTEXT_LOG`, `CONTEXT_TRACE`, `CONTEXT_CAPTURE`,
`CONTEXT_PROFILE` and `CONTEXT_TELEMETRY`; `RUST_LOG` is the fallback log
filter. A spawned daemon receives those variables and `RUST_LOG`.
`LOG_FILTER`, `LOG_STDOUT*` and `TRACING_CONFIG` are removed. See
[context-telemetry](../../../context-telemetry/README.md).

## MCP over HTTP (`/v1/mcp`)

`/v1/mcp` serves the `context-mcp` tools over MCP's streamable HTTP transport.
It is on the daemon's router, so the socket (admin scope) and every public
listener serve it; on a listener the client token of `Authorization` decides
what a call may do.

```json
{"mcpServers": {"context": {"type": "http", "url": "http://127.0.0.1:7878/v1/mcp",
  "headers": {"Authorization": "Bearer <client token>"}}}}
```

- **Sessions.** `initialize` starts a session. It is a tenant of kind
  `mcp-http`; on a public listener it is bound to the token, named
  `<token name>:<clientInfo.name>`
  (`<clientInfo.name>` without a token; `daemon status` and wait messages
  show it with the kind, `mcp-http:laptop:Visual Studio Code`)
  once `initialize` is parsed (the client name as printable ASCII, at most 64 characters; one
  token per client keeps names apart), and the response's `Mcp-Session-Id` names it
  on later requests. The session ends with the tenant's lifetime rule: a
  `DELETE` ends it at once and releases its leases; a session with no request
  and no open `GET` stream ends after `--lease-idle` (10 min); a revoked token
  or the daemon's exit ends it too. An ended session answers `404` to `POST`,
  `GET` and `DELETE`; a new `initialize` starts a new one.
- **Event stream.** `GET /v1/mcp` with `Mcp-Session-Id` opens the session's
  stream. While it is open the session counts as connected, so its pinned
  leases (`context_open_graph`) last. Read progress and waits reach the client
  as `notifications/progress` of the call that caused them; the other daemon
  events are not forwarded.
- **Tools.** The same tools and descriptions as the stdio server, without the
  `files` parameter: a `files` argument is refused as `forbidden`, and graphs
  are read from text only. `context_delete_graph` is listed, and the token
  decides: searches and other queries need `query`, `context_read` and
  `context_create_graph` need `write`, and `delete` (and overwriting) needs
  `delete`. A call without the permission returns an error result.
- **Tokens and origins.** A missing or unknown token gets `401`, a revoked
  token `403`, a `Mcp-Session-Id` sent as a credential is refused, and a
  foreign `Origin` is refused. Tokens are issued with
  `context-cli daemon token issue NAME --permissions query,write,delete`.
- **Clients without sessions.** A client that negotiates only the stateless
  2026-07-28 protocol has no session: each of its requests runs as an
  anonymous caller with the token's permissions.

## Tests

```bash
cargo test -p context-http
cargo test -p context-http --release -- --ignored   # 5 MB read
```

Each test starts `serve` (the daemon with a public listener and the token
`default`) on an ephemeral port with a temp store (`tests/common`):
`execute_equivalence`, `rest_routes`, `read_text_body`, `ws_pipelining`,
`concurrent_read`, `save_policies`, `auth_and_fs`; `lock_and_discovery` tests
the store daemon (in process and as `context-http daemon run`), the server's
graph locks, public listeners, per-client tokens and `serve` attaching to a
running daemon; `mcp_http` tests `/v1/mcp` (sessions, streams, tokens, the
tool list against the stdio server).
