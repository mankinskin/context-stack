# Plan: reader scaling and a better read ETA

**Date:** 2026-11-30 · **Status:** ✅ implemented (2026-11-30, §8.2; follow-up E4 open; S6 moved to 20261130_PLAN_COPY_REDUCTION) ·
**Scope:** `context-insert` (root edits), `context-trace` (vertex-local
composition write), manifests of `context-search` and `context-read`
(release validation), `context-read` (scaling harness), `context-api`
(`ProgressTracker` ETA). No change to the reader loop, search
architecture or graph results.

Follows [20261128_PLAN_READ_PROGRESS](../../../context-api/agents/plans/20261128_PLAN_READ_PROGRESS.md),
whose manual checks showed that the ETA underestimates long inputs (40 kB:
~2m40s shown at 1m05s, 5m18s actually remaining).

## 1. Goal

1. A single long input is read in roughly linear time in its length, as far
   as the root edits are concerned. The search cost that depends on the
   graph is not changed here.
2. Release builds of the tools (`context-cli`, `context-http`, `context-mcp`)
   don't run the debug graph validation.
3. The read ETA is within ±25% of the actual remaining time once 20% of a
   long read is done, for single inputs and for batches of mixed sizes.
4. Every read produces the same graph as before (content-keyed comparison).

Non-goals:
- faster search;
- streaming or early commit;
- changing the reader algorithm (memory: the reader ports the legacy loop
  unchanged);
- new progress output formats.

## 2. Findings

All measurements are release builds of a throwaway probe (the basis of task
S0). The input is the repository's Markdown concatenated into one text, and
each read starts on an empty graph unless noted.

### 2.1 Where a reader step spends its time

Each step of `read_steps` ([read.rs](../../src/read.rs)) does three things:

1. It runs one or more `insert_next_match` probes: the root expansion over
   the postfix chain ([expand.rs](../../src/expand.rs)), else a forward match
   ([forward.rs](../../src/forward.rs)).
2. It commits the span to the root (`ReadStage::commit`,
   [root.rs](../../src/root.rs)).
3. It settles.

There are about 0.23 steps per character. The root is the input's own vertex
and usually grows in place through `GraphEdit::extend`, so its composition
length k grows linearly with the input position.

| Cost | Per step | Per input of n chars |
|---|---|---|
| `GraphEdit::recompose` (`context-insert/src/edit/mod.rs`) diffs old and new occurrences with `Vec::contains` in both directions | O(k²) | **O(n³)** |
| Debug validation in `GraphEdit::extend`/`add_occurrences`/`finish` (`check_agrees`, `check_overlap_closure`, `validate_touched` → `validate_vertex`) | ≥ O(k) | ≥ O(n²) |
| `GraphEdit::extend` (`context-insert/src/edit/operations.rs`): `composite()` copies the composition, then `old.clone()` + push + `maximal` (sort) + `Composition::new` (sort) | O(k log k) | O(n² log n) |
| `ReadStage::commit`: linear `find` for the root's last child | O(k) | O(n²) |
| Query copies (`rest.to_vec()`; `Searchable for &[Token]` copies too) | O(n) | O(n²), small constant |
| Search (climb parents of the first token, compare siblings) | depends on the graph | mild |

### 2.2 Validation runs in release tools

All the validation above is gated by
`cfg(any(debug_assertions, feature = "test-api"))`. `test-api` is turned on
through **normal** dependencies:

- `context-read/Cargo.toml` lines 43–45 (`context-trace`, `context-search`,
  `context-insert` with `test-api`);
- `context-search/Cargo.toml` line 34 (`context-trace` with `test-api`).

So every tool build validates the touched vertices on every reader step. It
also runs the search uniqueness probe (`SearchIterator::probe_equal_width`,
`context-search/src/match/iterator.rs`), which drains equal-width queue
candidates after every match. No non-test code in `context-read` or
`context-search` uses `test-api` items; they are used only in
`#[cfg(test)]` modules, tests and benches.

### 2.3 Measurements

