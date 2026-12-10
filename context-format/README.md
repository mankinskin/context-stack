# context-format

Graph file formats: pure functions over bytes, strings and graphs.

| Module | Content |
|--------|---------|
| `native` | the `.ctx` codec: `MAGIC`, `FORMAT_VERSION`, `GraphMeta`, `now`, `encode`, `decode`, `check_inputs`, `read_meta_from` |
| `export` | `export(view, meta, format, gate, cap)`: interchange (size gated) or native (base64) |
| `import` | `import(name, data)`: validated graph and input log from interchange or native data |

```text
b"CTXG" | format_version: u32 | meta_len: u64 | meta (JSON)
        | graph_len: u64 | graph (bincode PositionedGraph) | crc32: u32
```

Opening files, locking and atomic replacement stay in the store of
`context-daemon`. Depends on `context-render` (the view and size gate),
`context-trace` and `context-api`; `context-render` never depends on it.
