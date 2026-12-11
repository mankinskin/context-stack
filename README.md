# context-stack

`context-stack` is the standalone workspace for the graph, search, insert, read,
daemon, and CLI/HTTP/MCP crates that are mounted into `context-engine` as the
`context-stack` submodule.

## Repository Map

### Core Algorithm Stack (`crates/`)
Layered libraries (`context-trace < context-search < context-insert < context-read`):

| Crate | What it contains | README |
| --- | --- | --- |
| `crates/context-trace` | Foundation: IDs, atoms, logging, positioned graph store with read traits, navigation core, and v3 interchange/fixtures. | [README](crates/context-trace/README.md) |
| `crates/context-trace-macros` | Proc-macros supporting `context-trace`. | [README](crates/context-trace-macros/README.md) |
| `crates/context-search` | Positioned search; owns search paths, trace states, and the trace cache. | [README](crates/context-search/README.md) |
| `crates/context-insert` | Positioned insertion; owns every mutation (`GraphEdit`) and the insert fixture lane. | [README](crates/context-insert/README.md) |
| `crates/context-read` | Positioned reader; owns the overlay stage and the read fixture lane (public entry point of the algorithm stack). | [README](crates/context-read/README.md) |

### Service, Protocol & Presentation Layer (`runtime/`)

| Crate | What it contains | README |
| --- | --- | --- |
| `runtime/context-telemetry` | Unified `tracing` signals, span sinks, console/process/request traces, measurements, and profile configuration. | [README](runtime/context-telemetry/README.md) |
| `runtime/context-api` | Graph-free protocol (`Request`, `Response`, commands, control, events), `Backend` trait, daemon client (`connect`), paths, display, and test fixtures. | [README](runtime/context-api/README.md) |
| `runtime/context-render` | Projects graphs into protocol/presentation types (labels, text, ASCII DAG render, vertex info, search results). | [README](runtime/context-render/README.md) |
| `runtime/context-format` | Graph file formats: `.ctx` binary codec and interchange import/export. | [README](runtime/context-format/README.md) |
| `runtime/context-daemon` | Store daemon (the only crate that opens graphs): `Graphs`/`LoadedGraph`, `GraphAccess`, `Host` sessions, leases, writer queues, and log queries. | [README](runtime/context-daemon/README.md) |

### User-Facing Tools & Benchmarks (`tools/`)

| Crate | What it contains | README |
| --- | --- | --- |
| `tools/context-cli` | `context-cli`: graph commands, interactive shell, client mode, daemon controls (pure daemon client). | [README](tools/context-cli/README.md) |
| `tools/context-http` | HTTP and WebSocket server hosting `context-daemon` (library and `context-http` binary). | [README](tools/context-http/README.md) |
| `tools/context-mcp` | MCP server on stdio with typed tools (pure daemon client). | [README](tools/context-mcp/README.md) |
| `tools/context-bench` | Consolidated release benchmarks (`context-bench`, zero `test-api`). | [README](tools/context-bench/README.md) |

### Oracle, Frozen Legacy Stack & Supporting Folders

| Folder | What it contains | README |
| --- | --- | --- |
| `ngrams` | N-gram reference/oracle implementation used to generate and verify graph fixtures. | [README](ngrams/README.md) |
| `legacy/context-trace-legacy` | Frozen row model (`Hypergraph`, paths, trace cache); depended on by `ngrams`. | [README](legacy/context-trace-legacy/README.md) |
| `legacy/context-search-legacy` | Frozen row-model search on `context-trace-legacy`. | [README](legacy/context-search-legacy/README.md) |
| `legacy/context-insert-legacy` | Frozen row-model insertion (split-join, overlap closure). | [README](legacy/context-insert-legacy/README.md) |
| `legacy/context-read-legacy` | Frozen row-model reader and its v2 oracle tests. | [README](legacy/context-read-legacy/README.md) |
| `packages/context-types` | Generated TypeScript bindings (`ts-rs`) for `context-api` and `context-telemetry` signals. | [README](packages/context-types/README.md) |
| `research/` | Long-form research notes and theory archives (e.g. `20261127_HASSE_RESEARCH`). | [README](research/20261127_HASSE_RESEARCH/README.md) |
| `agents/plans/` | Workspace-wide implementation plans and index (`<crate>/agents/plans/` holds crate-scoped plans). | [INDEX](agents/plans/INDEX.md) |

## Installable Content

The user-facing executables are `context-cli` (create graphs from text, search them, render small graphs), `context-http` (the daemon and the HTTP/WebSocket server) and `context-mcp` (the MCP server on stdio); install all three (`cargo install --path tools/context-cli`, `--path tools/context-http`, `--path tools/context-mcp`). `context-cli` and `context-mcp` are pure clients: they start the store's daemon as a `context-http daemon run` process (`context-http` next to them or on `PATH`). The algorithm crates are libraries; each crate README is the entry point for its API.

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

- Without `-p` or `--workspace`, cargo builds the workspace's `default-members` (root `Cargo.toml`): the active crates, runtime, oracle, and tools. The frozen `legacy/context-*-legacy` crates are left out; build or test them explicitly with `-p`, e.g. `cargo test -p context-read-legacy --features legacy-tests`. Avoid `--workspace`: it builds every legacy test target and fills the disk.
- Build dirs: nightly cargo keeps one `target/debug/build/<crate>/<hash>/` per unit hash and never prunes old ones. `.cargo/config.toml` unifies features across the workspace (`-Zfeature-unification`) and the root `Cargo.toml` pins `context-trace-macros` debuginfo, so `-p` selections and `cargo build --all-targets` share one hash set. A changed `Cargo.lock`, feature, profile or toolchain still adds a set; reclaim package build artifacts with `cargo clean -p context-http -p context-cli -p context-mcp -p context-daemon -p context-api -p context-telemetry` (never a full `cargo clean`).
- Logging and traces: every binary installs its subscriber with `context_telemetry::init`. Profiles `Test`, `Dev` (debug daemon: log, maximal trace in the daemon's trace directory), `Production`, `Client` (CLI, MCP: quiet console on stderr) use `CONTEXT_LOG`, `CONTEXT_TRACE=off|on|<dir>`, `CONTEXT_CAPTURE=off|debug|trace`, `CONTEXT_PROFILE` and `CONTEXT_TELEMETRY` (or the daemon's `.daemon.telemetry.toml`); `RUST_LOG` is the fallback filter. Spawned daemons inherit these telemetry variables. See [runtime/context-telemetry/README.md](runtime/context-telemetry/README.md). Failed tests write `target/test-logs/<crate>/<test>.jsonl` (always with `CONTEXT_TRACE=1`).
- See [The Cargo Book: cargo test](https://doc.rust-lang.org/cargo/commands/cargo-test.html) and [cargo doc](https://doc.rust-lang.org/cargo/commands/cargo-doc.html).
- Layering: `context-trace < context-search < context-insert < context-read`; each crate depends only on lower layers (guard test `crates_depend_only_on_lower_layers` in `crates/context-trace/src/positioned/tests/guard.rs`).
- The `legacy/context-*-legacy` crates hold the frozen row model (no new code). Their test suites are ignored by default; run them with `cargo test -p context-trace-legacy -p context-search-legacy -p context-insert-legacy -p context-read-legacy --features legacy-tests,test-api`.
- Documentation conventions: human-facing docs live in crate `README.md` / `docs/` and rustdoc; implementation plans live in `<crate>/agents/plans/YYYYMMDD_PLAN_<NAME>.md` (workspace-wide plans in `agents/plans/`) with an `INDEX.md`.