Time for one input, by length:

| Input | Today | Validation off | Validation off + linear `recompose` diff (prototype) |
|---|---|---|---|
| 4k | 0.34 s | 0.17 s | — |
| 8k | 1.43 s | 0.97 s | 0.44 s |
| 16k | 8.7 s | 5.1 s | 1.0 s |
| 32k | 84 s | 48 s | 5.3 s |
| 64k | — | — | 33 s |

- **Today**: the doubling ratio rises from about 4 to 9.6 (≈ n³). The time per
  1k window grows from 0.26 s to 9.5 s.
- **Validation off + linear diff**: most 1k windows take 30–300 ms, with
  content spikes up to about 1.3 s.
- **Linear diff with validation still on**: 32k takes 39 s, because
  validation becomes the next superlinear cost.
- The prototype was a two-pointer merge over the sorted (offset, width,
  index) order. `cargo test -p context-read -p context-insert` passed with
  it, with validation on. It has been reverted.

Profiles (callgrind):
- 8k today: root commit 54% (of which validation about 30%), search/insert
  probes 44%.
- 16k with validation off: `recompose` alone 62%.

Graph size, measured with a fixed 2k input read into a pre-read graph:

| Graph | 0 | 1.3k vertices | 6.3k vertices | 25k vertices |
|---|---|---|---|---|
| 2k read | 0.25 s | 0.38 s | 0.43 s | 0.93 s |

128k read as 2k inputs takes 41 s in total, while a single 32k input takes
84 s. **Cost depends mostly on the input length, and only mildly on the
graph size.**

### 2.4 Why the ETA is too short

`ProgressTracker::eta` (`context-api/src/progress.rs`) divides the remaining
characters by the rate over the last `ETA_WINDOW` (10 s). Under a cubic cost
the rate keeps falling, so the estimate is always too low.

When cost restarts per input, which happens because each input gets a new
root, a share-of-characters estimate is also wrong for batches. A 30 kB input
behind ten 1 kB inputs costs far more than 3× their total.

Single 1k windows also swing by 5–10× with the content (for example
0.1 s → 0.9 s → 0.1 s), so even a correct average produces a jumpy display.

Extrapolating 32k from 16k:

| Model | Predicted 32k | Measured 32k |
|---|---|---|
| Constant rate (today) | 17 s | 84 s |
| Doubling exponent p = log₂(t(16k)/t(8k)) = 2.6 | 53 s | 84 s |
| Cubic fit a·x + b·x² + c·x³ (fitted on 4k, 8k, 16k) | 64 s | 84 s |

Neither model fixes the root cause. After S1–S3 the rate within an input is
roughly constant, and the current estimator becomes about right.

## 3. Decisions

- **D1.** Fix the cost first (S1–S3), then improve the estimator (E1–E2).
  The power-law model (E3) is conditional on the measurement in S4.
- **D2.** No behaviour change. Every task is checked against a
  content-keyed dump of the committed graph from the S0 baseline
  (`PositionedGraph::to_interchange`).
- **D3.** The debug validation stays in `debug_assertions` builds and in
  `test-api` builds of the crate's own tests and benches. Release builds of
  downstream crates don't validate. No opt-in runtime flag (YAGNI).
- **D4.** The in-place tail edit is a vertex-local raw write with strict,
  checked inputs (memory: only insert/read mutate the graph; helpers update
  single vertices). It is not a general composition-editing API.
- **D5.** ETA changes stay inside `ProgressTracker` and `Eta`, so the CLI bar
  and the MCP messages get them without renderer changes. The `Event` and
  `ProgressSnapshot` wire formats don't change.

## 4. Tasks

### S0 — Scaling harness and baseline

**Files:**
- New `context-read/src/bin/read_scaling.rs` (from the session probe), a
  `[[bin]]` with `required-features = ["scaling"]`.
- `context-read/Cargo.toml`: feature `scaling = ["context-trace/interchange"]`
  (`interchange` adds no validation).
