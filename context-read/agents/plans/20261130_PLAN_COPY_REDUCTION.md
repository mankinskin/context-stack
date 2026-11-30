# Plan: Copy Reduction in the Read Path

**Date:** 2026-11-30 · **Status:** ✅ implemented (2026-11-30, §8): C0–C3, C5; C4 skipped (gate not met); follow-up C7 open ·
**Branch:** `feature/reader-scaling` (follow-up to
[20261130_PLAN_READER_SCALING](20261130_PLAN_READER_SCALING.md), replaces its
task S6)

## 1. Goal

Remove avoidable copies from the read path (reader → insert → search): share
data instead of copying it where this is easy, and stop rebuilding whole
vertex compositions for local edits. Search results, insertions and committed
graphs stay identical. Algorithms are not changed; only how states and queries
are stored and moved.

## 2. Findings

### 2.1 Method

All numbers come from `read_scaling` (context-read, feature `scaling`) on the
pinned corpus (reader scaling plan §5.1) at commit c658cdb, release build with
line tables:

```bash
CARGO_PROFILE_RELEASE_DEBUG=line-tables-only \
  cargo build --release -p context-read --features scaling --bin read_scaling
B=target/release/read_scaling
```

Three tools, from cheap to precise:

1. **Code search** for copy patterns on the per-step path (`to_vec`,
   `clone`, `collect`, `extend_from_slice`, `Vec → Arc` conversions). This
   finds the obvious sites (the per-probe queries) but not where the time
   goes.
2. **callgrind** (`valgrind --tool=callgrind`), inclusive cost and caller
   trees (`callgrind_annotate --tree=caller`) of
   `__memcpy_avx_unaligned_erms`, `realloc`, `RawVecInner::finish_grow` and
   `grow_one`. Each memcpy is attributed to the function that issued it, and
   growth is attributed to the element type of the growing `Vec`.
3. **DHAT copy mode** (`valgrind --tool=dhat --mode=copy`): total bytes and
   number of memcpy calls, per stack. Aggregated by the first context-stack
   frame with the script of task C0.

Type sizes come from `cargo rustc --release -p context-read --features scaling
--bin read_scaling -- -Zprint-type-sizes` (nightly; generic search types are
only monomorphized in the binary).

Workloads: `input 32000`, `input 128000` (one long input) and `graph 64000`
(32 reads of 2k chars into a growing graph, then a probe read).

### 2.2 Baseline (c658cdb)

| Workload | Wall time (median of 3) | callgrind Ir | memcpy share of Ir |
|---|---|---|---|
| `input 8000` | – | – | DHAT: 3,075.8 MB in 5.44 M calls |
| `input 32000` | 0.98 s | 8.40 G | 37.7 % |
| `input 128000` | 5.48 s | 46.79 G | 42.6 % |
| `graph 64000` | 1.87 s | 13.43 G | 38.9 % |

DHAT (C0, commit 93385a2): `input 32000` copies 14,331.7 MB in 24.14 M
calls; heap mode: 5.46 M blocks, 5,390 MB allocated in total. Baseline
dumps, corpus and profiles: `/workspaces/cs-baseline/` (not committed).

### 2.3 Where the copies are

DHAT, `input 8000`, bytes copied by site:

| Site | Bytes | Share |
|---|---|---|
| `BinaryHeap<QueueEntry>::pop` | 962 MB | 31.3 % |
| `BinaryHeap<QueueEntry>::sift_up` | 652 MB | 21.2 % |
| `SearchQueue::push` | 357 MB | 11.6 % |
| `SearchIterator::pop_and_process_one` | 249 MB | 8.1 % |
| `Vec<SearchNode>` collect (`NodeResult::QueueMore`) | 210 MB | 6.8 % |
| `NodeConsumer::consume` | 152 MB | 5.0 % |
| `Vec<CompareState>` collect | 101 MB | 3.3 % |
| `QueryRoot::new` | 36 MB | 1.2 % |
| `join` / `add_occurrences` | 35 MB / 35 MB | 1.1 % / 1.1 % |

callgrind, inclusive share of Ir:

| Function | 32k | 128k | graph 64k |
|---|---|---|---|
| heap `pop` + `sift_up` + `SearchQueue::push` | ≈ 30 % | 32.6 % | 43.8 % |
| `QueryRoot::new` | 4.9 % | 11.4 % | 3.0 % |
| `AncestorPolicy::next_batch` | 8.8 % | 8.0 % | 12.3 % |
| `join` (incl. `add_occurrences`) | 24.6 % | 22.5 % | 5.5 % |
| `add_occurrences` | 18.3 % | 16.9 % | 3.5 % |
| `finish_grow` (`Vec` growth) | 9.8 % | 9.9 % | 10.4 % |

