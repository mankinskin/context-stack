# 08 — Traces, the log commands and the viewer

## 1. Purpose

The viewer (a future browser frontend, tenant kind `viewer`) shows a
read step by step: the sequence being read, each reader step, the
searches and insertions it makes, and how the graph changes. It needs
(a) a complete, typed trace of a request, (b) access to stored traces,
(c) the same trace live while a request runs. This plan delivers the
three; the frontend gets its own plan.

## 2. trace/v1

One JSON object per line (no pretty printing, no ANSI), written by the
trace layer (process trace) and the request-trace sink (one request):

```json
{"v":1,"at":"2026-12-09T21:55:39.310123Z","rec":"span_new","span":17,"parent":12,"name":"sequence","target":"context::read","level":"DEBUG","thread":"context-command","fields":{"sequence":0,"chars":12}}
{"v":1,"at":"…","rec":"enter","span":17}
{"v":1,"at":"…","rec":"event","span":17,"name":"read.step","target":"context::read","level":"TRACE","file":"context-read/src/reader.rs","line":88,"fields":{"sequence":0,"kind":"forward","width":3,"root":5,"dissolved":0,"discarded":1,"stabilized":0}}
{"v":1,"at":"…","rec":"exit","span":17}
{"v":1,"at":"…","rec":"span_close","span":17,"busy_ns":81233,"idle_ns":0}
```

- `span` ids are unique within a file; the first line of a request
  trace is a `header` record: `{rec:"header", graph, request, tenant,
  command, started, daemon_version, graph_generation_before}`; the last
  is `footer`: `{outcome, ms, graph_generation_after, records, groups}`
  (`records` counts the lines, `groups` the signal groups present: the
  count index of `list_logs`). The request span's own `span_new` follows
  the header; span ids of a request trace are renumbered from 1 (the
  dispatcher reuses ids), those of the process trace are the dispatcher's.
  `enter`/`exit` have only `span`; `thread` is on `span_new` only.
- Signals have stable `name`s (01 §3); their TS types are generated into
  `packages/context-types/src/generated/signals/` (feature `ts`). The
  record envelope has a TS type `TraceRecord`.
- The legacy `GraphOpEvent`/`GraphReplayEnvelope` TS types stay frozen
  with the legacy crates; the viewer uses trace/v1.

## 3. Signals the viewer needs (V2, V3)

| Group | Signals (target) | Emitted at (one place each) |
|-------|------------------|-----------------------------|
| graph | `graph.atom{index, char}`, `graph.vertex{index, width, space}`, `graph.child{parent, parent_space, offset, child, child_space, linked, overlay}`, `graph.removed{index, space}`, `graph.stable{index}`, `graph.commit{stage?, committed?}` (`context::graph`) | the vertex-local edit helpers of `context-trace` (the only mutation path, repository rule) and atom insertion and stage commit (`context-read/src/stage/overlay/handle.rs`) |
| read | `read.set`, span `sequence`, `read.step`, `read.expand{postfix, expansion, accepted}`, `read.done{sequence, token}` (`context::read`) | `context-read` `Reader`, `expand.rs`, `forward.rs` |
| search | span `lookup`/`search`, `search.start{atom}`, `search.parent{child, parent, offset}`, `search.compare{parent, offset, query_pos, equal}`, `search.match{root, start, end}` (`context::search`) | `context-search` traversal (parent climb, sibling comparison, end) |
| insert | span `insert{width}`, `insert.split{vertex, offset}`, `insert.join{parent, children}` (`context::insert`) | `context-insert` split and join |

`space` is `stage` or `committed`. Atoms are committed immediately;
`char` is the reader's one-character string. Child additions and removals
carry the namespace of each end and whether the edit is in the overlay
(even if both ends are committed). Initial child links precede the new
composite's `graph.vertex`; later links also describe changes to its cover
and width. `graph.commit` maps stage indices to committed ones, followed
by a record without either field to close the overlay, even when empty.

