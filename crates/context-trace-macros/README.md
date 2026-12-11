# `context-trace-macros`

Procedural macros supporting [`context-trace`](../context-trace/README.md).

Note: `[profile.dev.package.context-trace-macros]` in the workspace root
`Cargo.toml` pins `debug = false` so proc-macro builds do not re-hash dependent
test units across `cargo` invocations.
