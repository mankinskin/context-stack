# GOAL-11 — Higher tiers, transformations and semantic atoms

## 1. Motivation

The author asks for tiers above classes, relational schemas and one hierarchy across dimension and multiplicity [T16, L774–789](../../../20261127_HASSE_CONVERSATION.md#L774), including semantic atoms and symmetry examples. Claims CLM-41/42/47/48; see THY-07/08. The tier examples and transformation proposals are separate from class evidence [T16, L795–807](../../../20261127_HASSE_CONVERSATION.md#L795).

## 2. Current state in the repo

- **Exists:** discrete literal atoms and positioned composites [trace model](../../../../context-trace/src/positioned/model/vertex.rs#L20-L47).
- **Partial:** no semantic atom vocabulary, meta-schema, transformation orbit or tier-3 mechanism.
- **New:** an exploratory schema registry; tier 3 remains out of production scope until a finite induction rule exists.

## 3. Concrete changes

**Common:** represent levels as `Literal → Class → Relation/Template → MetaSchema`, with typed instance/specialization references. Semantic atoms (token clusters, VQ codes, tags) are caller-provided symbols and are not assumed to be learned by the literal graph.

**DEC-09/A (research prototype):** add `Schema { id, parameters, rules, evidence }`; transformations carry explicit coordinate maps, e.g. rotation/reflection. No mixed order until DEC-08 proof.

## 4. Acceptance tests

- **GOAL-11/AT-1 — DEC-09/A:** tier-0 `Berlin` is member of tier-1 `CITY`; a tier-2 relation has ports `country,city`; tier-3 grammar references the tier-2 ID. Validate all references and reject a relation pretending to be literal containment. Lane: new oracle layer.
- **GOAL-11/AT-2 — DEC-06/B:** 2×2 asymmetric pattern rotated 90° maps each coordinate to the exact transformed cell; inverse transform reconstructs source. Lane: exhaustive small inputs.
- **GOAL-11/AT-3 — DEC-09/B:** if no declared schema-induction rule exists, the system emits no tier-3 node. Lane: new oracle layer.

## 5. Dependencies

- **Dependencies:** GOAL-06, GOAL-07, GOAL-09.
- **Open questions:** DEC-06, DEC-08, DEC-09.
