# 01 — Crates: one server, pure clients

## 1. Today

```text
context-cli ──features server, mcp──► context-http ──► context-mcp
     │                                    │                │
     └──────────────┬─────────────────────┴────────────────┘
                    ▼
               context-api  (protocol, client, Session, ops, store, logs,
                             progress, AND daemon/host = the daemon core)
```

- `Host` (`context-api/src/daemon/host/`, 13 files, 3122 lines, plus
  `host/tests/`, 1088 lines) is used only by `context-http`
  (`lib.rs`, `state/`, `daemon/`, `mcp/`).
- `context-cli` links `context-http` (`serve`, `daemon run`) and
  `context-mcp` (`context-cli mcp`); `connect` spawns the caller's own
  binary as the daemon when it can host one (`ConnectOptions::self_hosts`,
  `context-api/src/daemon/connect/reach/start.rs`).
- `--daemon off|auto` open graphs in the client
  (`context-api/src/daemon/connect/in_process.rs`); test harnesses of all
  three tools use it.
- `context-mcp/src/client/` is the MCP server's backend (`DaemonClient`),
  not a client application.

## 2. Target

```text
context-cli ─────────────┐        context-http (binary: the daemon, the only server)
context-mcp ──┐          │          │  routes, listeners, tokens, /v1/mcp
              │          │          ├──► context-mcp (tool handlers for /v1/mcp)
              ▼          ▼          ▼
           context-api ◄──────── context-daemon (Host: tenants, leases,
   (protocol, client, connect,       admission, blocking, work estimates,
    display, paths, progress view)   progress events; with O1(b) also
                                      Session, ops, store, logs)
```

| Crate | Role | Depends on |
|-------|------|-----------|
| `context-api` | Protocol (`Request`, `Response`, `Command`, `Control`, `Event`), the `Backend` trait, the client (`RemoteBackend`, `connect`), daemon paths, the display module, the client-side progress view, test fixtures (`test-api`) | graph crates only for the types the protocol carries (O1) |
| `context-daemon` (new, `context-daemon/`) | Hosting: `Host` and its backend, work estimates and rates, progress emission | `context-api` (and the graph crates) |
| `context-http` | The daemon process and network server: `daemon run`, `serve`, listeners, auth, routes, WebSocket, `/v1/mcp` | `context-daemon`, `context-api`, `context-mcp` |
| `context-mcp` | MCP stdio server (`server/`) and its daemon backend (`backend/`, renamed from `client/`) | `context-api` |
| `context-cli` | Commands, shell, display; starts `context-http daemon run` as a process | `context-api` |

Rules:

- Only `context-daemon` opens graphs (after B1 with O1(b), only it can).
- Clients never construct `Host`, `HostBackend` or `Session`; the CLI guard
  test (`tools/cli/context-cli/tests/guard.rs`) is extended to the MCP
  crate's `src/` and to `context-daemon` types.
- Test-only exceptions: `context-cli` and `context-mcp` may use
  `context-daemon` (and `context-cli` also `context-http`) as
  **dev-dependencies** to run a daemon inside a test. `context-mcp` uses
  `context-daemon` (not `context-http`, which depends on `context-mcp`) so
  there is no dependency cycle.

## 3. `context-daemon` (A4)

- New workspace member and default member `context-daemon` (root
  `Cargo.toml` `members` and `default-members`).
- Moves `context-api/src/daemon/host/**` to `context-daemon/src/host/**`
  unchanged except for paths: `crate::` items of `context-api` become
  `context_api::`. Items the host needs from `context-api` that are
  `pub(crate)` today (e.g. parts of `session`, `progress`, `util`) become
  `pub` with a doc line, or move with the host if only the host uses them.
- `context_api::host` and `context_api::daemon::host` re-exports are
  removed (no cycle allows them); `context-http` imports from
  `context_daemon`.
- No behaviour change; the host tests move along and keep their names.

## 4. Pure CLI (A5)

- Remove features `server` and `mcp` and the optional dependencies on
  `context-http`, `context-mcp`, `tokio` (if only these use it) and
  `tracing-subscriber` (`tools/cli/context-cli/Cargo.toml`).
- Remove `TopCommand::Serve`, `TopCommand::Mcp`, `DaemonCommand::Run` and
  `McpArgs` (`args/mod.rs`), `serve.rs`, `mcp.rs`, `daemon/run.rs`,
  `runtime.rs` if unused.
- `options.self_hosts` is no longer set; remove the field and the "own
  binary" branch in `connect/reach/start.rs` (the host binary is
  `context-http` next to the caller or on `PATH`, or `ConnectOptions::host`).
- `context-cli daemon start|stop|status|configure` stay (control commands
  over the socket; `start` spawns `context-http`).
- Tests that served in process (`backend/tests.rs`, `tests/mcp_proxy.rs`,
  …) use `context-http` as a dev-dependency or are removed with the
  feature they tested (`mcp_proxy.rs` tests `context-cli mcp`; its cases
  that matter move to `context-mcp`'s suites).
- Docs: the root README and `context-cli/README.md` name `context-http
  serve` and `context-mcp` instead of `context-cli serve` and
  `context-cli mcp`; the VS Code MCP config examples point to
  `context-mcp`.

## 5. No in-process mode (A6)

- `DaemonMode` keeps `Connect` and `Start` (`NAMES` = `["connect",
  "start"]`); default `Start` (O9). `--daemon off|auto` are rejected by
  clap with the list of values.
- Remove `connect/in_process.rs` (`InProcess`), `Route::InProcess` and the
  branches choosing it (`connect/mod.rs`, `connect/connection.rs`,
  `connect/reach/mod.rs`); `Lifetime` keeps only what remote connections
  use.
- `context-mcp`: `backend/` (after A2) drops its in-process route and
  error hints for `--daemon off`; hints that recommended `--daemon off`
  (daemon-plan §5.7) now recommend `context-cli daemon status` and the log
  path.
- `context-cli` shell: `shell/commands.rs` no longer offers in-process
  sessions.
- Test harnesses that used `--daemon off`
  (`context-mcp/tests/tools/harness.rs`, `context-http/tests/mcp_http/tools.rs`,
  `context-cli/src/backend/tests.rs`) run against a daemon started in the
  test (dev-dependency, §2) or use `with_backend` with a `HostBackend`.
- `Input::File` stays a client-side input: clients read files and send
  texts (the daemon reads no client paths).
- Memory/doc update: the repository memory about `--daemon off|auto|…`
  routing is replaced when A6 lands.

## 6. Rename (A2)

`tools/mcp/context-mcp/src/client/` → `src/backend/` (`git mv`), module
`client` → `backend`, doc comments say "the server's backend: a client of
the store daemon". The public type `context_mcp::DaemonClient` (re-exported
in `lib.rs`) keeps its name; only the module path changes.
