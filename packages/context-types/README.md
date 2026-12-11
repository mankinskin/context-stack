# `@context-stack/context-types`

Generated TypeScript bindings for the `context-api` protocol types and
`context-telemetry` trace signals (`ts-rs`).

## Regeneration

Do not edit files under `src/generated/` by hand. Regenerate from the
`context-stack` workspace root:

```bash
# Protocol types (context-api / context-daemon)
cargo test -p context-api -p context-daemon \
  --features context-api/ts-gen,context-daemon/ts-gen \
  --lib export_bindings

# Trace signals and SignalFields barrel (src/generated/signals/index.ts)
cargo test -p context-daemon --features ts-gen --lib ts_signals
```