- It is a binary, not an example: examples and benches build with the
  dev-dependencies, which enable `test-api` after S3 and would measure the
  validated path (plan review).
- Run it as
  `cargo run --release -p context-read --features scaling --bin read_scaling -- …`.

**CLI:**
`read_scaling <corpus> input <n> [--dump <file>] [--trace <file>]` and
`read_scaling <corpus> graph <n>`.

- `input`: one read of the first n chars. It prints one line per 1k chars
  (window ms, total s, steps) and a summary line (total, steps, expansions,
  forward chars, vertices).
- `graph`: pre-reads n chars as 2k inputs, then times a fixed 2k input taken
  from the end of the corpus.
- `--dump`: writes `graph.read().to_interchange()` as JSON.
- `--trace`: writes `elapsed_ms,chars` after every step, as input for E-tests.

**Pinned corpus**, generated, not checked in:

```sh
REV=74d78f4
git ls-tree -r --name-only $REV | grep '\.md$' | sort \
  | xargs -I{} git show $REV:{} > /tmp/corpus.txt
```

**Baseline:** run on the base commit and record the following in §7 of this
plan:
- totals for 4k, 8k, 16k, 32k;
- `graph` for 0, 8k, 32k, 128k;
- dumps of 8k, 16k and 32k in `/tmp/base-{8,16,32}k.json`.

### S1 — Linear diff in `recompose`

**File:** `context-insert/src/edit/mod.rs` `GraphEdit::recompose`.

- Both `old` (from `composite()`) and `composition.occurrences()` are sorted
  by `Composition`'s order (offset, width).
- Replace the two `Vec::contains` filters with one merge over that order.
  Within the merge, equal keys compare by full `Occurrence` equality, so the
  child index decides.
- Debug-assert that both inputs are sorted.
- Leave the `VertexEdit` bookkeeping as is: it touches only the added and
  removed occurrences.

**Test** (in `context-insert/src/tests/edit.rs`): the merge diff equals the
naive diff on generated sorted occurrence lists:
- equal lists;
- disjoint lists;
- a tail replaced;
- a middle insertion;
- the same (offset, width) with different children.

### S2 — O(tail) root growth

**Files:**
- `context-trace/src/positioned/store/write.rs`: raw `VertexWrite`, feature
  `edit`.
- Its implementors: committed store and overlay
  `context-read/src/stage/overlay/*`.
- `context-insert/src/edit/operations.rs` `GraphEdit::extend`.
- `context-read/src/root.rs` `ReadStage::commit`.

**Changes:**
1. Add the raw write
   `extend_composition(&mut self, occurrence) -> Vec<Occurrence>`. It drops
   the tail occurrences contained in `occurrence` and pushes it, and returns
   the dropped occurrences.
   - Precondition, checked: the vertex is composite, `occurrence.offset ≤
     width < occurrence.end()`.
   - The new end widens the vertex. Settle together with `set_width`
     whether it is one write or two; the width must stay consistent with the
     last occurrence end.
   - Reject `occurrence.offset == 0` before any mutation, with today's error
     (`Composition { owner, error: TooFew }`, which `Composition::new`
     returns for a single occurrence). Such an occurrence would contain every
     old occurrence. Test that the rejection leaves width, links and
     publication unchanged.
   - Correctness: the old composition is maximal and every old occurrence
     ends ≤ width < `occurrence.end()`. So `maximal(old + [occurrence])` keeps
     exactly the old occurrences starting before `occurrence.offset`, followed
     by `occurrence`. Write this as a comment and a debug assertion that
     compares with `Composition::new(maximal(..))`.
2. `GraphEdit::extend`:
   - Keep the existing checks: staged, parentless, bounds, `check_child`.
   - In debug and `test-api` builds, keep `check_agrees` and
     `check_overlap_closure`; they may still build the full union.
   - In release, call the raw write without `composite()`, which copies all
     occurrences. Then unlink the dropped occurrences and
     link the new one. Record the `VertexEdit` like `recompose` does, without
     copying the old composition.
   - Factor the shared bookkeeping out of `recompose` instead of duplicating
     it.