Four causes:

**F1 — Search nodes are moved by value through the heap.**
`QueueEntry` is 648 bytes, `SearchNode` 608 bytes (the enum is sized by
`CompareState`, 608 bytes; `ParentCompareState` needs only 312). Every heap
`push` and `pop` moves O(log q) entries with memcpy
(`context-search/src/match/mod.rs`: `QueueEntry`, `SearchQueue::push`,
`SearchQueue::pop`). Nodes are moved again by `NodeConsumer::new`/`consume`
and by `NodeResult::QueueMore(Vec<SearchNode>)` before they are pushed
(`match/iterator.rs` `pop_and_process_one`). The heap grows from empty for
every search (`RawVec<QueueEntry>::grow_one`, 50k growths at 32k, 3 %).
This is the largest copy term at every size and grows with the graph.

**F2 — Every probe copies the rest of the input (former S6).**
`expand` builds `[postfix] ++ rest` per postfix (`context-read/src/expand.rs`),
`forward` calls `rest.to_vec()` (`context-read/src/forward.rs`),
`QueryRoot::new` copies the `Vec` into an `Arc<[Token]>` and sums all widths
(`context-search/src/path/root.rs`). O(|rest|) per probe while the search reads
only O(match length) query tokens. Grows with the input: 4.9 % → 11.4 % of Ir
from 32k to 128k.

**F3 — Raising a parent state clones and then reallocates its path.**
`AncestorPolicy::next_batch` (`context-search/src/policy.rs`) clones the
whole `ParentState` per parent (its `StartPath` steps `Vec` with exact
capacity), then `path_raise` → `RolePath::raise`
(`context-search/src/path/role_path.rs`) pushes one step, which reallocates
and copies (`RawVec<OccurrenceLocation>::grow_one`, 1.1 M calls, 4.7 % at
32k). If the span reaches the border, `raise` clears the steps right after
they were cloned. `ParentCompareState` additionally clones the query cursor
(`Checkpointed<QueryCursor>`, 208 bytes, two `Arc` increments) per parent
(`NodeConsumer::consume`).

**F4 — Insertion rebuilds the whole composition of a split vertex.**
`GraphEdit::add_occurrences` (`context-insert/src/edit/operations.rs`)
collects the composition (`composite()`), clones it, appends the new
occurrences, sorts everything in `maximal` (4.9 % at 128k), re-validates it
in `Composition::new` (3.8 %) and diffs it in `recompose`. `join`
(`context-insert/src/join/mod.rs`) also collects the full occurrence list of
every split vertex and scans it linearly per interval (`inside_child`,
`pieces`). In a read, the split vertex is often the growing root, so this is
O(k) per insertion and O(n²) per input, the same pattern that S1/S2 removed
from `extend`. Not a sharing problem, but the same fix family (local edits
instead of rebuilds) and the largest input-dependent term at 128k.

Not a copy problem, noted for later (§7): `Navigate::parent_occurrences`
(`context-trace/src/positioned/store/navigate.rs`) collects and sorts all
parent occurrences on every call (4.75 % self in `graph 64000`), a
graph-size-dependent cost.

## 3. Principles

- Search order, results, insertions and committed graphs stay identical
  (identical `--dump` files). Queue keys and tie order are not changed.
- Share immutable data (`Arc`, borrowed slices); allocate a new value only
  when it differs.
- Vertex-local edits stay vertex-local and checked (graph mutation rules);
  debug/test-api builds keep a full-rebuild cross-check, as in S2.
- Every task is measured on its own against the previous commit (§5.2).

## 4. Tasks

### C0 — Measurement tooling and baseline

**Files:** `context-read/agents/scripts/dhat_copies.py` (new),
this plan §2.2.

- Add the DHAT aggregation script: loads a `dhat --mode=copy` JSON file and
  prints total bytes, call count and the top N sites by the first
  `/workspaces/context-stack/` frame outside `src/bin/`.
- Record the baseline dumps for `input 32000` and `input 128000`
  (`--dump`), callgrind totals and DHAT totals (table §2.2).

### C1 — Small heap entries (F1)

**Files:** `context-search/src/match/mod.rs`, `match/iterator.rs`.

