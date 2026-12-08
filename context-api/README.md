# context-api

The command API of the context stack. Every tool — the
[CLI and shell](../tools/cli/context-cli/README.md), the
[HTTP/WebSocket server](../tools/http/context-http/README.md) and the
[MCP server](../tools/mcp/context-mcp/README.md) — sends a `Request` to the
`Session` of the store's daemon or of a server and gets a `Response`, so
every transport returns the same JSON.

```text
context-cli / shell ─┐
context-http ────────┼──► Session::execute(Request) -> Response
context-mcp ─────────┘          │
                    context-read · context-search · context-trace
```

`read` (with `create` and `import`) is the only command that adds vertices:
text is read with `context_read::read`. There is no insert command. Search
uses positioned `context-search`; nothing uses the legacy row model.

Plan and design notes:
[agents/plans/20261126_PLAN_CONTEXT_TOOLS](agents/plans/20261126_PLAN_CONTEXT_TOOLS/README.md).

## Usage

```rust
use context_api::{Command, CommandResult, Request, Session, SessionConfig};
use context_api::types::{Input, SearchView, Split};

let session = Session::new(SessionConfig::new(".context-engine"));
let create = Command::Create {
    graph: "notes".into(),
    inputs: vec![Input::Text { text: "the quick brown fox".into(), label: None }],
    split: Split::None,
    overwrite: false,
};
session.execute(Request::new(create)).into_result()?;

let search = Command::Search {
    graph: "notes".into(),
    query: "brown".into(),
    view: SearchView::Parents,
    limits: Default::default(),
};
if let CommandResult::Search(result) = session.execute(Request::new(search)).into_result()? {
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
| `new`, `create`, `read` | create an empty graph; create from inputs; read inputs (`text`, or `file` below `allow_fs`) with optional `split` (`lines`, `paragraphs`), `steps`, `save` policy |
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

## Storage

```text
<store>/notes.ctx              graph file: magic, version, JSON metadata
                               (input log, counts), bincode graph, crc32
<store>/notes.ctx.lock         advisory lock (exclusive while a writer has it open)
<store>/.daemon.lock           held for the whole life of the store daemon ("running")
<store>/.daemon.sock           the daemon's socket, mode 0600 (under $XDG_RUNTIME_DIR/context-engine/
                               for store paths too long for a socket address)
<store>/.daemon.start.lock     held while a client starts the daemon
<store>/.daemon.log            the daemon's log, mode 0600: no input text, tokens or secrets
```

When other users can write to the store (it is not owned by the user, or
its mode has `& 022`), the four daemon files are not in it, so that nobody
can plant a symlink there: they are `<sha256(store)[..16]>.sock`, `.lock`,
`.start.lock` and `.log` in `/tmp/context-engine-<uid>/` (mode 0700,
refused if another user owns or can write to it). This directory never
depends on the environment, so clients with and without `$XDG_RUNTIME_DIR`
find the same daemon. Clients and new daemons look at both places, so a
`chmod` of the store while a daemon runs hides nothing.

- There is no discovery file: a client finds the daemon through its socket
  (derived from the store) or through an explicit server URL.

- Graphs are addressed by name (`<store>/<name>.ctx`) or, where allowed
  (`SessionConfig::allow_graph_paths`, or below `allow_fs`), by a path
  ending in `.ctx`.
- Saves replace the file atomically (temporary file, fsync, rename); a
  crash leaves the previous file. `create` writes the file once, at the end.
- Loading validates the checksum, the graph (context-trace `serde`
  feature: structure, store checks) and the input log.
- Old row-model workspaces (`<store>/<name>/metadata.json`) are rejected
  with a hint to re-create the graph from its source text.

## Sessions

`SessionConfig` selects the behaviour of a front end:

| Field | One-shot (tests, tools) | Lease mode (`lease: true`) | Store daemon (`Host`) |
|---|---|---|---|
| `keep_open` | false: open, run, close per command | true: graphs stay loaded | true: loaded graphs hold an exclusive file lock |
| `save` | `OnWrite` | every write saves | the daemon's `--save` policy (default `on-read`) |
| `allow_fs` | as configured | as configured | `None`: the daemon reads no files (clients send texts) |
| `render_cap` | as configured | as configured | `--render-cap` (default 2000) |

Front ends never run a `Session` themselves: there is no in-process mode.

`Session::execute` takes `&self`: mutations of a graph are serialized by a
per-graph writer slot, queries run concurrently. Every command runs on a
thread with a large stack (the algorithms recurse over the nesting depth);
an algorithm panic drops the graph's unsaved state and returns an
`internal` error. Events (`read_progress`, `graph_changed`, `saved`) go to
an `EventSink`.

## Store daemon and `connect`

The store daemon ([context-http](../tools/http/context-http/README.md#store-daemon))
keeps one `Session` in a `context_daemon::Host`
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
- The `Connection` gives the `Backend` (on the daemon or on a server), its
  `RemoteBackend`, `control`, `open_channel`, `reconnect` and the events of
  the tenant.
- A failing daemon is an `ErrorResponse` with hints (`context-cli daemon
  status`, the daemon log); there is no in-process fallback.
- `context_api::daemon::{daemon_candidates, daemon_paths}` derive the
  `DaemonPaths` (socket, lock, start lock, log) of a store.

## Features

| Feature | Default | Purpose |
|---|---|---|
| `logs` | on | trace capture and log queries (`<graph>.ctx.logs/`) |
| `client` | off | `client::RemoteBackend` (HTTP over TCP or the daemon's Unix socket), `connect` (the daemon modes), WebSocket event streams |
| `ts-gen` | off | TypeScript bindings in `packages/context-types/src/generated/` (`cargo test -p context-api --features ts-gen --lib export_bindings`) |

## Tests

```bash
cargo test -p context-api   # unit tests and tests/acceptance (oracle, brute-force search, round trips, gate)
```
