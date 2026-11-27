# GOAL-17 — Correct and port the Rust oracle sketch

## 1. Motivation

The author supplied a Rust brute-force oracle sketch [T29, L1706–1722](../../../20261127_HASSE_CONVERSATION.md#L1706). Audit issues include byte-vs-scalar shape, boundary identity, closure semantics, FCA threshold and canonical signatures (CLM-57–62); see THY-09.

## 2. Current state in the repo

- **Exists:** `ngrams::graph::parse_corpus` and v3 structural validation, neither dD nor FCA [ngrams entry point](../../../../ngrams/README.md#L3-L5), [v3 validation](../../../../ngrams/README.md#L79-L86).
- **Partial:** current oracle tests exact 1D covers; no Rust dD exhaustive oracle.
- **New:** standalone test-only reference module with checked grid indexing, per-input boundaries and verified formal concepts.

## 3. Concrete changes

**Common:** do not copy the conversational code verbatim. Keep test oracle independent of online graph implementation.

**DEC-04/C + DEC-05/A + DEC-10/A:**

```rust
struct Grid { id: usize, shape: Vec<usize>, cells: Vec<Cell> }
struct FrameKey { shape: Vec<usize>, anchors: Vec<NodeKey>, hole: Vec<usize> }
struct SortId(u64);
struct RelationKey { ports: Vec<SortId> }
struct RelationData { key: RelationKey, tuples: BTreeSet<Vec<NodeKey>> }
enum NodeKey { Literal(BoxKey), Class(BTreeSet<BoxKey>), Template(FrameKey), Relation(RelationKey) }
struct NodeSignature { key: NodeKey, edges: BTreeSet<SignatureEdge> }
struct CanonicalGraph { nodes: BTreeMap<NodeKey,BTreeSet<SignatureEdge>> }
struct BoundsError { origin: Vec<usize>, shape: Vec<usize>, grid_shape: Vec<usize> }
enum Side { Negative, Positive }
enum EdgeKind { Spatial, Specializes, Realizes }
enum Cell { Atom(u32), Empty }
struct BoxKey { shape: Vec<usize>, cells: Vec<Cell> }
struct Occurrence { grid: usize, origin: Vec<usize> }
struct ContextFace { grid: usize, axis: usize, side: Side, value: FaceValue }
enum FaceValue { Slice(Vec<Cell>), Boundary { grid: usize, axis: usize, side: Side } }
struct Incidence { objects: BTreeSet<BoxKey>, attributes: BTreeSet<FrameKey>, pairs: BTreeSet<(BoxKey,FrameKey)> }
struct FormalConcept { extent: BTreeSet<BoxKey>, intent: BTreeSet<FrameKey> }
struct SignatureEdge { kind: EdgeKind, target: NodeKey, offset: Option<Vec<usize>>, ports: Vec<(usize,usize)> }
fn slice(grid: &Grid, origin: &[usize], shape: &[usize]) -> Result<BoxKey,BoundsError>;
fn enumerate_boxes(grids: &[Grid]) -> BTreeMap<BoxKey,BTreeSet<Occurrence>>;
fn close(incidence: &Incidence, seed: &BTreeSet<BoxKey>) -> FormalConcept;
fn canonical_signature(graph: &CanonicalGraph) -> BTreeSet<NodeSignature>;
```

1. Validate dimension, nonzero shape and checked product before allocating cells.
2. Define row-major indexing with product of trailing dimensions; reject out-of-bounds coordinates.
3. Use scalar count, not UTF-8 bytes, in any text adapter.
4. Represent each external boundary with source grid, axis and side; EMPTY remains an ordinary symbol.
5. Generate concepts by closure, then apply support filters after closure; record the filter in fixture metadata.
6. Canonicalize DAGs by stable node keys and edge labels with memoization; validate isomorphism by node/edge sets.

**Invariants (common / DEC-04/C + DEC-05/A + DEC-10/A):** dimensions/shape/cell count agree; checked slicing prevents overflow; each boundary signature is input/axis/side-specific; closure is independently recomputed; canonical equality includes all edge labels; full exhaustive reference is separate from production code.

**Algorithm (common / DEC-04/C + DEC-05/A + DEC-10/A):** validate grid → enumerate boxes → compute face contexts → close incidence → build exact signatures → differential-test online results.

## 4. Acceptance tests

- **GOAL-17/AT-1 — DEC-05/A:** text adapter for `é` creates shape `[1]` and exactly one scalar atom; byte mode is a separate explicit adapter. Lane: unit test.
- **GOAL-17/AT-2 — DEC-05/A:** same 2×2 box at two separate grids' outer boundaries produces two distinct boundary signatures; neither is conflated with `Empty`. Lane: exhaustive small inputs.
- **GOAL-17/AT-3 — DEC-10/A:** generated concept pairs satisfy both closure equations; compare output against naive enumeration of all object subsets for ≤4 objects. Lane: exhaustive small inputs.
- **GOAL-17/AT-4 — common:** two isomorphic labeled DAGs with different internal IDs produce equal canonical signatures; swapping an offset or port map produces unequal signatures. Lane: unit test.
- **GOAL-17/AT-5 — DEC-04/C:** reject a box with origin `(3,3)`, shape `(2,2)` in a 4×4 grid with `BoundsError`, before slicing. Lane: unit test.

## 5. Dependencies

- **Dependencies:** GOAL-01, GOAL-05.
- **Open questions:** DEC-01, DEC-04, DEC-05, DEC-10.