- Store nodes out of line: `QueueEntry { key, node: Box<SearchNode> }`
  (≈ 40 bytes), so `sift_up`/`pop` move only the key and a pointer.
  Alternative if allocations show up in DHAT heap mode: a slab
  (`Vec<Option<SearchNode>>` + free list) with heap entries `(key, slot)`.
- `NodeConsumer::consume` pushes into the queue directly (or returns an
  iterator) instead of collecting `NodeResult::QueueMore(Vec<SearchNode>)`.
- Reuse the queue's capacity across `SearchState`s where the iterator is
  rebuilt, or reserve the size of the first parent batch.
- Pop order is unchanged: the key and the tie order are the same.
- Review (2026-11-30): the test-api uniqueness probe
  (`SearchIterator::probe_equal_width`) consumes nodes into its own LIFO
  stack, keeps only child candidates and must not advance the queue's
  `pushed` counter. Keep a result/sink that lets the probe keep that
  behaviour; only the main loop pushes directly, in the existing
  enumeration order. Add a differential test: the sequence of popped keys
  and the probe counters (`search::stats`) are equal before and after.

**Expected:** most of the ≈ 85 % of copied bytes in §2.3 disappears; heap
share of Ir (30–44 %) drops to the cost of comparisons.

### C2 — Shared query segment (F2, former S6)

**Files:** `context-search/src/path/root.rs`, `search/searchable.rs`,
`context-insert/src/insert/mod.rs` (only if a bound changes),
`context-read/src/read.rs`, `expand.rs`, `forward.rs`.

- `QueryRoot` holds a shared segment instead of an owned pattern:
  `tokens: Arc<[Token]>`, `start: usize`, `head: Option<Token>` (the probe's
  postfix in `expand`) and the width from shared prefix sums
  (`Arc<[usize]>`, computed once per segment). Indexing (review fix):
  `get(i) = head` for `i == 0` with a head, else
  `tokens[start + i − head.is_some() as usize]`; width
  `= head width + prefix[len] − prefix[start]`; `entry_position` starts at
  0 and advances by the width of the current logical token, as today.
- `QueryRoot::pattern() -> &[Token]` cannot be served by head + shared
  suffix. Its only users are `QueryPath::pattern` and one search test, so
  replace it by logical accessors (`len`, `get`, `tokens()` iterator).
- `PartialEq`/`Eq`/`Hash` of `QueryRoot` are implemented over the logical
  tokens and `entry`/`entry_position`, never over backing data (`start`,
  unused prefix), so equal logical queries stay equal (`Response` is
  compared in tests).
- A new `Searchable` impl for a `QuerySegment` value; `Vec<Token>` and
  `&[Token]` keep working (one copy, as today) for all other callers.
- The reader converts each `Segment::known` run into a `QuerySegment` once;
  `expand` passes `segment.at(cursor).with_head(postfix)`, `forward` passes
  `segment.at(cursor)`.
- Responses keep sharing the query (`Arc`), so search-state reuse for
  insertion and adjacent searches is unaffected.
- Tests: nonzero start, unequal token widths, head → suffix advance, query
  exhaustion, checkpoint continuation (`&Response` as `Searchable`), equal
  responses and hashes for head/sliced/`Vec` forms of the same query.

**Expected:** `QueryRoot::new` (11.4 % at 128k, growing with n) → O(1) per
probe.

### C3 — Raise without clone-and-grow (F3)

**Files:** `context-search/src/policy.rs`, `trace/state/parent.rs`,
`path/role_path.rs`.

- `ParentState::raised(&self, parent, offset) -> Self` and
  `RolePath::raised(&self, …) -> Self` build the raised state directly: an
  empty steps `Vec` if the span reaches the border, else
  `Vec::with_capacity(len + 1)` + `extend_from_slice` + `push`.
- `next_batch` uses it instead of `clone()` + `path_raise`.

**Expected:** no `grow_one` reallocations for `OccurrenceLocation`
(4.7 % at 32k); `next_batch` share falls.

### C4 — Shared cursor per parent batch (F3, measure-gated)

**Files:** `context-search/src/compare/parent.rs`, `match/mod.rs`.

- All parents of one batch carry the same query cursor. Store it once
  (`Arc<Checkpointed<QueryCursor<…>>>`) and take ownership only when a parent
  advances into a comparison (`Arc::unwrap_or_clone`).
- Do this only if, after C1 and C3, DHAT or callgrind still attribute ≥ 2 %
  to the cursor clones in `consume`.

### C5 — Local composition edits in insert (F4)

