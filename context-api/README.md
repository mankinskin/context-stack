# context-api

The protocol, client and display layer of the context stack, shared by
every crate. Every client — the [CLI and shell](../tools/cli/context-cli/README.md)
and the [MCP server](../tools/mcp/context-mcp/README.md) — sends a
`Request` to the store daemon and gets a `Response`; the daemon
([context-daemon](../context-daemon/README.md), run by
[context-http](../tools/http/context-http/README.md)) executes it with its
`context_daemon::Graphs`, so every transport returns the same JSON.

```text
context-cli / shell ─┐
context-mcp ─────────┴──► Request ──► context-http ──► context_daemon::Graphs ──► Response
                                                              │
                                          context-read · context-search · context-trace
```

`context-api` holds the protocol (`Request`, `Response`, `Command`,
`Control`, `Event`, `types`), the `Backend` trait, the client
(`RemoteBackend`, `connect`), the daemon paths, the display and progress
helpers and the shared test fixtures (`testing`). It does not depend on the
graph crates: only `context-daemon` opens graphs.

`read` (with `create` and `import`) is the only command that adds vertices:
the daemon reads text with `context_read::read`. There is no insert
command. Search uses positioned `context-search`; nothing uses the legacy
row model.

Plan and design notes:
[agents/plans/20261126_PLAN_CONTEXT_TOOLS](agents/plans/20261126_PLAN_CONTEXT_TOOLS/README.md).

## Usage

```rust
use context_api::{Command, CommandResult, ConnectOptions, Request, TenantKind, connect};
use context_api::types::{Input, SearchView, Split};

// Feature `client`; starts the store's daemon unless it runs.
let connection = connect(ConnectOptions::new(".context-engine", "my-tool", TenantKind::Cli))?;
let backend = connection.backend();
let create = Command::Create {
    graph: "notes".into(),
    inputs: vec![Input::Text { text: "the quick brown fox".into(), label: None }],
    split: Split::None,
    overwrite: false,
};
backend.execute(Request::new(create)).into_result()?;

let search = Command::Search {
    graph: "notes".into(),
    query: "brown".into(),
    view: SearchView::Parents,
    limits: Default::default(),
};
if let CommandResult::Search(result) = backend.execute(Request::new(search)).into_result()? {
    println!("{:?} in {:?} parents", result.outcome, result.parents_total);
}
```

JSON (all transports):

```jsonc
// request
{"id": 1, "command": "search", "graph": "notes", "query": "brown", "view": "parents", "limits": {"limit": 5}}
// success
{"id": 1, "ok": {"search": {"graph": "notes", "query": "brown", "outcome": {...}, "parents": [...], "parents_total": 1}}}
// failure
{"id": 1, "error": {"kind": "not_found", "message": "graph 'x' not found", "hint": "..."}}
```

## Commands

| Command | Purpose |
|---|---|
| `new`, `create`, `read` | create an empty graph; create from inputs; read inputs (`text`; clients turn files into texts with `input::resolve_files`, the daemon rejects `file`) with optional `split` (`lines`, `paragraphs`), `steps`, `save` policy |
| `search` | find a query; views `summary` (the outcome), `path` (the search response), `parents` (direct parents of the matched vertex, with offsets) |
| `vertex`, `inputs`, `info`, `validate` | inspect a vertex (by index or text): label, composition, parents and the inputs it is the whole of; the input log; the counts stored in the graph header; structural and retention checks |
| `render` | `ascii`, `ascii_dag`, `dot`, `mermaid`, `json` of the graph or of the descendants of `root` (with `depth`), behind a size gate |
| `export`, `import` | v3 interchange JSON (the oracle format, gated) or the native `.ctx` bytes |
| `list`, `delete`, `save`, `close` | store and session lifecycle |
| `list_logs` … `delete_logs` | trace logs (feature `logs`) |