3. `ReadStage::commit`: the child ending at the root's end is the last
   occurrence of the maximal composition (G2; ends increase strictly). Use
   the existing O(1) `postfix()` (`model/composition.rs`, overlay
   `lifted.rs`) instead of the linear `find`.

**Tests:**
- `extend` gives the same composition, links and `Publication` as before for:
  - a pure append;
  - a tail replaced by one wider occurrence;
  - several tail occurrences replaced;
  - an overlap (offset < width).
- Rejected inputs give the same errors as before.

### S3 — No validation in release builds of downstream crates

**Manifests:**
- `context-read/Cargo.toml`:
  - Drop `test-api` from the normal dependencies (lines 43–45) and add it
    to the `[dev-dependencies]` entries for `context-trace`,
    `context-search` and `context-insert`. Merge with the existing
    `context-trace` dev entry, keeping `serde`.
  - Make the crate's own feature
    `test-api = ["context-trace/test-api", "context-search/test-api", "context-insert/test-api"]`,
    so that `oracle_speedup` (`required-features = ["test-api"]`) still
    builds.
- `context-search/Cargo.toml` line 34: likewise. Move `test-api` to a dev
  entry and set `test-api = ["context-trace/test-api"]`.
- Fix any non-test code path that turns out to need a `test-api` item;
  §2.2 found none.

**Guard:** extend `crates_depend_only_on_lower_layers`
(`context-trace/src/positioned/tests/guard.rs`), or add a sibling test using
the same `cargo metadata` output. Fail if a normal dependency (`kind` null) on
a stack crate lists `test-api` in `features`. Check only the modern stack and
the tools: the frozen `*-legacy` crates enable `test-api` normally and stay
untouched.

**Command check:**
`cargo tree -p context-api -e features,normal | grep test-api` prints nothing.

### S4 — Measure and decide

After S1–S3:
1. Rerun S0 for input 4k…64k and graph 0…128k.
2. Dump 8k, 16k and 32k, and `cmp` them with the baseline dumps.
3. Profile 32k with callgrind, as in §2.3.

**Targets:**
- 32k ≤ 8 s;
- t(32k)/t(16k) ≤ 3;
- 64k ≤ 40 s;
- dumps identical;
- the existing `staging*` benches not slower than noise.

**Follow-ups:**
- If a superlinear term remains above 15% inclusive, add a follow-up task
  here instead of widening this plan's scope. The query copies (§2.1) are
  the known candidate: avoiding them changes the `Searchable` start path.
- Record whether E3 is needed: compute the ETA error of the current
  estimator on a `--trace` of 64k by replaying it (E-tests below).

### S5 — Shared query pattern (added after S4's profile)

**File:** `context-search/src/path/root.rs`.

After S1–S3, the 32k profile showed 94% of the time in the expansion search
probes, 37% of it in creating parent candidates. Every search state holds a
query path, and `QueryRoot` owned its pattern as a `Vec`. The reader's
queries are the rest of its input, so every cloned state copied up to the
whole remaining input.

**Change:** the pattern is `Arc<[Token]>`, so cloning a state is O(1). The
summed width is cached at construction instead of summed on every
`root_width` call. This is a representation change only: the search
architecture is unchanged.

### S6 — Follow-up: query construction per probe (moved)

**Moved** to [20261130_PLAN_COPY_REDUCTION](20261130_PLAN_COPY_REDUCTION.md)
(task C2). Its profiling (§2) shows that search-node moves through the queue
copy more than the queries do.

The 128k profile after S5: memcpy 42% inclusive, `QueryRoot::new` 11%
(the `Vec` → `Arc` copy), plus `RawVec::finish_grow`/`realloc` about 9%.

Each probe still builds its query in O(rest):
- `rest.to_vec()` in `forward`;
- `[postfix] ++ rest` in `expand`;
- the `Arc` conversion and the width sum in `QueryRoot::new`.

