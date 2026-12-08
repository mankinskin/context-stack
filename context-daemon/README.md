# context-daemon

The store daemon of the context stack and the only crate that opens graphs.
It has two parts:

- **Graph access** — `context_daemon::Session` executes the
  `context_api::Request`s of every client on a store of graphs
  (`<store>/<name>.ctx`): it reads text into them with
  `context_read::read` (the only mutation), searches them with
  `context-search` and renders small graphs (`src/session/`, `src/ops/`,
  graph files in `src/store/`, trace logs in `src/logs/`,
  `src/ascii_graph.rs`).
- **Hosting** — `context_daemon::Host` keeps one `Session` and adds tenants
  (registered by `hello`), their event channels, leases per graph (shared
  or exclusive, implicit or pinned), FIFO writer queues, closes, idle
  unloads and waits with estimates (`src/host/`; the locking rules are in
  the doc comment of `src/host/mod.rs`).

```text
context-cli / shell ─┐
context-mcp ─────────┴──► context-http ──► Host ──► Session::execute(Request) -> Response
                                                         │
                                     context-read · context-search · context-trace
```

Only [context-http](../tools/http/context-http/README.md) runs it: the
daemon process (`context-http daemon run`, `serve`) maps credentials to a
`Caller` and forwards requests and events to the `Host`. Clients
(`context-cli`, `context-mcp`) reach the daemon through
`context_api::connect` and never construct a `Host` or a `Session`; the
protocol they speak is in [context-api](../context-api/README.md).

## Usage

```rust
use context_api::{Command, CommandResult, Request};
use context_api::types::{Input, SearchView, Split};
use context_daemon::{Session, SessionConfig};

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

## Storage

```text
<store>/notes.ctx              graph file: magic, version, JSON metadata
                               (input log, counts), bincode graph, crc32
<store>/notes.ctx.lock         advisory lock (exclusive while a writer has it open)
<store>/notes.ctx.logs/        trace logs (feature `logs`)
```

The daemon's own files (`.daemon.lock`, `.sock`, `.start.lock`, `.log`) are
derived by `context_api::daemon::paths`
([context-api](../context-api/README.md#daemon-files)).

- Graphs are addressed by name (`<store>/<name>.ctx`) or, where allowed
  (`SessionConfig::allow_graph_paths`, or below `allow_fs`), by a path
  ending in `.ctx`.
- Saves replace the file atomically (`context_api::util::file::write_atomic`:
  temporary file, fsync, rename); a crash leaves the previous file.
  `create` writes the file once, at the end.
- Loading validates the checksum, the graph (context-trace `serde`
  feature: structure, store checks) and the input log.
- Old row-model workspaces (`<store>/<name>/metadata.json`) are rejected
  with a hint to re-create the graph from its source text.

## Sessions

`SessionConfig` selects the behaviour of a session:

| Field | One-shot (tests) | Lease mode (`lease: true`) | Store daemon (`Host`) |
|---|---|---|---|
| `keep_open` | false: open, run, close per command | true: graphs stay loaded | true: loaded graphs hold an exclusive file lock |
| `save` | `OnWrite` | every write saves | the daemon's `--save` policy (default `on-read`) |
| `allow_fs` | as configured | as configured | `None`: the daemon reads no files (clients send texts) |
| `render_cap` | as configured | as configured | `--render-cap` (default 2000) |

Clients never run a `Session` themselves: there is no in-process mode.

`Session::execute` takes `&self`: mutations of a graph are serialized by a
per-graph writer slot, queries run concurrently. Every command runs on a
thread with a large stack (the algorithms recurse over the nesting depth);
an algorithm panic drops the graph's unsaved state and returns an
`internal` error. Events (`read_progress`, `graph_changed`, `saved`) go to
an `EventSink`.

## Features

| Feature | Default | Purpose |
|---|---|---|
| `logs` | on | trace capture and log queries (`<graph>.ctx.logs/`); enables `context-api/logs` |
| `ts-gen` | off | TypeScript bindings of the log types (`LogEntry`, `AssertionDiff`) in `packages/context-types/src/generated/` |

## Testing

```sh
cargo test -p context-daemon
```

- The host tests (`src/host/tests/`) cover leases, the lifecycle (close,
  shutdown, idle exit), writer queues and tenants with an injected clock.
- The session, store, ops and logs unit tests cover graph access.
- `tests/acceptance` is the acceptance suite of the command contract
  (oracle, brute-force search, round trips, gate), written against
  `Session::execute` only.
