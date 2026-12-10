# context-stack

context-stack is the standalone repository for the extracted graph, search, insert, and read crates that are mounted back into `context-engine` as the `context-stack` submodule.

## Repository Map

| Child crate or folder | What it contains | Direct README |
| --- | --- | --- |
| [context-api](context-api/README.md) | Protocol of the stack (`Request`, `Response`, commands, control, events), the `Backend` trait, the daemon client (`connect`), daemon paths, display and test fixtures; no graph crates. | [context-api/README.md](context-api/README.md) |
| [context-telemetry](context-telemetry/README.md) | Unified `tracing` signals, span sinks, console/process/request traces, measurements and profile configuration. | [context-telemetry/README.md](context-telemetry/README.md) |
| [context-daemon](context-daemon/README.md) | The store daemon, the only crate that opens graphs: graph registry (`Graphs`, containing `LoadedGraph`s), access coordination (`GraphAccess`), and its host (`Host` owns `TenantSession`s, leases, writer queues and waits); only `context-http` runs it. | [context-daemon/README.md](context-daemon/README.md) |
| [tools/cli/context-cli](tools/cli/context-cli/README.md) | `context-cli`: graph commands, interactive shell, client mode, daemon controls (a pure client of the daemon). | [tools/cli/context-cli/README.md](tools/cli/context-cli/README.md) |
| [tools/http/context-http](tools/http/context-http/README.md) | HTTP and WebSocket server over `context-api` and `context-daemon` (library and `context-http` binary). | [tools/http/context-http/README.md](tools/http/context-http/README.md) |
| [tools/mcp/context-mcp](tools/mcp/context-mcp/README.md) | MCP server with typed tools, local or proxying a running server. | [tools/mcp/context-mcp/README.md](tools/mcp/context-mcp/README.md) |
| [context-trace](context-trace/README.md) | Foundation: ids, atoms, logging, the positioned graph store with read traits, navigation core and v3 interchange/fixtures. | [context-trace/README.md](context-trace/README.md) |
| [context-search](context-search/README.md) | Positioned search; owns search paths, trace states and the trace cache. | [context-search/README.md](context-search/README.md) |
| [context-insert](context-insert/README.md) | Positioned insertion; owns every mutation (`GraphEdit`) and the insert fixture lane. | [context-insert/README.md](context-insert/README.md) |
| [context-read](context-read/README.md) | Positioned reader; owns the overlay stage and the read fixture lane. | [context-read/README.md](context-read/README.md) |
| [context-trace-legacy](context-trace-legacy/README.md) | Frozen row model (pattern-row `Hypergraph`, paths, trace cache) extracted from context-trace. | [context-trace-legacy/README.md](context-trace-legacy/README.md) |
| [context-search-legacy](context-search-legacy/README.md) | Frozen row-model search on context-trace-legacy. | [context-search-legacy/README.md](context-search-legacy/README.md) |
| [context-insert-legacy](context-insert-legacy/README.md) | Frozen row-model insertion (split-join, overlap closure). | [context-insert-legacy/README.md](context-insert-legacy/README.md) |
| [context-read-legacy](context-read-legacy/README.md) | Frozen row-model reader and its v2 oracle tests. | [context-read-legacy/README.md](context-read-legacy/README.md) |
| `deps/petgraph/README.md` | Vendored dependency source used by this repository. | `deps/petgraph/README.md` |

Additional folders without repository-level READMEs yet include `context-trace-macros` and `ngrams`; the submodule wiring for the dependency folders is tracked in `.gitmodules`.

## Installable Content

The user-facing executables are `context-cli` (create graphs from text, search them, render small graphs), `context-http` (the daemon and the HTTP/WebSocket server) and `context-mcp` (the MCP server on stdio); install all three (`cargo install --path tools/cli/context-cli`, `--path tools/http/context-http`, `--path tools/mcp/context-mcp`). `context-cli` and `context-mcp` are pure clients: they start the store's daemon as a `context-http daemon run` process (`context-http` next to them or on `PATH`). The algorithm crates are libraries; each crate README is the entry point for its API.

```bash
context-cli create notes -f notes/ --recursive --glob '*.md'
context-cli search notes "brown fox" --view parents
context-cli shell notes            # commands start the store's daemon (context-http) and reach it through its socket
context-http serve --store .context-engine notes &   # the same daemon with an HTTP/WebSocket listener
context-cli daemon stop            # ends the daemon (Ctrl-C ends a foreground serve)
```

## Workspace Commands

```bash
cargo test
cargo build --all-targets
cargo doc --open
```

- Without `-p` or `--workspace`, cargo builds the workspace's `default-members` (root `Cargo.toml`): the active crates and tools. The frozen `context-*-legacy` crates and the winit-based editor crates are left out; build or test them explicitly with `-p`, e.g. `cargo test -p context-read-legacy --features legacy-tests`. Avoid `--workspace`: it builds every legacy test target and fills the disk.
- Build dirs: nightly cargo keeps one `target/debug/build/<crate>/<hash>/` per unit hash and never prunes old ones. `.cargo/config.toml` unifies features across the workspace (`-Zfeature-unification`) and the root `Cargo.toml` pins `context-trace-macros` debuginfo, so `-p` selections and `cargo build --all-targets` share one hash set. A changed `Cargo.lock`, feature, profile or toolchain still adds a set; reclaim package build artifacts with `cargo clean -p context-http -p context-cli -p context-mcp -p context-daemon -p context-api -p context-telemetry` (never a full `cargo clean`).
- Logging and traces: every binary installs its subscriber with `context_telemetry::init`. Profiles `Test`, `Dev` (debug daemon: log, maximal trace in the daemon's trace directory), `Production`, `Client` (CLI, MCP: quiet console on stderr) use `CONTEXT_LOG`, `CONTEXT_TRACE=off|on|<dir>`, `CONTEXT_CAPTURE=off|debug|trace`, `CONTEXT_PROFILE` and `CONTEXT_TELEMETRY` (or the daemon's `.daemon.telemetry.toml`); `RUST_LOG` is the fallback filter. Spawned daemons inherit these telemetry variables. See [context-telemetry/README.md](context-telemetry/README.md). Failed tests write `target/test-logs/<crate>/<test>.jsonl` (always with `CONTEXT_TRACE=1`).
- See [The Cargo Book: cargo test](https://doc.rust-lang.org/cargo/commands/cargo-test.html) and [cargo doc](https://doc.rust-lang.org/cargo/commands/cargo-doc.html).
- Child crate workflows and crate-specific commands live in [context-api/README.md](context-api/README.md), [context-telemetry/README.md](context-telemetry/README.md), [context-daemon/README.md](context-daemon/README.md), [context-trace/README.md](context-trace/README.md), [context-search/README.md](context-search/README.md), [context-insert/README.md](context-insert/README.md), and [context-read/README.md](context-read/README.md).
- Layering: context-trace < context-search < context-insert < context-read; each crate depends only on lower layers (guard test `crates_depend_only_on_lower_layers` in `context-trace/src/positioned/tests/guard.rs`).
- The `context-*-legacy` crates hold the frozen row model (no new code). Their test suites are ignored by default; run them with `cargo test -p context-trace-legacy -p context-search-legacy -p context-insert-legacy -p context-read-legacy --features legacy-tests,test-api`.