A fix needs a shared query segment in the search API, for example a
`Searchable` over `(Arc<[Token]>, start, head: Option<Token>)` with width
prefix sums, built once per known run by the reader.

Before designing it, profile which memcpy callers dominate at 128k and 1M.
The cost of these copies falls as the rest shrinks, while the per-100k time
grows (4 s → 41 s at 1M), so graph-dependent search work may be the larger
term.

### E1 — Per-input cost planning

**File:** `context-api/src/progress.rs` `ProgressTracker`.

**What it tracks:**
- The start time and the start position (chars) of the current input. It
  already sees input changes through `update`/`update_offset` and has the
  plan (`ReadPlan`/`PlannedInput`) where one exists.
- The rate within the input: the existing window, but only over samples of
  the current input.

**Remaining time:**
- Current input: its remaining chars divided by its rate.
- Later planned inputs: size_j × (the cost per char at the start of an
  input). Use the mean rate over the first chars of completed inputs, and
  fall back to the current input's rate.
- Without a plan (events only), keep today's behaviour.

### E2 — Stable display

**File:** `context-api/src/progress.rs`.

- **Rounding**: < 1 min to 5 s steps; < 10 min to 15 s; < 1 h to 1 min;
  else 5 min.
- **Anchoring**: the shown estimate is an anchor `(time, remaining)` that
  counts down with elapsed time. A new estimate replaces the anchor when it
  differs from the counted-down value by more than 15%, or when the anchor is
  at least 5 s old.
- Keep this anchor state where the tracker is mutable. If the CLI and MCP
  callers allow it, change `snapshot` to `&mut self`; otherwise re-anchor in
  `update`.
- MCP progress is unaffected: it filters on characters, not on the ETA.
- `Estimating`/`Stalled` rules unchanged.

### E3 — Power-law estimate (needed: S4 replay error 37% > 25%)

**File:** `context-api/src/progress.rs`.

- Keep log-spaced checkpoints (time at chars = 2^(i/2)) per input.
- Estimate the cost exponent as p = log₂(t(x)/t(x/2)), smoothed and clamped
  to [1, 3.5].
- Current input remaining = t(x)·((n/x)^p − 1).
- Later inputs: c·n_jᵖ, with c from completed inputs.
- **As implemented:**
  - The fit uses the √2-spaced checkpoints within ×4 below the latest one
    (at least three, from 2 000 chars).
  - It is only used once at least 20% of the current input is read
    (extrapolation ≤ ×5); before that, the rate is used. An early fit
    extrapolated ×50 gave 840 s against ~100 s on spiky costs.
  - Later inputs keep the linear start cost from E1. A superlinear later
    input is underestimated.

### E4 — Follow-up: early phase of long single inputs (open)

**Note (2026-11-30):** the copy reduction plan changed the cost curve (1M:
208 s → 60.6 s; its §8). Re-record `read_trace_1m.csv` before working on
E4; the numbers below are from before.

On the 1M read the cost exponent grows from about 1.45 (at 20%) to 1.9 (at
90%). No fit to the first 20% predicts that rise. Offline variants on the
recorded trace:
- spans ×1.5, ×2, ×4;
- a marginal-rate exponent.

All of them stay 30–50% low at 20–40%, or swing by ±70%.

Revisit after S6 changes the cost curve. Options:
- a calibrated prior exponent;
- an ETA range;
- saying "at least …" before 40%.

## 5. Validation

