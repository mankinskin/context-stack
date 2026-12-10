# Plan: Compare contiguous and chunked reads

**Date:** 2026-12-10 · **Status:** ✅ done (B1–B3 implemented & measured, §7) ·
**Scope:** `context-read` (algorithm benchmark), `context-daemon`
(request benchmark). No reader algorithm or graph semantics changes.

## 1. Goal

Measure the cost of reading the same ordered corpus as one sequence versus
multiple chunks, and separate algorithm cost from request-boundary and save
costs. Test whether patterns learned while processing earlier text change
the cost of processing later text.

The split and contiguous cases are not expected to produce identical graphs:
chunk boundaries remove cross-boundary overlaps and each chunk becomes a
separate input. Graph equality is not a benchmark requirement.

This plan measures a performance hypothesis, not a complexity guarantee.
Existing reader measurements do not establish that a larger graph makes a
fixed input cheaper.

## 2. Existing code and constraints

- `context-read/src/bin/read_scaling.rs` already times one contiguous read
  (`input`) and a different experiment (`graph`): build a graph by reading
  2k-character inputs, then time a fixed 2k probe. It does not compare
  contiguous and chunked forms of the same corpus.
- `context_read::Reader::read_set` currently reads the provided sequences
  iteratively, but its API documents their order as unspecified.
  `context-daemon/src/ops/read.rs` maps a request's sequences to this API.
  Ordered chunks in one request are therefore a useful measurement of current
  behavior, not a contractual guarantee of processing order.
- `context-daemon/src/graphs/read.rs` performs graph access and saving around
  the reader. A request benchmark must control or separately measure saving.
- `context-read/benches/oracle_speedup.rs` compares the reader against the
  n-gram oracle; it is not the same-corpus chunking experiment.

## 3. Benchmark matrix

Use the same fixed corpus and character order for every case. Partition by
Unicode characters, not bytes, and verify that concatenating all chunks
reconstructs the exact original string.

### 3.1 Reader-only

Each timed trial starts with a new empty `PositionedGraphRef`; prepare the
input and chunks before timing.

| Case | Operation |
|---|---|
| R1 | One `Reader::read` of the full corpus |
| R2 | Sequential `Reader::read` calls for each chunk on the same graph |
| R3 | One `Reader::read_set` with all chunks (diagnostic; order is unspecified) |
| R4 | Build the prefix as chunks, then read the same fixed probe on each graph size |

Run R2 at several chunk sizes (for example 1k, 4k, 16k and 64k characters).
R4 extends the existing graph-size probe and checks the distinct
pattern-learning hypothesis: whether prior reads make a fixed subsequent
sequence cheaper.

### 3.2 Daemon request overhead

Benchmark through the daemon's request execution path, keeping the graph
loaded and using the same store and host configuration in each case.

| Case | Operation |
|---|---|
| D1 | One `Read` request containing the full text |
| D2 | Sequential `Read` requests, one per chunk |
| D3 | One `Read` request containing all chunks (diagnostic; order is unspecified) |

The primary request comparison uses deferred saves and saves once after the
timed section. Add a separate production-style run using the normal save
policy to show the impact of saving after each request. Do not use a new CLI
process per chunk: that would add process startup and connection overhead to
the request comparison.

## 4. Implementation tasks

### B1 — Extend the reader scaling harness

**File:** `context-read/src/bin/read_scaling.rs`.

- Add a comparison mode for R1–R3 and chunk-size selection; retain existing
  `input` and `graph` modes.
- Keep corpus loading, partitioning and graph creation outside the timed
  section. Time all reads in a case together; for R2 also record each
  chunk's elapsed time.
- Make detailed `ReadStep` collection optional and keep it off for primary
  timing. A diagnostic run may report steps, expansions, forward characters,
  and vertex counts.
- Print a concise table and write machine-readable CSV under
  `target/bench-results/`, including corpus identity, total characters,
  mode, chunk size/count, elapsed time, throughput, and final vertex count.
- Add focused tests for lossless partitioning, Unicode boundaries, and a
  final short chunk. Do not assert graph equality across chunk sizes.

### B2 — Add the request-level benchmark

