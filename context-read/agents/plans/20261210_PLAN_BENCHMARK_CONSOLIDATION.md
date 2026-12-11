# Plan: Consolidate benchmarks into `tools/bench` (`context-bench`) with `clap`

**Date:** 2026-12-10 · **Status:** ✅ done (P1–P5 implemented & verified) ·
**Scope:** New workspace crate `tools/bench` (`context-bench`); cleanup of
`context-read`, `context-daemon`, and `context-trace` benchmark targets.
No algorithm, protocol, or runtime semantics changes.

## 1. Goal

Consolidate the repository's scattered, hand-parsed benchmark binaries and
contaminated `[[bench]]` targets into one dedicated `clap`-based benchmark
crate (`tools/bench`, package `context-bench`) that:

1. Uses `clap` (`derive` + `env`) for consistent, self-documenting CLI
   subcommands, flags, defaults, and validation.
2. Shares one tested implementation of corpus loading, Unicode-safe
   `partition_chars`, summary statistics (`median`, spread, throughput),
   formatted tables, and CSV writers (`target/bench-results/`).
3. Compiles **without `context-trace/test-api`** so every release benchmark
   measures true production performance (no per-edit content validation).
4. Removes benchmark binaries and benchmark-only features/dependencies from
   library crates (`context-read`, `context-daemon`).
5. Retires stale plan-specific benches that compare against removed code or
   now-deleted implementations.

## 2. Current problems

| Target | Problem |
|---|---|
| `context-read/src/bin/read_scaling.rs` | Hand-rolled `env::args()` positional parser; duplicates corpus/partition/stats/CSV helpers; pollutes `context-read` with `scaling` feature and binary. |
| `context-daemon/src/bin/read_chunking.rs` | Hand-rolled `env::args()` flag parser (different style from `read_scaling`); duplicates ~200 lines of partition/stats/CSV/table code; pollutes `context-daemon` with a `[[bin]]`. |
| `context-read/benches/oracle_speedup.rs` | Hand-rolled `env::args()` parser; requires `test-api` (only to load fixture manifests), which enables per-edit content validation in release builds and distorts reader timings. |
| `context-read/benches/staging.rs`, `staging_commit.rs`, `staging_memory.rs` | `[[bench]]` targets pull in `[dev-dependencies]` (`context-trace/test-api`), contaminating release timings. `staging_commit` was built to compare overlay vs now-deleted tagged staging. |
| `context-trace/benches/read_range.rs` | Benchmarks `read_range` against copied-in bodies of two deleted pre-refactor functions (transport plan S4). |

## 3. Target architecture

### 3.1 Crate layout

Add `tools/bench` (`package.name = "context-bench"`) to root `Cargo.toml`
`workspace.members` and `workspace.default-members`:

```text
tools/bench/
  Cargo.toml
  src/
    main.rs          # clap Parser + Subcommand dispatch
    common.rs        # CorpusArgs, load_corpus, builtin_corpus, partition_chars,
                     # Stats (median/min/max), CsvWriter, table formatting + unit tests
    reader.rs        # `read input`, `read compare` (R1–R3), `read probe` (R4)
    daemon.rs        # `daemon chunking` (D1–D3, defer/auto/both), TempStoreDir
    oracle.rs        # `oracle` (reader vs ngrams::parse_corpus, no test-api)
    bin/
      memory.rs      # (optional) peak/retained heap bytes with #[global_allocator]
```

### 3.2 Dependencies and guard compatibility

`tools/bench/Cargo.toml` depends only on normal (non-`test-api`) features:

- `clap = { version = "4", features = ["derive", "env"] }`
- `context-read = { path = "../../context-read", default-features = false }`
- `context-daemon = { path = "../../context-daemon", default-features = false }`
- `context-api = { path = "../../context-api", default-features = false }`
- `context-telemetry = { path = "../../context-telemetry" }`
- `context-trace = { path = "../../context-trace", default-features = false, features = ["interchange"] }`
- `ngrams = { path = "../../ngrams" }` (for `oracle` subcommand)
- `rand = "0.9"`, `serde = { version = "1", features = ["derive"] }`,
  `serde_json = "1"`, `tracing = "0.1"`, `tracing-subscriber = { version = "0.3", features = ["registry"] }`

Guard compatibility:
- `no_normal_dependency_enables_test_api`: satisfied (no `test-api` anywhere).
- `only_insertion_and_the_reader_enable_the_edit_feature`: satisfied (`context-bench` never enables `context-trace/edit`).
- `crates_depend_only_on_lower_layers`: satisfied (`context-bench` is not a stack/legacy crate and does not directly depend on `*-legacy`).
- `no_max_level_features_of_tracing`: satisfied.

### 3.3 Unified `clap` CLI

Shared `CorpusArgs` flattened into corpus-based subcommands:

- `--corpus <PATH>` (optional; defaults to deterministic built-in corpus)
- `--chars <N>` (default `16000`)
- `--chunks <C1,C2,...>` (comma-delimited via `clap` `value_delimiter = ','`; defaults to `[1000, 4000, 16000, 64000]` filtered to `< chars`)
- `--runs <K>` (default `3`, `value_parser = clap::value_parser!(u64).range(1..)` or `usize >= 1`)
- `--csv <PATH>` (default under `target/bench-results/<subcommand>.csv`)