| What | How | Pass |
|---|---|---|
| Graph results unchanged | S0 dumps 8k/16k/32k at base vs. after each of S1, S2, S3: `cmp` | identical |
| Algorithm correctness | `cargo test -p context-trace -p context-search -p context-insert -p context-read -p context-api` (fixtures, exhaustive search, reader steps, oracle acceptance); validation active in these debug builds | all pass |
| Tools | `cargo test -p context-cli -p context-http -p context-mcp` | all pass |
| Workspace | `cargo build --workspace --all-targets --exclude context-editor-kernel --exclude sandbox-app`; clippy on changed lines | ok, no new warnings |
| Legacy crates untouched | `git diff --stat` shows no `*-legacy` changes | — |
| New unit tests | S1 merge diff vs. naive diff; S2 tail extend vs. union path (compositions, links, publications, errors) | pass; fail if the old naive code is swapped back or the cut is off by one |
| Release validation off | S3 guard test; `cargo tree -p context-api -e features,normal \| grep test-api` empty | pass / empty |
| Scaling | S4 targets on the pinned corpus | §S4 targets |
| ETA, synthetic | Unit tests with injected `Instant`s: linear cost on one input; a plan of 10 × 1k + 1 × 30k; skipped inputs, missing boundary events, `reconcile` and batch offsets; content spikes (alternating 0.1/0.9 s windows); a re-anchor after a change of more than 15% | E1/E2: relative error ≤ 25% from 20% progress for linear costs. A rate-based estimate can't meet this for superlinear costs: for t = c·x² it predicts a third of the remaining time at 20%. Under spikes, the anchor changes at most once per 5 s. With E3, the error target also holds for t = c·x² and c·x³. |
| ETA, real trace | Replay a downsampled `--trace` of the 32k read (~200 rows, checked in as `context-api/tests/data/read_trace_32k.csv`) through `ProgressTracker` in a test | median relative error ≤ 25% after 20% progress |
| End to end | `context-cli` 40 kB local read from the progress plan §6.2 (was 383 s); note the ETA at 25%, 50% and 75% against the actual remaining time | read ≤ 30 s; ETA within ±25% |

## 6. Order and dependencies

```
S0 ─┬─ S1 ─ S2 ─┐
    ├─ S3 ──────┼─ S4 ─ (E3?)
    └─ E1 ─ E2 ─┘
```

- S1 and S2 touch the same edit path, so they go in sequence.
- S3 only touches manifests and the guard.
- E1 and E2 touch only `context-api/src/progress.rs` and can start right after
  S0. They are tested with synthetic and recorded traces, which don't depend
  on the speed-ups.
- As run:
  - S0 by hand.
  - S1 → S2 and S3 → E1 → E2 by two agents in separate worktrees.
  - Merge, S4, then S5 and E3 by hand.
  - S6 and E4 are open.

## 7. Risks

- **Hidden dependence on `test-api` at runtime.** Downstream code may
  silently rely on the uniqueness probe or stats. Mitigation: the full test
  run after S3, and the S0 dumps.
- **The raw tail write breaks a store invariant.** Width or parent links
  could go out of sync with the composition. Mitigation: the debug comparison
  with the union path in S2, `validate_touched`, and all reader tests running
  in debug.
- **Speed-ups shift time into search.** The ETA then sees graph-dependent
  costs. These are mild (§2.3) and covered by the windowed rate.
- **Disk space** during parallel builds (filled up during the progress
  plan). Mitigation: at most two concurrent worktree builds, and delete
  `target/*/incremental` when free space drops below 10 GB.
- **Plan review** (rubber duck, 2026-11-30): its findings are folded in —
  rejecting offset 0 in S2, the harness as a binary, the guard limited to
  the modern stack, a linear-only accuracy target for E1/E2, and explicit
  anchor state for E2.

## 8. Baseline and outcome

### 8.1 Baseline (S0, 2026-11-30, base 86d5cba)

**Setup:** corpus from §S0 (`REV=74d78f4`, 2 165 296 bytes), release build of
the `read_scaling` binary. Normal dependencies still enable `test-api`, so
validation is on, as in the tools today.

**Single input, by length:**

| Input | Total | Steps | Expansions | Vertices |
|---|---|---|---|---|
| 4k | 1.67 s | 1 703 | 986 | 1 088 |
| 8k | 5.78 s | 2 746 | 1 891 | 1 962 |
| 16k | 29.5 s | 5 178 | 4 019 | 3 886 |
| 32k | 77.2 s | 7 078 | 5 794 | 5 449 |

**Fixed 2k input, by graph size:**