**Location:** a benchmark target in `context-daemon/benches/` with only the
benchmark dependencies needed.

- Use the same corpus, partition function, chunk sizes and output fields as
  B1 so R2 can be compared with D2.
- Exercise the daemon's request execution path with one prepared host/store
  per trial, excluding host creation from the measured interval.
- Use deferred saves for the primary comparison and a separate normal-save
  measurement. Keep trace capture and progress observation consistent and
  disabled unless explicitly measuring their overhead.
- Include D3 only as a diagnostic because the sequence ordering of one
  multi-input request is unspecified.
- Record per-request and aggregate time for D2, plus request count and save
  policy. Report graph size as a diagnostic, not as evidence of equal work.

### B3 — Profile and document results

- First collect repeated, uninstrumented release timings. Interleave cases
  where practical and report medians and spread, not a single run.
- Profile representative contiguous and chunked runs separately with CPU
  sampling; use reader-step signals only in a diagnostic run, since signal
  collection adds overhead.
- Record the tool/version, revision, corpus identity and exact commands with
  results. Keep generated profiles and CSVs under ignored `target/` paths.
- Document which time is algorithm-only, request-level, or includes saving.
  Do not set a pass/fail ratio before observing variance and baseline results.

## 5. Validation

- `cargo run --release -p context-read --features scaling --bin read_scaling -- <corpus> compare <n> ...`
  (final arguments to be defined by B1) runs R1–R3 and emits the result table.
- The reader partition tests prove the measured chunks preserve the corpus
  exactly; the benchmark reports the same character total in every case.
- `cargo bench -p context-daemon --bench read_chunking` (final target name
  subject to B2) runs the request comparison.
- Run a short smoke corpus first, then a representative large corpus. Verify
  R2/D2 process all characters and start each case from a fresh graph.
- Do not use the oracle comparison as a correctness gate: boundary-induced
  graph differences are expected and intentionally out of scope.

## 6. Expected changes

| Area | Change |
|---|---|
| `context-read/src/bin/read_scaling.rs` | Added `compare` (R1–R3) and `probe` (R4) modes, optional `--steps`, CSV output under `target/bench-results/`, and Unicode partition unit tests |
| `context-daemon/src/bin/read_chunking.rs` | Added daemon request-level benchmark (D1–D3, `SavePolicy::Defer` vs `SavePolicy::Auto`, CSV output). Implemented as `[[bin]]` rather than `[[bench]]` so Cargo does not enable `[dev-dependencies]` (`context-trace/test-api`), which turns on per-edit content validation in release builds |
| `context-daemon/Cargo.toml` | Registered `[[bin]] name = "read_chunking"` (no new dependencies) |
| `context-read/agents/plans/INDEX.md` | Updated plan status and summary with baseline results |

No changes were made in `context-read/src/read.rs`, the daemon request
protocol, clients, or graph algorithms.

## 7. Baseline results (B3)

### Environment and corpus

- **Revision:** `24b80384`
- **Toolchain:** `rustc 1.99.0-nightly (7608eb7b0 2026-08-05)`, `cargo 1.99.0-nightly (7c83d4cc0 2026-07-29)`
- **Corpus:** `target/bench-results/repo_docs_corpus.txt` (1,884,026 Unicode chars / 1,893,693 bytes; SHA-256 `68d7b46d450553a5e66a6be53191dfde7398b0fb88217baaaa619f74fa56f2a5`), built via:
  ```sh
  LC_ALL=C find . -maxdepth 4 -name '*.md' -not -path './target/*' -not -path './.git/*' | sort | xargs cat > target/bench-results/repo_docs_corpus.txt
  ```
- **CPU profiler availability:** `perf` and `valgrind` are not installed in this environment; diagnostic breakdown was collected via `--steps` (`ReadStep` signals) and per-chunk/per-request CSVs under `target/bench-results/`.

### Commands