**Completeness test (V2), the contract with the viewer:**
`context-read/tests/trace_replay.rs` — for every v3 fixture scenario,
read under a `Recorder`, then apply only the `graph.*` signals to an
empty graph with `context_trace::positioned::replay` (test-api, new):
`diff(fixture.graph, replayed.to_interchange())` is empty. A missing or
wrong signal fails the test; it also runs on one read of
`Split::Lines` corpus input in the daemon acceptance suite (through a
stored request trace file, so the file format is covered).

## 4. The log commands: the read API of request traces

Purpose: give the viewer and agents access to recorded request traces.
They do not serve the daemon's process log (that is `daemon.log` for
operators). Wire names stay (protocol 1, T13); the content changes:

| Command | Serves | Returns |
|---------|--------|---------|
| `list_logs{graph, pattern, limit}` | viewer list, agents | per trace: file name, command, tenant, started, ms, outcome, record count, signal groups present (`read`/`search`/`insert`/`graph`) — from header/footer and a count index written at close |
| `get_log{graph, filename, filter, limit, offset}` | viewer replay (paged) | `TraceRecord`s in order; `filter` is a level, record kind (`event`), name or target |
| `query_log{.., query}` (jq), `search_logs{query}` | agents | matching records |
| `analyze_log` | agents, viewer overview | span tree (flat, parents first, with `depth`) with durations, counts by signal name, errors |
| `delete_log`, `delete_logs{older_than_days}` | retention | counts and bytes |

- Live view: a subscription topic `trace` on the event channel (WebSocket
  `subscribe{graph, topics: ["trace"], names?}`) sends one
  `Event::Trace { graph, request, trace, record }` per record of requests
  that start after the subscription: the lines of the request trace file
  (same `Encoder`, same order, ids renumbered from 1) from the request's
  `span_new` to its `span_close`, without the `header` and `footer` (the
  `at` of those is taken when they are written). `trace` is a host-unique
  stream id, also `trace` in the file header: span ids repeat across
  streams and `request` is the caller's (absent on HTTP routes, chosen by
  WebSocket clients), so only `trace` separates concurrent requests. The
  host attaches a live sink to the request span only while a subscriber
  holds a `Host::watch_traces` guard; records go through a bounded
  non-blocking queue of their own (`HostConfig::trace_queue`, default 8192)
  to `HostConfig::trace_events`, a separate observer (context-http: a
  separate broadcast, so only trace subscribers lag). A full queue drops
  records and reports `Lagged` to trace subscribers only. Records contain graph
  content: the topic is not part of "all topics", is served on the store
  socket only (like the log commands), needs the query permission, and
  reaches only subscribers (never tenant channels). `names` keeps spans and
  events with those names (`enter`, `exit` and `span_close` always pass);
  the level is that of the request trace files (all if they are off).
  The TS types of all signals are generated into
  `packages/context-types/src/generated/signals/` by `cargo test -p
  context-daemon --features ts-gen ts_signals` (with an `index.ts` mapping
  signal names to their types).
- Retention: request traces per graph are capped (default 200 files or
  1 GiB, oldest removed at write); deleted with the graph. Not traced: the
  log commands and `delete`.
- The parser (`context-daemon/src/logs/log_parser/`) reads trace/v1
  line by line; ANSI stripping, pretty-JSON reassembly and the
  `has_graph_snapshot`/`has_search_paths` flags of the legacy viewer are
  removed (V1). `LogFileInfo` gets the fields of the table.

## 5. Steps

| Step | Change | After | Model |
|------|--------|-------|-------|
| V1 | trace/v1 writer (layer and request sink), request capture per profile, retention, parser and log commands on trace/v1, `TraceRecord` TS type | D2, C1 | Sonnet 5.5 |
| V2 | `graph.*` signals at the edit helpers and the stage commit; `replay` (test-api); completeness test | B1, D1 | GPT 6.2 Sol |
| V3 | `read.expand`, `search.*`, `insert.*` signals; viewer coverage test (one read: every group present, span nesting) | V2, B2 | Sonnet 5.5 |
| V4 | `trace` subscription topic and `Event::Trace`; TS export of all signals | V1, E1 | Sonnet 5.5 |

Verification: the completeness test (V2); a request trace of a daemon
read replays to the saved graph (V1+V2); `get_log` pages concatenate to
the file; the live topic delivers the same records as the file (V4);
performance budget of 01 §8 with request capture off.
