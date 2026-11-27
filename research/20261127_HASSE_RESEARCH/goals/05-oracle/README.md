# GOAL-05 — Exhaustive dD and abstraction oracle

## 1. Motivation

The author requests an easier, exact offline oracle for online dD, FCA and relation induction [T28, L1650–1672](../../../20261127_HASSE_CONVERSATION.md#L1650). Brute-force enumeration is suitable for small cases, but `exact` requires explicit closure and boundary semantics. Supporting claims CLM-25/57–62/64; see THY-05/07/09.

## 2. Current state in the repo

- **Exists:** ngrams `parse_corpus` as 1D v3 oracle, with independent fixture lanes and canonical content output [ngrams](../../../../ngrams/README.md#L3-L5); `context_trace::positioned::diff` in test-api.
- **Partial:** fixture validation checks structure and compares expected graph to fresh oracle output [fixture lane](../../../../context-read/README.md#L112-L117), but does not support dD boxes/FCA or online prefix states.
- **New:** independent exhaustive dD enumerator, exact occurrence maps, FCA closure, k-ary relations, labeled-DAG canonicalization and permutation tests.

## 3. Concrete changes

**Common:** oracle lives under test support/new oracle layer and is not imported by the production induction implementation. Inputs and expected values are hand-checked for tiny cases.

**DEC-04/C + DEC-05/A + DEC-10/A:**

```rust
struct OracleInput { grids: Vec<Grid>, roots: Vec<InputRoot> }
struct InputRoot { grid: usize, key: BoxKey }
struct SortId(u64);
struct RelationKey { ports: Vec<SortId> }
struct FrameKey { shape: Vec<usize>, anchors: Vec<NodeKey>, hole: Vec<usize> }
struct Extent(BTreeSet<NodeKey>);
struct Incidence { objects: BTreeSet<NodeKey>, attributes: BTreeSet<FrameKey>, pairs: BTreeSet<(NodeKey,FrameKey)> }
struct FormalConcept { extent: Extent, intent: BTreeSet<FrameKey> }
enum ClosurePolicy { Deferred, SignedFaces, UnitExtension }
struct Grid { shape: Vec<usize>, cells: Vec<Cell> }
enum Cell { Symbol(u32), Empty }
struct BoxKey { shape: Vec<usize>, cells: Vec<Cell> }
struct Occurrence { input: usize, origin: Vec<usize> }
struct OracleNode { key: NodeKey, occurrences: BTreeSet<Occurrence> }
enum NodeKey { Literal(BoxKey), Class(Extent), Template(FrameKey), Relation(RelationKey) }
struct RelationData { key: RelationKey, tuples: BTreeSet<Vec<NodeKey>> }
struct Edge { kind: EdgeKind, target: NodeKey, offset: Option<Vec<usize>>, ports: BTreeMap<usize,usize> }
enum EdgeKind { Spatial, Specializes, Realizes }
struct CanonicalGraph { nodes: BTreeSet<NodeKey>, edges: BTreeSet<Edge> }
fn enumerate_boxes(input: &OracleInput) -> BTreeMap<BoxKey, BTreeSet<Occurrence>>;
fn select_closed(boxes: &mut BTreeMap<BoxKey,BTreeSet<Occurrence>>, policy: ClosurePolicy);
fn maximal_cover(owner: &BoxKey, retained: &BTreeSet<BoxKey>) -> Vec<Edge>;
fn concepts(incidence: &Incidence) -> BTreeSet<FormalConcept>;
fn canonical_graph(nodes: &[OracleNode], edges: &[Edge]) -> CanonicalGraph;
```

1. Enumerate all axis-aligned nonempty boxes with source-grid ID and origin.
2. Apply the declared closure/support predicate, preserving atoms and input roots explicitly.
3. Compute maximal covers by removing only occurrence boxes wholly contained in another retained proper occurrence; preserve partial overlaps.
4. Build FCA concepts via closure operators and verify `extent' = intent` and `intent' = extent` for every result.
5. Keep k-ary relation tuples as exact tuples; do not infer them from lossy pairwise projections.
6. Canonicalize by stable content/shape/edge labels and a topological memoized DAG signature; compare graph as a whole, not only a set of recursive trees.
7. For each stream prefix, compare online graph with offline graph over precisely the consumed input prefix.

**Invariants (common / DEC-04/C + DEC-05/A + DEC-10/A):** box enumeration is exhaustive and bounds-checked; occurrence identity includes input/grid; selected nodes include atoms and roots; cover equality is tested independently of structure; each FCA result is closed; canonical signatures include node and edge kinds, offsets and ports.

**Algorithm (common / DEC-04/C + DEC-05/A + DEC-10/A):** enumerate → select → cover → close concepts → add exact relations → canonicalize → compare every prefix.

## 4. Acceptance tests

- **GOAL-05/AT-1 — common:** `abcabca` has exact selected set `abca` plus atoms/root; root cover is `abca@0,abca@3`; no `abc`. Lane: ngrams oracle plus new oracle layer.
- **GOAL-05/AT-2 — common:** `ababa` returns child cover `aba@0,aba@2`, retaining overlap at atom offset 2 and no direct edge to `a` if it is contained by `aba`. Lane: exhaustive small inputs.
- **GOAL-05/AT-3 — DEC-10/A:** CITY incidence example yields concepts `{Berlin,Tokyo,Osaka}↔{travelled-to}` and `{Tokyo,Osaka}↔{travelled-to,Japan-visit}`; assert closure equations for both. Lane: new oracle layer.
- **GOAL-05/AT-4 — DEC-14/B:** relation `R={(Japan,Tokyo),(Germany,Berlin)}` rejects `(Japan,Berlin)`; with `R_even={000,011,101,110}` and `R_odd={001,010,100,111}`, assert the two ternary relations remain distinct though every pair projection is `{00,01,10,11}`. Lane: new oracle layer.
- **GOAL-05/AT-5 — DEC-05/A:** same symbol grid with `Empty` versus `Symbol(EMPTY_ID)` is distinct unless API explicitly normalizes them. Lane: exhaustive small inputs.

## 5. Dependencies

- **Dependencies:** GOAL-01; unblocks GOAL-04, GOAL-06 and GOAL-17.
- **Open questions:** DEC-04, DEC-05, DEC-08, DEC-10, DEC-14.