**Files:** `context-trace/src/positioned/model/composition.rs`,
`context-trace/src/positioned/store/write.rs` (+ committed/overlay impls, as
for `extend_composition`), `context-insert/src/edit/operations.rs`,
`edit/mod.rs`, `join/mod.rs`.

- Review fixes (2026-11-30): validate first, mutate second; and work with
  the **net** delta.
  1. `Composition::maximal_delta(&self, added) -> Result<Delta>` (pure, no
     mutation): the window of existing occurrences that the added ones
     touch (binary search), merged with `maximal` semantics in that window
     only (an added occurrence contained in an existing one is dropped; an
     exact tie keeps the existing one; existing ones contained in an added
     one are removed; additions removed by later additions cancel). Result:
     `removed = old − final`, `inserted = final − old`, and the splice range.
     Checks the final composition's rules locally (≥ 2 occurrences, no gap,
     no containment at the window borders) and returns the same
     `CompositionError`s as `Composition::new` would.
  2. `add_occurrences` runs its existing checks and the debug/test-api
     checks (`check_agrees`, `check_overlap_closure`) on the delta before
     any write; a rejected edit leaves composition, links and publication
     records unchanged.
  3. An infallible vertex-local raw write (like `extend_composition`)
     applies the splice in place; `relink` gets only `removed` and
     `inserted`.
  Cost: O(log k + window) to find and merge, plus one `Vec::splice` (moves
  the tail once, memmove, not a rebuild); not O(added · log k).
- `join` borrows only the window of occurrences that overlaps the split
  intervals (binary search with `Composition::covering`), and
  `inside_child`/`pieces` search in that window.
- Debug/test-api builds compare the in-place result with the old rebuild
  (`maximal(old ∪ added)`) and the old `diff` (links and `VertexEdit`
  records), as `extend` does since S2.

**Expected:** `add_occurrences` (16.9 % at 128k) and most of `join` (22.5 %)
fall to a window merge plus one tail move per insertion.

### C6 — Measure and record

- Run §5 for every task and record the results in §8.
- Update the reader scaling plan (§8.2 numbers) and the README of the
  harness if commands change.

## 5. Validation

### 5.1 Correctness (every task)

```bash
cargo test -p context-trace -p context-search -p context-insert -p context-read -p context-api   # incl. guard tests
cargo build --workspace --all-targets --exclude context-editor-kernel --exclude sandbox-app
$B /tmp/corpus.txt input 32000  --dump /tmp/after32k.json  && cmp /tmp/base32k.json  /tmp/after32k.json
$B /tmp/corpus.txt input 128000 --dump /tmp/after128k.json && cmp /tmp/base128k.json /tmp/after128k.json
```

- Identical dumps prove the same tokens and decompositions (the oracle
  fixtures are checked by the test suites).
- C1: the search tests that pin tie orders (`TieOrder` ascending/descending)
  and the exhaustive search tests must pass unchanged.
- C2: new unit tests for `QuerySegment` indexing (head, start, end of
  segment, empty rest → `EmptyPatterns`, `SingleIndex`) and a test that a
  segment query and the equal `Vec` query give equal responses.
- C3: unit test that `raised` equals `clone()` + `path_raise` for border and
  non-border spans.
- C5: unit tests for `maximal_delta` (contained neighbours removed, added
  contained in existing, exact ties, cancelled additions, whole-width
  addition → `TooFew`, gap rejection, first/last position), a property
  test against `maximal(old ∪ added)` + `diff`, and rejection tests that
  assert unchanged composition, links and publication.

### 5.2 Performance (every task, against the previous commit)

1. **Bytes copied** (deterministic): DHAT copy mode, `input 8000` and
   `input 32000`; total bytes, call count and the targeted sites.
   ```bash
   valgrind --tool=dhat --mode=copy --dhat-out-file=copy.json $B /tmp/corpus.txt input 8000
   python3 context-read/agents/scripts/dhat_copies.py copy.json 15
   ```
2. **Instructions** (deterministic, ±0.1 %): callgrind total Ir and the
   inclusive share of the targeted functions (§2.3 table) for
   `input 32000`, `input 128000`, `graph 64000`.
3. **Allocations** (C1, C3): DHAT heap mode (`--tool=dhat`), total blocks;
   C1 must not add more allocations than it removes reallocations, otherwise
   use the slab.
4. **Wall time**: median of 3 runs of `input 32000`, `input 128000`,
   `graph 64000` (probe and total), and one `input 1000000` run at the end
   (C6), on an otherwise idle machine. Wall time decides only when Ir and
   wall time disagree in sign.

