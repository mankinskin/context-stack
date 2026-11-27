# GOAL-04 — dD literal induction

## 1. Motivation

The author intends axis-aligned rectangular inputs over discrete symbols, then 2D and 3D maximal repeats and corner/postfix search [T7, L252–288](../../../20261127_HASSE_CONVERSATION.md#L252), [T8, L309–311](../../../20261127_HASSE_CONVERSATION.md#L309), [T8, L323–349](../../../20261127_HASSE_CONVERSATION.md#L323). The user's detailed algorithm is a requirement, not proof of completeness. Supporting claims: CLM-17–26/64; see THY-04/05.

## 2. Current state in the repo

- **Exists:** only positioned 1D atom offsets and `Composition` [trace model](../../../../context-trace/src/positioned/model/composition.rs#L26); `ngrams` oracle enumerates strings and v3 covers [format](../../../../ngrams/README.md#L66-L75).
- **Partial:** crate layering, `GraphEdit`, staged reader and oracle testing provide a precedent, not a dD data model.
- **New:** dD grids, shape/coordinate vectors, face closure, Pareto frontier, orthant probes, dD occurrences and covers. Do not change current public `PositionedVertex` or active implementation.

## 3. Concrete changes

**Common:** a new extension crate/module (not trace's 1D store) owns dimensioned fragments; exact content comparison validates hashes; each parent-child occurrence has an offset vector and shape check.

**DEC-04/C (closure deferred) + DEC-05/A + DEC-06/A + DEC-07/C:**

```rust
struct Grid { id: GridId, shape: Vec<usize>, cells: Vec<Symbol> }
struct BoxShape(Vec<usize>);
struct Coord(Vec<usize>);
struct FragmentKey { shape: BoxShape, cells: Vec<Symbol> }
struct BoxOccurrence { grid: GridId, origin: Coord }
struct DdNode { id: NodeId, key: FragmentKey, occurrences: BTreeSet<BoxOccurrence>,
    composition: Vec<DdChildOccurrence> }
struct DdChildOccurrence { offset: Coord, child: NodeId }
struct MatchBox { origin: Coord, shape: BoxShape, content: FragmentKey }
struct Frontier(Vec<MatchBox>);
struct DdOracle { grids: Vec<Grid>, closure: ClosurePolicy, empty: EmptyPolicy }
enum ClosurePolicy { Deferred, SignedFaceDiversity, NoCommonUnitExtension }
enum EmptyPolicy { Symbol }
```

1. Enumerate every sub-box for small corpora; exact content key includes shape and symbols.
2. For each corner, derive matching boxes and keep all incomparable maximal shapes (Pareto frontier).
3. Probe positive-face orthants of each accepted match largest-first, but verify candidates against raw input grid, not only existing retained nodes.
4. Pull out a discovered maximal candidate only after occurrence identity, offsets and old covers are recomputed.
5. Build each cover as the complete set of inclusion-maximal retained proper occurrences; assert union covers every cell and overlaps are preserved.
6. After oracle semantics are chosen, port author staging/dissolution as a separate online algorithm and compare after each consumed cell.

**Invariants (common / DEC-07/C):** box dimensions are positive and equal to coordinate arity; every occurrence lies in a single source grid; child shape+offset fits parent; content comparison is exact; cover occurrences have no containment and cover every parent cell; partial overlaps remain.

**Algorithm (common / DEC-07/C):** the six steps above implement offline discovery first; the online sweep is accepted only when its per-prefix graph equals that oracle.

**Probe invariant (DEC-07/C):** every frontier candidate is maximal only relative to the compared input region; an incomparable box must remain present. Occurrence inheritance is one-way: an occurrence of M yields a translated occurrence of every contained S, but the oracle must still find occurrences of S outside M. A 2d antichain is not bounded by the number of faces.

**Error and determinism checks (common):** use checked products for grid size and checked addition for `offset + shape`; reject a dimension mismatch before touching cells. Canonicalize candidate lists by `(grid, origin, shape, content)` so a different probe order cannot change the final edge set.

**Candidate cache (DEC-07/C):** memoize exact verified probes by `(source grid, origin, shape)` and keep a separate hash→candidate bucket; a hash collision always triggers a cell-by-cell comparison.

## 4. Acceptance tests

- **GOAL-04/AT-1 — DEC-07/C:** Corpus grids (rows separated by `/`): `G0=aaaaa/aabcd/aaefg/aahij/aaklm`, `G1=aaaaa/aabcd` (width 5, height 2), and `G2=aa/aa/aa/aa/aa` (width 2, height 5). At `G0@(0,0)`, exactly the boxes `(5,2)` and `(2,5)` repeat elsewhere; their larger candidates do not. They are incomparable. Exact output frontier is `{(origin=(0,0),shape=(5,2)), (origin=(0,0),shape=(2,5))}`; neither may be dropped as smaller. Lane: exhaustive small inputs.
- **GOAL-04/AT-2 — DEC-07/C:** 5×5 grid rows `abcxx / defxx / ghabc / xxdef / xxgha`; the 3×3 tile `abc / def / gha` occurs exactly at `(0,0)` and `(2,2)`, overlapping at `(2,2)`. Assert both origins and exact overlaps; do not assert retention until DEC-04 is selected. Lane: new oracle layer.
- **GOAL-04/AT-3 — DEC-05/A:** grids `G1=[[EMPTY,a],[a,a]]` and `G2=[[a,EMPTY],[a,a]]`; `EMPTY` matches only `EMPTY`, so full 2×2 fragment key equality is false. Lane: new oracle layer.
- **GOAL-04/AT-4 — DEC-04/A:** two 2×4 grids `d a a b / d a a b` and `d a a c / d a a c`, testing the 2×2 `a` box at origin `(0,1)`. Assert candidate fails all-signed-face closure, and a boundary occurrence in two grids uses distinct `Boundary(grid_id,side)` values, not in-grid EMPTY. Lane: exhaustive small inputs.
- **GOAL-04/AT-5 — DEC-07/A:** `abcabca` embedded as a 1×7 grid; per-prefix online final graph after symbol 7 has `abca@0,abca@3`, and no `abc`; compare with GOAL-05/AT-1. Lane: new oracle layer.
- **GOAL-04/AT-6 — DEC-04/B + DEC-07/C:** corner join on the THY-04 tile corpus `G3=abcabc/defdef/ghighi`, `G4=ab/de`, `G5=bc/ef`, `G6=de/gh`, `G7=ef/hi`. A probe from the corner postfix `(1,1)` of `ab/de@G3(0,0)` finds `ef/hi@G3(1,1)` across the already-covered cell `(1,1)`; the pair covers exactly 7 cells of the 3×3 box, missing `(2,0)` and `(0,2)`. The exact cover of `abc/def/ghi` is `{ab/de@(0,0), bc/ef@(1,0), de/gh@(0,1), ef/hi@(1,1)}` (9 cells, `(1,1)` shared by all four), and the root cover of G3 is `{abc/def/ghi@(0,0), abc/def/ghi@(3,0)}`. Lane: exhaustive small inputs.

## 5. Dependencies

- **Dependencies:** GOAL-01, GOAL-05.
- **Open questions:** DEC-04, DEC-05, DEC-06, DEC-07, DEC-08.
