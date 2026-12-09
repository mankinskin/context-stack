# 03 — Algorithm-side crates: lookup, render, format

## 1. `context_search::lookup` (B2)

Moves `find` and the outcome classification out of
`context-daemon/src/ops/search.rs` (l. 91–196) into
`context-search/src/lookup.rs`:

```rust
pub enum Lookup {
    /// Empty query, or chars that are no atom of the graph.
    NotFound { unknown: Vec<char> },
    /// The query is exactly this vertex (`response` is `None` for a
    /// single-atom query the search does not search beyond).
    Vertex { token: VertexIndex, response: Option<Response> },
    /// The query is a proper part of `response.root_token()`.
    Contained { response: Response },
    /// Only the first `matched` chars of the query matched.
    Partial { response: Response, matched: usize },
}

impl Lookup {
    pub fn response(&self) -> Option<&Response>;
}

pub fn lookup<G: GraphRead + ?Sized>(graph: &G, query: &str) -> Result<Lookup, SearchError>;
```

The daemon keeps no search code: the mapping `Lookup` → `SearchResult`
(outcome, path, parents) moves to `context-render` in B3 (T16).

Tests (`context-search/src/tests/lookup.rs`, on v3 fixtures): one case per
variant — unknown char (`NotFound { unknown: ['z'] }`), empty query
(`NotFound { unknown: [] }`), a whole vertex, a contained span, a partial
match with its `matched` count. The daemon's acceptance search tests
(`context-daemon/tests/acceptance/search.rs`) stay green unchanged.

## 2. Crate `context-render` (B3)

Presentation of graph objects as protocol types and text.

| From (`context-daemon/src/`) | To (`context-render/src/`) |
|------------------------------|----------------------------|
| `ascii_graph.rs` | `ascii.rs` |
| `ops/render/mod.rs`, `ops/render/tests.rs` | `render/mod.rs`, `render/tests.rs` (formats ascii, dot, mermaid, json; `check_gate`, `subgraph`) |
| `ops/text.rs` | `text.rs` (`token_info`, `span_info`, `text`, `width`, `label_width`, `resolve_vertex`, `DEFAULT_LIMIT`, `DEFAULT_LABEL_WIDTH`) |
| `ops/search.rs` `path_info` (l. 198) | `path.rs` |
| `ops/search.rs` `search`, `Found::outcome` (after B2: `outcome`) | `search.rs` (`search_result(view, &Lookup, SearchView, &Limits)`, T16) |
| `ops/info.rs` (`inputs`, `parents`, `vertex`, `validate`) | `info.rs` (T16) |
| `ops/mod.rs` `View { name, graph, meta }` | `GraphView { name, graph, inputs: &[InputRecord] }` (T15) |

Dependencies: `context-trace`, `context-search` (`Response` for the path
view), `context-api` (protocol types, `ApiError`), `ascii_dag`. The
daemon drops `ascii_dag`.

## 3. Crate `context-format` (B3)

Serialized forms of a graph.

| From (`context-daemon/src/`) | To (`context-format/src/`) |
|------------------------------|----------------------------|
| `store/file.rs`: `MAGIC`, `FORMAT_VERSION`, `GraphMeta`, `encode`, `decode`, `check_inputs`, `now` | `native.rs` |
| `base64.rs` | `base64.rs` |
| `ops/export.rs` `export`, `import` | `export.rs`, `import.rs` |

`store/file.rs` keeps the file functions (`read_meta`, `read`), which call
`context_format::native::decode`. Dependencies: `context-trace`
(features `interchange`, `serde`), `context-render` (gate, corpus text),
`context-api`, `serde_json`.

## 4. Rules for both crates

- Move only (redesign 03 §3): test names equal modulo the crate path;
  moved lines equal as a multiset; no assertion changes.
- Both become workspace members and default members (root `Cargo.toml`).
- `context-api` does not depend on them; guard in
  `tools/cli/context-cli/tests/guard.rs` extended: `cargo metadata` shows
  no `context-render`/`context-format` in `context-api`'s dependencies.
- READMEs: one per crate, linked from the root README's map.
