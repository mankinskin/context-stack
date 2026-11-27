# GOAL-06 — Unified typed node model

## 1. Motivation

The author asks for one object spanning dimensionality and multiplicity, then converges on inside/outside, AND/OR, boundary, slots and ports [T17, L834–861](../../../20261127_HASSE_CONVERSATION.md#L834), [T18, L917–944](../../../20261127_HASSE_CONVERSATION.md#L917), [T27, L1592–1610](../../../20261127_HASSE_CONVERSATION.md#L1592). Supporting claims CLM-26–30/42/43/48/49/55; see THY-08.

## 2. Current state in the repo

- **Exists:** literal `VertexNode::{Atom,Composite}`, `Composition`, offsets, parent links; no OR edges or slots [vertex model](../../../../context-trace/src/positioned/model/vertex.rs#L32-L47).
- **Partial:** existing literal nodes can be embedded unchanged as extension records with zero slots; repository graph has no general graph field for typed metadata.
- **New:** an extension-owned unified schema and typed edge semantics. The structural allowlist/no-content-keyed-index rule means do not add fields to existing production `PositionedVertex` [rules](../../../../context-trace/README.md#L68-L76).

## 3. Concrete changes

**Common:** add a separate `context-pattern`/research extension above the literal API. It references literal IDs, exposes read-only projections, and does not mutate context-trace. Keep spatial and specialization orders typed (DEC-08/C).

**DEC-08/C + DEC-12/A:**

```rust
struct NodeId(u64);
struct SlotId(u16);
struct PortId(u16);
struct SortId(u64);
struct ClassId(u64);
struct RelationId(u64);
struct LiteralRef { vertex: VertexIndex }
struct Boundary { dimension: usize, shape: Vec<usize>, port_sorts: Vec<SortId> }
struct Slot { id: SlotId, sort: SortId, extent: Option<Vec<usize>> }
struct AndEdge { child: NodeId, offset: Vec<usize>, port_map: BTreeMap<SlotId,PortId> }
struct OrEdge { child: NodeId, specialization_map: BTreeMap<PortId,PortId> }
struct RelationRef { relation: RelationId, port_map: BTreeMap<SlotId,PortId> }
struct Realization { and_edges: Vec<AndEdge>, relation_refs: Vec<RelationRef> }
struct Node { id: NodeId, kind: NodeKind, boundary: Boundary, slots: Vec<Slot>,
    and_edges: Vec<AndEdge>, or_edges: Vec<OrEdge>, realizations: Vec<Realization>,
    literal: Option<LiteralRef> }
enum NodeKind { Literal, Class, Template, Relation, Hybrid }
```

1. Embed each existing literal as `NodeKind::Literal`, `slots=[]`, and a `LiteralRef`; do not duplicate content.
2. Validate every spatial edge by shape/offset and every port map by declared parent/child arity.
3. Keep `AndEdge`, `OrEdge` and relation realization semantics separate; no mixed-order transitive reduction without proof.
4. Allow AND+OR nodes only when an explicit realization/exception policy makes overlap behavior deterministic.
5. Serialize extension records separately from v3 base graph; add context-api exposure only through `read`/supported commands after acceptance.

**Invariants (DEC-08/C + DEC-12/A):** literal refs are immutable and zero-slot; each spatial offset fits the parent boundary; edge port domains are valid and sort-compatible; one realization binds repeated slots consistently; OR specialization and spatial containment remain separately typed; no dangling IDs or cycles in either DAG.

**Algorithm (DEC-08/C + DEC-12/A):** allocate extension IDs → embed literal refs → add typed classes/templates/relations → validate each edge sort → canonicalize and expose read-only projections.

## 4. Acceptance tests

- **GOAL-06/AT-1 — DEC-08/C:** embed literal `ababa`; extension node has 0 slots, literal ref to existing vertex, and AND children `aba@0,aba@2`. Base graph diff is empty. Lane: new oracle layer.
- **GOAL-06/AT-2 — DEC-12/A:** reject a spatial edge placing shape 3 at offset 2 in a parent shape 4 (end 5 exceeds 4). Lane: v3 fixtures plus new type validator.
- **GOAL-06/AT-3 — DEC-08/C:** construct class `CITY` with OR member `Tokyo`; `Tokyo` remains reachable from original literal parent and through class path, without changing its base parents. Lane: new oracle layer.
- **GOAL-06/AT-4 — DEC-08/C:** reject a mixed-edge cycle where `Literal(A) --Specializes--> Class(C)` and a typed spatial inclusion claims `C` is a literal sub-box of A. Lane: exhaustive typed-graph inputs.
- **GOAL-06/AT-5 — DEC-08/C:** hybrid `kick the [OBJECT]` with an explicit idiom OR edge has one AND realization and one separate OR specialization; canonical signature preserves both. Lane: new oracle layer.

## 5. Dependencies

- **Dependencies:** GOAL-01, GOAL-05.
- **Open questions:** DEC-08, DEC-09, DEC-12, DEC-15.
