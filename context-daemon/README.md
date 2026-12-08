# context-daemon

The store daemon of the context stack: it hosts graphs for many tenants.
`context_daemon::Host` keeps one `context_api::Session` and adds tenants
(registered by `hello`), their event channels, leases per graph (shared or
exclusive, implicit or pinned), FIFO writer queues, closes, idle unloads and
waits with estimates (`src/host/`; the locking rules are in the doc comment
of `src/host/mod.rs`).

Only [context-http](../tools/http/context-http/README.md) runs it: the
daemon process (`context-http daemon run`, `serve`) maps credentials to a
`Caller` and forwards requests and events to the `Host`. Clients
(`context-cli`, `context-mcp`) reach the daemon through
`context_api::connect` and never construct a `Host`.

## Testing

```sh
cargo test -p context-daemon
```

The host tests (`src/host/tests/`) cover leases, the lifecycle (close,
shutdown, idle exit), writer queues and tenants with an injected clock.