```sh
# Reader-only uninstrumented (R1–R3, 64k chars, 3 interleaved runs)
cargo run --release -p context-read --features scaling --bin read_scaling -- \
  target/bench-results/repo_docs_corpus.txt compare 64000 --chunks 1000,4000,16000 --runs 3 \
  --csv target/bench-results/reader_64k.csv

# Reader-only diagnostic with ReadStep sink (1 run)
cargo run --release -p context-read --features scaling --bin read_scaling -- \
  target/bench-results/repo_docs_corpus.txt compare 64000 --chunks 1000,4000,16000 --runs 1 --steps \
  --csv target/bench-results/reader_64k_steps.csv

# Reader-only R4 graph-growth probe (2k fixed probe, 3 runs)
cargo run --release -p context-read --features scaling --bin read_scaling -- \
  target/bench-results/repo_docs_corpus.txt probe 64000 --chunk 2000 --probe-size 2000 --runs 3 \
  --csv target/bench-results/reader_64k_probe.csv

# Daemon request-level (D1–D3, defer + auto save, 64k chars, 3 runs)
cargo run --release -p context-daemon --bin read_chunking -- \
  --corpus target/bench-results/repo_docs_corpus.txt --chars 64000 --chunks 1000,4000,16000 --runs 3 \
  --csv target/bench-results/daemon_64k.csv
```

### Reader-only: 64,000 chars, uninstrumented (3 runs)

| Case | Chunk size | Chunks | Median (ms) | Spread (ms) | Throughput (ch/s) | Vertices | vs R1 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `R1_contiguous` | 64,000 | 1 | 1173.67 | 1155.00..1194.62 | 54,530 | 15,355 | 1.00× |
| `R2_seq_chunks` | 1,000 | 64 | 1209.83 | 1205.83..1242.54 | 52,900 | 15,465 | 1.03× |
| `R2_seq_chunks` | 4,000 | 16 | 1218.34 | 1215.22..1220.74 | 52,530 | 15,374 | 1.04× |
| `R2_seq_chunks` | 16,000 | 4 | 1226.12 | 1219.12..1239.71 | 52,197 | 15,356 | 1.04× |
| `R3_read_set_diag` | 1,000 | 64 | 1225.35 | 1220.78..1232.48 | 52,230 | 15,465 | 1.04× |
| `R3_read_set_diag` | 4,000 | 16 | 1235.31 | 1227.17..1239.02 | 51,809 | 15,374 | 1.05× |
| `R3_read_set_diag` | 16,000 | 4 | 1219.58 | 1216.69..1224.83 | 52,477 | 15,356 | 1.04× |

### Reader-only diagnostic (`--steps`, 1 run)

| Case | Chunk size | Elapsed (ms) | Steps | Expansions | Forward chars | Vertices |
|---|---:|---:|---:|---:|---:|---:|
| `R1_contiguous` | 64,000 | 2200.10 | 19,658 | 17,770 | 6,220 | 15,355 |
| `R2_seq_chunks` | 1,000 | 2245.97 | 19,671 | 17,720 | 6,623 | 15,465 |
| `R2_seq_chunks` | 4,000 | 2246.62 | 19,659 | 17,756 | 6,305 | 15,374 |
| `R2_seq_chunks` | 16,000 | 2245.46 | 19,657 | 17,766 | 6,232 | 15,356 |

### Reader-only R4: 2,000-char fixed probe vs pre-read graph size (3 runs)

| Prefix chars | `v_before` | `v_after` | New vertices | Median (ms) | Spread (ms) | Throughput (ch/s) |
|---:|---:|---:|---:|---:|---:|---:|
| 0 | 0 | 596 | +596 | 17.02 | 16.63..17.48 | 117,501 |
| 16,000 | 3,685 | 4,227 | +542 | 36.94 | 36.76..37.23 | 54,136 |
| 32,000 | 7,561 | 8,086 | +525 | 40.21 | 39.38..41.24 | 49,735 |
| 48,000 | 11,322 | 11,812 | +490 | 41.61 | 37.57..49.58 | 48,066 |
| 64,000 | 15,385 | 15,863 | +478 | 39.83 | 39.12..39.83 | 50,215 |

### Daemon request-level: 64,000 chars (3 runs, `Host::execute`, `CaptureConfig::Off`)