**Targets** (after all tasks, `input 128000`): bytes copied ≤ 20 % of the
baseline, Ir ≤ 60 %, wall time ≤ 60 % (≤ 3.3 s); no workload slower.

## 6. Order and dependencies

```
C0 ──► C1 ──► C3 ──► C4 (gated)
  ├──► C2
  └──► C5
C1..C5 ──► C6
```

C1/C3/C4 touch the search queue and parent states, C2 touches the query root
and the reader, C5 touches insert and the composition model; the three lines
are independent and can be developed in parallel worktrees and merged in the
order C1, C3, C2, C5 (C2 and C1 both touch `context-search`, different
files).

## 7. Out of scope

- `Navigate::parent_occurrences` collects and sorts all parents per call
  (graph-size-dependent). A cached order needs a storage decision (widths of
  staged parents can change with `extend`); separate plan after C6.
- E4 (early ETA on long inputs): revisit with the new cost curve after C6.
- Legacy crates (frozen).

## 8. Results

Commits: C0 5feb99b, C1 9ca7800, C3 08eb3b7, C5 786a085, C2 7013b5b
(merged in 6783e87, c4b0f50). All dumps (`input 32000`, `input 128000`)
byte-identical after every task; all tests of trace, search, insert, read
and api pass; workspace build (without the winit crates) passes. The
code review of the merged diff found no issues.

### 8.1 Deterministic counters

| | Baseline | C1 | C1+C3 | C5 alone | All |
|---|---|---|---|---|---|
| DHAT copied, `input 32000` | 14,332 MB / 24.1 M | 5,702 MB / 10.8 M | 5,702 MB / 10.8 M | 13,938 MB / 26.4 M | 5,152 MB / 11.2 M |
| DHAT heap blocks, `input 32000` | 5.46 M | 4.95 M | 4.33 M | 5.45 M | 4.29 M |
| Ir `input 32000` | 8.40 G | 6.79 G | 6.52 G | 6.47 G | 4.00 G (48 %) |
| Ir `graph 64000` | 13.43 G | 9.84 G | 9.30 G | 13.12 G | 8.47 G (63 %) |
| Ir `input 128000` | 46.79 G | 37.66 G | 36.35 G | – | 19.87 G (42 %) |

(C5 alone: its 128k profile was interrupted; C2 was measured by its agent
on top of C5: 32k 5.89 G, `QueryRoot::new` copies gone.)

### 8.2 Wall time (idle machine, median of 3, same session)

| Workload | Baseline 5feb99b | All | Ratio |
|---|---|---|---|
| `input 32000` | 1.06 s | 0.66 s | 62 % |
| `input 128000` | 5.96 s | 3.55 s | 60 % |
| `graph 64000` | 2.09 s | 1.47 s | 70 % |
| `input 1000000` | 208 s (reader scaling §8.2) | 60.6 s | 29 % |

### 8.3 Against the targets (§5.2, `input 128000`)

- Ir ≤ 60 %: **met** (42 %).
- Wall time ≤ 60 %: **met** (59.5 %). The absolute 3.3 s came from the
  earlier 5.48 s baseline; the baseline measures 5.96 s in this session.
- No workload slower: **met**.
- Bytes copied ≤ 20 %: **missed** (36 % at 32k). The rest is the 608-byte
  `SearchNode` moved by value: into its slab slot (`SearchQueue::push`,
  29 %), out of it and through `consume` (17 %), `SearchState::search`
  (13 %), the `CompareState` prefix vectors (10 %) and
  `ParentCompareState::advance_state` (10 %). See C7.
- C4: cursor clones are inlined stores, not memcpy (0.0 % of DHAT bytes),
  and have no own symbol in callgrind; the gate is not met, so C4 is
  skipped.
- The 1M read gains most (3.4×): C5 removes the O(k) rebuild of the
  growing root per insertion, an O(n²) term per input. This changes the
  cost curve that E4 (reader scaling plan) has to model.

### 8.4 Follow-up C7 — smaller search nodes (open)

`SearchNode` is sized by `CompareState` (608 bytes; `ParentCompareState`
312, of which the query cursor 208). Options: box the `ChildCandidate`
variant, share the query cursor per batch (`Arc`, C4's idea, for size
rather than clone cost), or split checkpoint/candidate cursors out of the
node. Measure with the same tools; the gate is the DHAT share of
`SearchQueue::push` + `consume` (46 % of copied bytes after this plan).