Search outcomes: `not_found` (unknown chars or empty query), `vertex` (the
query is a vertex), `in_host` (the query occurs inside its narrowest host),
`partial` (only a query prefix is in the graph).

`Limits` (field `limits` of `search`, `vertex`, `inputs`, `render`):

| Field | Applies to | Meaning |
|---|---|---|
| `limit` | `search` parents (default 50), `vertex` parents (default all), `inputs` | number of listed items; `parents_total` / `total` report the full count |
| `label_width` | every vertex label (`TokenInfo`) | chars (default 80) or `"full"` for the whole text; a cut label has `label_truncated: true`. `inputs` labels each input's vertex (`vertex` field) only when it is given |
| `span` | `vertex` | `{"start": A, "end": B}`: the label is chars `A..B` of the vertex (end exclusive); a span beyond the vertex width is an `invalid_input` error naming the width |

```jsonc
{"command": "vertex", "graph": "notes", "vertex": "#3", "limits": {"label_width": "full"}}
{"command": "vertex", "graph": "notes", "vertex": "#3", "limits": {"span": {"start": 4, "end": 9}}}
{"command": "inputs", "graph": "notes", "limits": {"limit": 1, "label_width": 200}}
```

`render` draws only stored edges: below `root` down to `depth` child steps;
when the depth cut the graph, the ASCII drawings list the vertices they
stopped at as "Leaves (not expanded):" instead of "Atoms:".

The render gate defaults to 64 vertices and 4 096 label characters;
`Gate::force` lifts it, except for the session's `render_cap`.

### Compatibility

- Commands reject unknown fields (`invalid_input`), so a removed option
  never runs silently as a different command. Removed by
  [20261202_PLAN_TRANSPORT_SCOPE](agents/plans/20261202_PLAN_TRANSPORT_SCOPE.md):
  the search views `contexts` and `occurrences`, the `stats` command and
  `read`'s `dry_run`.
- `read` still accepts `"dry_run": false` from older clients and ignores
  it; `"dry_run": true` fails with "`dry_run` was removed: reads always
  commit".
- `Limits` ignores unknown fields, so old clients sending
  `limits.max_visited`, `context_width` or `max_depth` keep working.
- `label_width` accepts a number (as before) or `"full"`.
- The control protocol (`context_api::control`) has `PROTOCOL_VERSION` 1, which
  `/v1/health` reports. Requests reject unknown fields; replies, events and
  errors ignore them and map unknown event and error variants to `Unknown`.
  The version changes only for breaking changes.