Subcommands:

```text
context-bench read input    --corpus <PATH> --chars <N> [--dump <FILE>] [--trace <FILE>]
context-bench read compare  [--corpus <PATH>] [--chars <N>] [--chunks ...] [--runs <K>] [--steps] [--no-read-set] [--csv <PATH>]
context-bench read probe    [--corpus <PATH>] [--chars <N>] [--chunk <C>] [--probe-size <P>] [--prefixes ...] [--runs <K>] [--csv <PATH>]
context-bench daemon chunking [--corpus <PATH>] [--chars <N>] [--chunks ...] [--runs <K>] [--save defer|normal|both] [--no-d3] [--csv <PATH>]
context-bench oracle        [--budget <SECS>] [--no-timeout] [--filter <SUBSTR>] [--csv <PATH>]
```

For `oracle`, read the fixture manifest JSON directly from
`context-trace/tests/fixtures/v3/manifest.json` (or `context-trace`'s fixture
directory) instead of importing `context_trace::positioned::fixtures` so
`test-api` is not required.

## 4. Implementation tasks

### P1 — Scaffold `tools/bench` (`context-bench`) and shared `common` module

- Create `tools/bench/Cargo.toml` and add `"tools/bench"` to root `Cargo.toml`.
- Implement `src/common.rs` with `CorpusArgs`, `load_corpus`, `builtin_corpus`,
  `partition_chars`, `default_chunk_sizes`, `median`/spread helpers,
  `create_csv`, `sibling_csv`, and unit tests for Unicode partitioning,
  lossless reconstruction, and stats.
- Wire top-level `clap` CLI in `src/main.rs`.

### P2 — Port reader benchmarks and remove `read_scaling`

- Move `input`, `compare` (R1–R3), and `probe` (R4) into `tools/bench/src/reader.rs`
  (dropping the legacy redundant `graph` alias once `read probe` covers it).
- Delete `context-read/src/bin/read_scaling.rs`.
- Remove `[[bin]] name = "read_scaling"` and the `scaling` feature from
  `context-read/Cargo.toml` (confirm no other target references `scaling`).

### P3 — Port daemon chunking benchmark and remove `context-daemon` binary

- Move `D1`/`D2`/`D3` + `TempStoreDir` + `BenchHost` into `tools/bench/src/daemon.rs`,
  reusing `common.rs` for corpus loading, partitioning, stats, and CSV output.
- Delete `context-daemon/src/bin/read_chunking.rs` and its `[[bin]]` entry in
  `context-daemon/Cargo.toml`.

### P4 — Port `oracle` speedup benchmark without `test-api`

- Move `context-read/benches/oracle_speedup.rs` into `tools/bench/src/oracle.rs`
  using `clap` (`--budget`, `--no-timeout`, `--filter`, `--csv`) and loading
  fixture scenario inputs directly from disk without `test-api`.
- Delete `context-read/benches/oracle_speedup.rs` and remove `[[bench]] name = "oracle_speedup"`
  and the `long-bench` feature from `context-read/Cargo.toml`.

### P5 — Clean up stale plan-specific benches

- Remove `context-read/benches/staging.rs` and `context-read/benches/staging_commit.rs`
  (and their `[[bench]]` entries + unused `criterion` dev-dependency from
  `context-read/Cargo.toml`).
- Decide on `context-read/benches/staging_memory.rs`:
  - Either move it to `tools/bench/src/bin/memory.rs` (keeping `#[global_allocator]`
    isolated in its own binary and free of `test-api`), or delete it if peak-heap
    tracking is no longer needed.
- Trim `context-trace/benches/read_range.rs`: remove the two inlined bodies of
  deleted pre-refactor functions (or remove the bench if no longer needed).
- Update `context-read/agents/plans/20261210_PLAN_READ_CHUNKING_BENCHMARK.md`
  command examples and `context-read/agents/plans/INDEX.md`.

## 5. Validation

- `cargo test -p context-bench` passes unit tests (`partition_chars`, stats, CLI parsing).
- Workspace dependency guards pass:
  - `cargo test -p context-trace --lib positioned::tests::guard`
  - `cargo test -p context-cli --test guard`
  - `cargo test -p context-telemetry --test guard`
- Release build & smoke runs:
  - `cargo run --release -p context-bench -- --help`
  - `cargo run --release -p context-bench -- read compare --chars 4000 --chunks 500,1000,2000 --runs 2`
  - `cargo run --release -p context-bench -- read probe --chars 4000 --chunk 1000 --probe-size 500 --runs 2`
  - `cargo run --release -p context-bench -- daemon chunking --chars 4000 --chunks 500,1000,2000 --runs 2`
  - `cargo run --release -p context-bench -- oracle --filter periodic --budget 5`
- Verify `cargo tree -p context-bench -e features | grep test-api` produces no matches.
- `git diff --check` is clean.
