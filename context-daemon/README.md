# context-daemon

The store daemon of the context stack and the only crate that opens graphs.
It has two parts:

- **Graph access** — `context_daemon::Graphs` executes the
  `context_api::Request`s of every client on a store of graphs
  (`<store>/<name>.ctx`): it reads text into them with
  `context_read::read` (the only mutation), searches them with
  `context-search`, presents them with `context-render` and encodes them with
  `context-format` (`src/graphs/`, `src/ops/`, graph files in `src/store/`,
  request traces (trace/v1) and their log commands in `src/logs/`).
- **Hosting** — `context_daemon::Host` keeps one `Graphs` registry and adds tenants
  (each represented by a `TenantSession`, registered by `hello`), their event channels, leases per graph (shared
  or exclusive, implicit or pinned), FIFO writer queues, closes, idle
  unloads and waits with estimates (`src/host/`; the locking rules are in
  the doc comment of `src/host/mod.rs`).

```text
context-cli / shell ─┐
context-mcp ─────────┴──► context-http ──► Host ──► Graphs::execute(Request) -> Response
                                                         │
                                     context-read · context-search · context-trace
```

Only [context-http](../tools/http/context-http/README.md) runs it: the
daemon process (`context-http daemon run`, `serve`) maps credentials to a
`Caller` and forwards requests and events to the `Host`. Clients
(`context-cli`, `context-mcp`) reach the daemon through
`context_api::connect` and never construct a `Host` or a `Graphs` registry; the
protocol they speak is in [context-api](../context-api/README.md).

## Usage

```rust
use context_api::{Command, CommandResult, Request};
use context_api::types::{Input, SearchView, Split};
use context_daemon::{Graphs, GraphsConfig};

let graphs = Graphs::new(GraphsConfig::new(".context-engine"));
let create = Command::Create {
    graph: "notes".into(),
    inputs: vec![Input::Text { text: "the quick brown fox".into(), label: None }],
    split: Split::None,
    overwrite: false,
};
graphs.execute(Request::new(create)).into_result()?;

let search = Command::Search {
    graph: "notes".into(),
    query: "brown".into(),
    view: SearchView::Parents,
    limits: Default::default(),
};
if let CommandResult::Search(result) = graphs.execute(Request::new(search)).into_result()? {
    println!("{:?} in {:?} parents", result.outcome, result.parents_total);
}
```

## Storage

```text
<store>/notes.ctx              graph file: magic, version, JSON metadata
                               (input log, counts), bincode graph, crc32
<store>/notes.ctx.lock         advisory lock (exclusive while a writer has it open)
<store>/notes.ctx.logs/        trace/v1 request traces, one `.jsonl` per captured request
```

The daemon's own files (`.daemon.lock`, `.sock`, `.start.lock`, `.log`) are
derived by `context_api::daemon::paths`
([context-api](../context-api/README.md#daemon-files)).
Process traces and `measurements.jsonl` live in its trace directory
(`.daemon.trace/` in a private store); request traces live beside each graph
in `<graph>.ctx.logs/`.

- Graphs are addressed by name (`<store>/<name>.ctx`) or, where allowed
  (`GraphsConfig::allow_graph_paths`, or below `allow_fs`), by a path
  ending in `.ctx`.
- Saves replace the file atomically (`context_api::util::file::write_atomic`:
  temporary file, fsync, rename); a crash leaves the previous file.
  `create` writes the file once, at the end.
- Loading validates the checksum, the graph (context-trace `serde`
  feature: structure, store checks) and the input log.
- Old row-model workspaces (`<store>/<name>/metadata.json`) are rejected
  with a hint to re-create the graph from its source text.

## Graphs

`GraphsConfig` selects the behaviour of the graph registry:

| Field | One-shot (tests) | Lease mode (`lease: true`) | Store daemon (`Host`) |
|---|---|---|---|
| `keep_open` | false: open, run, close per command | true: graphs stay loaded | true: loaded graphs hold an exclusive file lock |
| `save` | `OnWrite` | every write saves | the daemon's `--save` policy (default `on-read`) |
| `allow_fs` | as configured | as configured | `None`: graph paths below no directory; the daemon reads no input files either way (clients send texts) |
| `render_cap` | as configured | as configured | `--render-cap` (default 2000) |

Clients never run a `Graphs` themselves: there is no in-process mode.

`Graphs::execute` takes `&self`: mutations of a graph are serialized by a
per-graph writer slot, queries run concurrently. Every command runs on a
thread with a large stack (the algorithms recurse over the nesting depth);
an algorithm panic drops the graph's unsaved state and returns an
`internal` error. Client progress is a `progress` event with `loading`, `reading`, `running`,
`saving` or `blocked` phases; a `ProgressView` counts down between daemon
updates. Reading amounts are chars; loading/saving amounts are bytes. A
client that needs progress for just one request observes it with an
`ObserveToken`, without registering a tenant or receiving duplicate tenant
events. Other graph events use bounded tenant event channels; each tenant
may open at most 16. Slow consumers can lose queued events (`lagged`) but
cannot stall graph work. See the [context-http WebSocket protocol](../tools/http/context-http/README.md#websocket-protocol-v1ws)
and [context-api](../context-api/README.md#daemon-files).

`Control::End` ends a registered tenant immediately and releases its leases;
long-lived `Connection`s send it on close. `/v1/mcp` sessions end on
`DELETE`, idle expiry, or token revocation. Public listener tokens have a
configurable live-tenant cap (64 by default); details and tenant naming are
in the [context-http README](../tools/http/context-http/README.md#store-daemon).

## Features

| Feature | Default | Purpose |
|---|---|---|
| `logs` | on | the log commands over request traces (`<graph>.ctx.logs/`); enables `context-api/logs` |
| `ts-gen` | off | TypeScript types of all signals in `packages/context-types/src/generated/signals/` (`cargo test -p context-daemon --features ts-gen ts_signals`) |

## Testing

```sh
cargo test -p context-daemon
```

- The host tests (`src/host/tests/`) cover leases, the lifecycle (close,
  shutdown, idle exit), writer queues and tenants with an injected clock.
- The graphs, store, ops and logs unit tests cover graph access.
- `tests/acceptance` is the acceptance suite of the command contract
  (oracle, brute-force search, round trips, gate), written against
  `Graphs::execute` only.