- The framed read body (`context_api::framed`, `application/x-context-inputs`,
  see [context-http](../tools/http/context-http/README.md#framed-read-body))
  is additive under protocol 1: the single-text body of the read route is
  unchanged. `RemoteBackend::read_framed` sends a `read` of texts as one
  request with that body.

## Daemon files

The graph files (`<store>/<name>.ctx`, their locks and logs) belong to the
daemon ([context-daemon](../context-daemon/README.md#storage)). The files of
the daemon itself, which clients derive from the store
(`context_api::daemon::paths`):

```text
<store>/.daemon.lock                held for the daemon's life
<store>/.daemon.start.lock          held while a client starts the daemon
<store>/.daemon.sock                daemon socket (under $XDG_RUNTIME_DIR/context-engine/ if too long)
<store>/.daemon.log                 daemon log
<store>/.daemon.trace/<start>.jsonl maximal process trace
<store>/.daemon.trace/measurements.jsonl (Dev debug builds)
<store>/.daemon.telemetry.toml      optional telemetry configuration
```

For a store that another user can write to, these files are instead under
`/tmp/context-engine-<uid>/`, named with the first 16 hex digits of the
canonical store path's SHA-256 (`.sock`, `.lock`, `.start.lock`, `.log`,
`.trace/`, `.telemetry.toml`). The directory is private (mode 0700) and
refused if another user owns or can write to it. A private store with a
socket path too long for Unix sockets uses
`$XDG_RUNTIME_DIR/context-engine/<hash>.sock`; its other files stay in the
store. Clients and new daemons look in both locations.

- There is no discovery file: a client finds the daemon through its socket
  (derived from the store) or through an explicit server URL.
- `util::file::write_atomic` replaces a file atomically (temporary file,
  fsync, rename); the daemon saves graphs and the CLI writes its outputs
  with it.

Progress is a daemon `progress` event: phases are `loading`, `reading`,
`running`, `saving`, and `blocked` (plus client-side `starting`). Reading
amounts are chars; loading and saving amounts are bytes. `ProgressView`
counts elapsed and remaining time from each event on the client's clock.
For request-scoped progress, a client generates an `ObserveToken`, subscribes
on a WebSocket with it, and sends it with that request; it observes only
that request. The MCP mapping is documented in the
[context-mcp README](../tools/mcp/context-mcp/README.md#progress).

Public-listener credentials are sent in `Authorization: Bearer …` (or the
WebSocket bearer subprotocol), never in a query string. A `?token=` value is
not used for authentication; on a public listener it cannot replace the
header credential.

## Store daemon and `connect`

The store daemon ([context-http](../tools/http/context-http/README.md#store-daemon))
keeps one `context_daemon::Graphs` in a `context_daemon::Host`
([context-daemon](../context-daemon/README.md)): tenants (each registered
by `hello` and identified by a secret the daemon issues), leases (shared or
exclusive, implicit or pinned), writer queues with an optional `wait_ms`, and
idle unloads. Every front end reaches it through `context_api::connect`
(feature `client`):

- `ConnectOptions` names the store, the `connect::DaemonMode` (`connect`:
  never start; `start`, the default: start the daemon unless it runs), an
  explicit `server` with its `token`, the tenant
  kind and the `Lifetime` (`OneShot` or `LongLived`). A daemon is running
  while a daemon lock is held, in either place (`connect::daemon_running`).
- Mode `start` spawns `context-http daemon run --store <store>` (arguments
  without a shell and a cleared environment except `PATH`, `HOME`,
  `XDG_RUNTIME_DIR`, `RUST_LOG`, `CONTEXT_LOG`, `CONTEXT_TRACE`,
  `CONTEXT_CAPTURE`, `CONTEXT_PROFILE` and `CONTEXT_TELEMETRY`; stderr goes
  to the daemon log): the
  `context-http` next to the calling binary, else on `PATH`. No client
  binary hosts the daemon itself.
- The `Connection` gives the `Backend` (on the daemon or on a server), its
  `RemoteBackend`, `control`, `open_channel`, `reconnect` and the events of
  the tenant.
- A failing daemon is an `ErrorResponse` with hints (`context-cli daemon
  status`, the daemon log); there is no in-process fallback.
- `context_api::daemon::{daemon_candidates, daemon_paths}` derive the
  `DaemonPaths` (socket, locks, log, process trace, measurements and config)
  of a store.

## Features

| Feature | Default | Purpose |
|---|---|---|
| `logs` | on | the log commands of the protocol (`list_logs` … `delete_logs`); `context-daemon`'s `logs` feature executes them |
| `client` | off | `client::RemoteBackend` (HTTP over TCP or the daemon's Unix socket), `connect` (the daemon modes), WebSocket event streams |
| `test-api` | off | `testing`: fixtures of the tools' test suites (private dirs, spawning and addressing a daemon, `context-http serve` processes, status JSON, texts) and `util::file::testing` |
| `ts-gen` | off | TypeScript bindings in `packages/context-types/src/generated/` (`cargo test -p context-api -p context-daemon --features context-api/ts-gen,context-daemon/ts-gen --lib export_bindings`) |

## Tests

```bash
cargo test -p context-api   # unit tests of the protocol, client, connect, paths and progress
```

The acceptance suite (oracle, brute-force search, round trips, gate) runs
against the daemon's `Graphs` and lives in
[context-daemon](../context-daemon/README.md#testing).