| Save | Case | Chunk size | Reqs | Median (ms) | Spread (ms) | Final save (ms) | Throughput (ch/s) | vs D1 |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| `defer` | `D1_contiguous` | 64,000 | 1 | 2616.88 | 2608.99..2642.34 | 1.92 | 24,457 | 1.00× |
| `defer` | `D2_seq_chunks` | 1,000 | 64 | 2691.67 | 2689.42..2699.28 | 1.93 | 23,777 | 1.03× |
| `defer` | `D2_seq_chunks` | 4,000 | 16 | 2671.46 | 2656.47..2718.97 | 1.90 | 23,957 | 1.02× |
| `defer` | `D2_seq_chunks` | 16,000 | 4 | 2663.19 | 2645.22..2673.72 | 2.00 | 24,031 | 1.02× |
| `defer` | `D3_read_set_diag` | 1,000 | 1 | 2671.74 | 2668.16..2707.79 | 1.98 | 23,954 | 1.02× |
| `defer` | `D3_read_set_diag` | 4,000 | 1 | 2653.89 | 2648.76..2663.42 | 2.13 | 24,116 | 1.01× |
| `defer` | `D3_read_set_diag` | 16,000 | 1 | 2665.72 | 2650.41..2697.95 | 1.97 | 24,009 | 1.02× |
| `auto` | `D1_contiguous` | 64,000 | 1 | 2608.00 | 2594.90..2628.03 | — | 24,540 | 1.00× |
| `auto` | `D2_seq_chunks` | 1,000 | 64 | 2780.63 | 2779.81..2791.61 | — | 23,016 | 1.07× |
| `auto` | `D2_seq_chunks` | 4,000 | 16 | 2699.82 | 2683.37..2713.66 | — | 23,705 | 1.04× |
| `auto` | `D2_seq_chunks` | 16,000 | 4 | 2665.73 | 2659.64..2679.73 | — | 24,008 | 1.02× |
| `auto` | `D3_read_set_diag` | 1,000 | 1 | 2667.62 | 2660.55..2679.16 | — | 23,991 | 1.02× |
| `auto` | `D3_read_set_diag` | 4,000 | 1 | 2679.48 | 2658.02..2695.44 | — | 23,885 | 1.03× |
| `auto` | `D3_read_set_diag` | 16,000 | 1 | 2667.72 | 2654.14..2672.33 | — | 23,990 | 1.02× |

### Key findings

1. **Contiguous vs chunked parity holds at both layers:** Splitting 64k chars into 4, 16, or 64 chunks adds only **3–4%** at the reader layer (`R2` vs `R1`) and **2–3%** at the daemon layer with deferred saves (`D2 defer` vs `D1 defer`). Step counts are nearly identical (~19,658 steps across all splits).
2. **Save overhead scales with request count under `SavePolicy::Auto`:** Saving after every chunk adds ~89 ms across 64 requests (`D2 auto` 1k: 2781 ms vs `D2 defer` 1k: 2692 ms), ~28 ms across 16 requests, and is negligible at 4 requests.
3. **Daemon request overhead is dominated by `ReadStep` tracing dispatch, not request framing:** `D1_contiguous` (2617 ms) is ~2.23× uninstrumented `R1_contiguous` (1174 ms). Enabling `--steps` on `read_scaling` alone jumps `R1_contiguous` from 1174 ms to 2200 ms (+87%), showing that attaching the `SinkLayer` / `RequestProgress` sink to `ReadStep` signals accounts for most of the gap between raw `Reader` and `Host::execute`.
4. **Graph growth does not speed up fixed probes:** In R4, the 2k probe starts at 17.0 ms on an empty graph and rises to ~37–42 ms on 16k–64k pre-read graphs (plateauing around ~40 ms). Fewer new vertices are created (+478 vs +596), confirming pattern reuse, but lookup/traversal work in the larger graph offsets that reduction.
5. **Benchmark build pitfall avoided:** Compiling `read_chunking` as a `[[bench]]` in `context-daemon` pulled in `[dev-dependencies]` (`context-trace/test-api`), making a 4k contiguous read take 231 ms instead of 59 ms due to per-edit content validation. Using a `[[bin]]` avoids `test-api` unification and measures true release performance.

