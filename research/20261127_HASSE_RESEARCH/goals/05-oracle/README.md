# GOAL-05 — Exhaustive dD and abstraction oracle

## 1. Motivation

The author requests an easier, exact offline oracle for online dD, FCA and relation induction [T28, L1650–1672](../../../20261127_HASSE_CONVERSATION.md#L1650). Brute-force enumeration is suitable for small cases, but `exact` requires explicit closure and boundary semantics. The author is writing the oracle in Rust, and the conversation answers with a Rust brute-force oracle sketch [T29, L1706–1722](../../../20261127_HASSE_CONVERSATION.md#L1706); this goal corrects and ports it rather than copying it. Its audited defects are byte-vs-scalar shape (CLM-60), a single generic boundary value (CLM-25/64), closure semantics and the FCA support threshold (CLM-59), canonical signatures (CLM-61) and an unsupported timing guarantee (CLM-62). Supporting claims CLM-25/57–62/64; see THY-05/07/09.

## 2. Current state in the repo

- **Exists:** ngrams `parse_corpus` as 1D v3 oracle, with independent fixture lanes and canonical content output [ngrams](../../../../ngrams/README.md#L3-L5), and v3 structural validation [v3 validation](../../../../ngrams/README.md#L79-L86); `context_trace::positioned::diff` in test-api.
- **Partial:** fixture validation checks structure and compares expected graph to fresh oracle output [fixture lane](../../../../context-read/README.md#L112-L117), but does not support dD boxes/FCA or online prefix states. The current oracle tests exact 1D covers; there is no Rust dD exhaustive oracle.
- **New:** standalone test-only reference module with an independent exhaustive dD enumerator, checked grid indexing, per-input boundaries, exact occurrence maps, verified FCA closure, k-ary relations, labeled-DAG canonicalization and permutation tests.

## 3. Concrete changes

**Common:** oracle lives under test support/new oracle layer and is not imported by the production induction implementation. Inputs and expected values are hand-checked for tiny cases. Do not copy the conversation's code verbatim.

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
struct Grid { id: usize, shape: Vec<usize>, cells: Vec<Cell> }
struct BoundsError { origin: Vec<usize>, shape: Vec<usize>, grid_shape: Vec<usize> }
enum Side { Negative, Positive }
struct ContextFace { grid: usize, axis: usize, side: Side, value: FaceValue }
enum FaceValue { Slice(Vec<Cell>), Boundary { grid: usize, axis: usize, side: Side } }
enum Cell { Symbol(u32), Empty }
struct BoxKey { shape: Vec<usize>, cells: Vec<Cell> }
struct Occurrence { input: usize, origin: Vec<usize> }
struct OracleNode { key: NodeKey, occurrences: BTreeSet<Occurrence> }
enum NodeKey { Literal(BoxKey), Class(Extent), Template(FrameKey), Relation(RelationKey) }
struct RelationData { key: RelationKey, tuples: BTreeSet<Vec<NodeKey>> }
struct Edge { kind: EdgeKind, target: NodeKey, offset: Option<Vec<usize>>, ports: BTreeMap<usize,usize> }
enum EdgeKind { Spatial, Specializes, Realizes }
struct CanonicalGraph { nodes: BTreeSet<NodeKey>, edges: BTreeSet<Edge> }
struct NodeSignature { key: NodeKey, edges: BTreeSet<Edge> }
fn slice(grid: &Grid, origin: &[usize], shape: &[usize]) -> Result<BoxKey, BoundsError>;
fn enumerate_boxes(input: &OracleInput) -> BTreeMap<BoxKey, BTreeSet<Occurrence>>;
fn select_closed(boxes: &mut BTreeMap<BoxKey,BTreeSet<Occurrence>>, policy: ClosurePolicy);
fn maximal_cover(owner: &BoxKey, retained: &BTreeSet<BoxKey>) -> Vec<Edge>;
fn concepts(incidence: &Incidence) -> BTreeSet<FormalConcept>;
fn close(incidence: &Incidence, seed: &BTreeSet<NodeKey>) -> FormalConcept;
fn canonical_graph(nodes: &[OracleNode], edges: &[Edge]) -> CanonicalGraph;
fn canonical_signature(graph: &CanonicalGraph) -> BTreeSet<NodeSignature>;
```

1. Validate dimension, nonzero shape and checked cell-count product before allocating cells; index row-major with the product of trailing dimensions and reject out-of-bounds coordinates before slicing.
2. In any text adapter, use the scalar count, not UTF-8 bytes, for shape; byte mode is a separate explicit adapter.
3. Enumerate all axis-aligned nonempty boxes with source-grid ID and origin.
4. Compute signed face contexts; represent each external boundary with source grid, axis and side, while EMPTY remains an ordinary symbol.
5. Apply the declared closure/support predicate, preserving atoms and input roots explicitly.
6. Compute maximal covers by removing only occurrence boxes wholly contained in another retained proper occurrence; preserve partial overlaps.
7. Build FCA concepts via closure operators and verify `extent' = intent` and `intent' = extent` for every result; apply support filters only after closure and record the filter in fixture metadata.
8. Keep k-ary relation tuples as exact tuples; do not infer them from lossy pairwise projections.
9. Canonicalize by stable content/shape/edge labels and a topological memoized DAG signature; compare graph as a whole, not only a set of recursive trees, and validate isomorphism by node/edge sets.
10. For each stream prefix, compare online graph with offline graph over precisely the consumed input prefix.

**Invariants (common / DEC-04/C + DEC-05/A + DEC-10/A):** dimensions, shape and cell count agree; checked slicing prevents overflow; box enumeration is exhaustive and bounds-checked; each boundary signature is input/axis/side-specific; occurrence identity includes input/grid; selected nodes include atoms and roots; cover equality is tested independently of structure; each FCA result is closed and closure is independently recomputed; canonical signatures include node and edge kinds, offsets and ports; the exhaustive reference stays separate from production code.

**Algorithm (common / DEC-04/C + DEC-05/A + DEC-10/A):** validate grid → enumerate → compute face contexts → select → cover → close concepts → add exact relations → canonicalize → compare every prefix.

## 4. Acceptance tests

- **GOAL-05/AT-1 — common:** `abcabca` has exact selected set `abca` plus atoms/root; root cover is `abca@0,abca@3`; no `abc`. Lane: ngrams oracle plus new oracle layer.
- **GOAL-05/AT-2 — common:** `ababa` returns child cover `aba@0,aba@2`, retaining overlap at atom offset 2 and no direct edge to `a` if it is contained by `aba`. Lane: exhaustive small inputs.
- **GOAL-05/AT-3 — DEC-10/A:** CITY incidence example yields concepts `{Berlin,Tokyo,Osaka}↔{travelled-to}` and `{Tokyo,Osaka}↔{travelled-to,Japan-visit}`; assert closure equations for both. Lane: new oracle layer.
- **GOAL-05/AT-4 — DEC-14/B:** relation `R={(Japan,Tokyo),(Germany,Berlin)}` rejects `(Japan,Berlin)`; with `R_even={000,011,101,110}` and `R_odd={001,010,100,111}`, assert the two ternary relations remain distinct though every pair projection is `{00,01,10,11}`. Lane: new oracle layer.
- **GOAL-05/AT-5 — DEC-05/A:** same symbol grid with `Empty` versus `Symbol(EMPTY_ID)` is distinct unless API explicitly normalizes them. Lane: exhaustive small inputs.
- **GOAL-05/AT-6 — DEC-05/A:** text adapter for `é` creates shape `[1]` and exactly one scalar atom; byte mode is a separate explicit adapter. Lane: unit test.
- **GOAL-05/AT-7 — DEC-05/A:** same 2×2 box at two separate grids' outer boundaries produces two distinct boundary signatures; neither is conflated with `Empty`. Lane: exhaustive small inputs.
- **GOAL-05/AT-8 — DEC-10/A:** generated concept pairs satisfy both closure equations; compare output against naive enumeration of all object subsets for ≤4 objects. Lane: exhaustive small inputs.
- **GOAL-05/AT-9 — common:** two isomorphic labeled DAGs with different internal IDs produce equal canonical signatures; swapping an offset or port map produces unequal signatures. Lane: unit test.
- **GOAL-05/AT-10 — DEC-04/C:** reject a box with origin `(3,3)`, shape `(2,2)` in a 4×4 grid with `BoundsError`, before slicing. Lane: unit test.

## 5. Dependencies

- **Dependencies:** GOAL-01; unblocks GOAL-04 and GOAL-06.
- **Open questions:** DEC-01, DEC-04, DEC-05, DEC-08, DEC-10, DEC-14.
