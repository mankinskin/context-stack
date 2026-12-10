# context-render

Presentation of a graph as protocol types. Every function reads a
`GraphView { name, graph, inputs }`; nothing here opens, locks or writes a
graph.

| Module | Content |
|--------|---------|
| `text` | labels, token and span text, vertex references, default limits |
| `render` | ascii, dot, mermaid and json rendering of the whole graph or a subgraph, with the size gate (`check_gate`) |
| `ascii` | the layered ascii layout behind `render` |
| `info` | input list, vertex info with parents and occurrences, validation report |
| `search` | `search_result(view, query, &Lookup, SearchView, &Limits)`, the protocol result of a `context_search::Lookup` |

Depends on `context-trace`, `context-search` and the protocol types of
`context-api`; never on `context-format` or `context-daemon`, and
`context-api` never on it (guard in `context-cli/tests/guard.rs`).

Feature `test-api` exposes `testing::graph`, a graph built by reading
inputs, for the tests of `context-format`.
