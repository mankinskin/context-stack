# GOAL-09 — Shared relations, bindings and port wiring

## 1. Motivation

The author wants coupled slot constraints without duplicated rules, an OR analogue of maximal-child covers, and edge port maps [T24, L1356–1387](../../../20261127_HASSE_CONVERSATION.md#L1356), [T26, L1507–1539](../../../20261127_HASSE_CONVERSATION.md#L1507), [T30, L1976–1998](../../../20261127_HASSE_CONVERSATION.md#L1976). Claims CLM-41–43/52–54; see THY-07/08.

## 2. Current state in the repo

- **Exists:** literal child occurrences have exact offsets and reciprocal parent links [positioned model](../../../../context-trace/src/positioned/model/composition.rs#L26).
- **Partial:** no abstract ports, relation records, tuple joins or binding propagation.
- **New:** shared k-ary relation nodes, local edge port maps, join evaluation and exact tuple provenance.

## 3. Concrete changes

**Common:** relation records live once in a relation store; templates point to them by ID. Keep tuple arity explicit and preserve all k-way correlations.

**DEC-14/C + DEC-13/B:**

```rust
struct RelationId(u64);
struct NodeId(u64);
struct ClassId(u64);
struct PortId(u16);
struct SortId(u64);
struct Relation { id: RelationId, ports: Vec<RelationPort>, tuples: BTreeSet<Vec<NodeId>> }
struct RelationPort { id: PortId, sort: SortId }
struct PortMap { parent_to_child: BTreeMap<PortId,PortId> }
struct RelationRef { relation: RelationId, template_to_relation: PortMap }
struct BindingEnv { values: BTreeMap<PortId,NodeId> }
struct JoinResult { bindings: BTreeSet<BindingEnv>, evidence: BTreeSet<TupleId> }
struct TupleId(u64);
```

1. Canonicalize a relation by ordered port sorts and exact tuple set; store one copy per canonical relation.
2. Validate each tuple's arity and sort membership.
3. Propagate parent slot bindings through maps; evaluate by relational join and return only complete satisfying tuples.
4. Build specialization edges separately from tuple realizations; reduce subset edges only within the same arity/type.
5. Do not project ternary relations into binary relations unless the lossless-join test proves equivalence for that dataset.
6. Normalize port order once at relation creation; every parent map names its own local slot and the shared relation port explicitly.
7. Return accepted tuple IDs and source occurrences with each join result so callers can distinguish observed relation evidence from class membership.

**Invariants (DEC-14/C + DEC-13/B):** relation tuple arity matches port count; each tuple value has the declared sort; port maps are total for referenced child ports and in-range; relation IDs are canonical and shared; joins return only observed tuples; no lossy projection is assumed.

**Algorithm (DEC-14/C + DEC-13/B):** canonicalize relation → collect exact observed tuples → connect template ports → propagate bindings → join against tuple store → return evidence IDs.

**Join semantics (DEC-14/C):** if a parent has local ports `city,country` wired to a shared relation, bind one port, restrict the relation tuple set, then project only the remaining values supported by surviving tuples. This is the cross-slot check that independent class membership cannot provide.

**Storage and evidence (DEC-14/C):** canonical relation identity is the ordered port-sort signature plus the exact normalized tuple set. Keep a `TupleId` per observed row so joins can return a source path; support counts are metadata and never add unobserved tuple combinations.

## 4. Acceptance tests

- **GOAL-09/AT-1 — DEC-14/C:** relation `{(Japan,Tokyo),(Germany,Berlin)}` returns exactly those two tuples; query `(Japan,Berlin)` returns empty. Lane: new oracle layer.
- **GOAL-09/AT-2 — DEC-14/C:** three templates `$city,$country`, `in $city ($country)`, and `$city is in $country` reference the same `RelationId`; tuple storage cardinality remains 2, not 6. Lane: new oracle layer.
- **GOAL-09/AT-3 — DEC-14/C:** even-parity ternary tuples `{000,011,101,110}` remain distinct from odd-parity tuples `{001,010,100,111}` even though each pairwise projection is the full `{00,01,10,11}`. The join of those pairwise projections produces all eight tuples. Lane: exhaustive small inputs.
- **GOAL-09/AT-4 — DEC-14/C:** port map `{parent city 1→child city 0, parent country 2→child country 1}` evaluates child `$0 is in $1` as `(Tokyo,Japan)` when parent binds slots 1/2; person slot 0 remains unused. Lane: context-api acceptance.
- **GOAL-09/AT-5 — DEC-14/C:** reject map referencing child port 3 when child arity is 2. Lane: new oracle layer.

## 5. Dependencies

- **Dependencies:** GOAL-06, GOAL-07, GOAL-08.
- **Open questions:** DEC-08, DEC-13, DEC-14.