| Graph (chars pre-read as 2k inputs) | 0 | 8k | 32k | 128k |
|---|---|---|---|---|
| Vertices | 0 | 1 966 | 5 494 | 18 822 |
| 2k read | 0.16 s | 0.45 s | 0.57 s | 1.21 s |

**Reference files** (outside the repository, for the `cmp` checks):
- graph dumps `/tmp/rs/base-{8,16,32}k.json`;
- trace `/tmp/rs/base-32k.csv`;
- baseline binary `/tmp/rs/read_scaling_base`.

The numbers differ from §2.3 because the corpus order differs (sorted paths
here).

### 8.2 Outcome (2026-11-30)

**Commits on `feature/reader-scaling`:**
- 86d5cba plan;
- 6b2bbc7 S0;
- fa1eb5f S1;
- 85577a6 S2;
- 1b3ab9b S3;
- 91b1cee E1+E2;
- e1e01ae, 24691f3 merges;
- cd69133 S5;
- ebb4a03 E3.

**Graph results unchanged:** the dumps of 8k, 16k and 32k are byte-identical
to the baseline after S1, S2, S3 (each on its branch), after the merge and
after S5.

**Tests:** these all pass in debug, with validation on:

```
cargo test -p context-trace -p context-search -p context-insert -p context-read \
  -p context-api -p context-cli -p context-http -p context-mcp
```

Clippy reports nothing on changed lines. `cargo tree -p context-api -e
features,normal | grep test-api` (and the same for `context-cli`) prints
nothing. The guard test `no_normal_dependency_enables_test_api` fails
against the old `context-search` manifest.

**Single input (release `read_scaling`, same corpus):**

| Input | Baseline | After S1–S3 | After S5 |
|---|---|---|---|
| 4k | 1.67 s | 0.13 s | 0.11 s |
| 8k | 5.78 s | 0.45 s | 0.20 s |
| 16k | 29.5 s | 2.11 s | 0.61 s |
| 32k | 77.2 s | 8.01 s | **0.94 s** |
| 64k | — | 22.2 s | **1.95 s** |
| 256k | — | — | 15.1 s |
| 1M | — | — | 208 s |

**Fixed 2k read by graph size:**

| Graph | 0 | 128k chars (18 822 vertices) |
|---|---|---|
| Baseline | 0.16 s | 1.21 s |
| After S5 | 0.03 s | 0.33 s |

**S4 targets** (32k ≤ 8 s, t(32k)/t(16k) ≤ 3, 64k ≤ 40 s, identical dumps)
are met after S5. After S1–S3 alone, 32k was borderline (8.0 s) and the
ratio was 3.8.

**Remaining scaling:** from 64k to 1M the time per char still grows (100k
windows: 4 s at the start, 41 s at the end; exponent ≈ 1.9). See S6.

**ETA:**
- The synthetic linear, batch, spike and re-anchor tests and the quadratic
  and cubic single-input tests (E3) pass.
- Replaying a recorded 1M read (`context-api/tests/data/read_trace_1m.csv`;
  it replaces the stale 32k trace) gives a median relative error after 20%
  of 0.330 for the old window rate, 0.371 with E1/E2 alone, and **0.245
  with E3**, asserted ≤ 0.25.

**End to end (release `context-cli --local create`):**
- 40 kB: **1.2 s** (progress plan: 383 s).
- 1 MB: 235.6 s including saving.

ETA on the 1 MB read:

| Progress | Elapsed | Shown ETA | Actual remaining | Error |
|---|---|---|---|---|
| 25% | 16 s | ~1m 45s | ~214 s | −51% |
| 50% | 57 s | ~2m 15s | ~173 s | −22% |
| 75% | 122 s | ~1m 30s | ~108 s | −17% |

The early underestimate is E4.

**Deviations:**
- S5 was added after S4's profile.
- E3 was needed and uses the 20% extrapolation limit.
- The harness is a `[[bin]]`, not an example (plan review).
- The agents wrote their dumps to `target/rs/` instead of `/tmp/rs/`.
