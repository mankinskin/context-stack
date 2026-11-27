# Plan 04 — Exact Abstract Classes with FCA

## Motivation

Literal matching has no direct way to generalize between different strings such as “Berlin” and “Tokyo.” The conversation proposes abstract nodes induced from shared outer contexts. FCA gives a precise first experiment for exact shared-context classes.

## Proposed changes

- Define an incidence table: object = a concrete fragment/filler; attribute = a precisely defined context/frame in which it occurs.
- Compute formal concepts (extent and intent) using a standard FCA algorithm or a small independent enumerator for tiny contexts.
- Represent class membership and class specialization as typed relations, distinct from spatial containment.
- Link template holes to classes only after exact class results are independently validated.
- Keep a separate optional experiment for weighted/fuzzy context similarity; do not call it FCA.

## Dependencies

[Plan 01](01-oracle-and-formal-spec.md), [Plan 02](02-literal-dag.md), and [Plan 03](03-multidimensional-induction.md) for the chosen domain geometry. It can begin with 1D literal contexts before multidimensional frames.

## Acceptance tests

- For hand-built incidence matrices, verify each concept’s extent and intent satisfy the FCA derivation operators and closure laws.
- Compare the generated concept set and order with an independent brute-force subset enumerator on small matrices.
- Verify transitive reduction preserves exactly the class-specialization reachability.
- Check that a class includes only objects with the specified exact incidences; no weighted threshold silently changes membership.
- Report concept count and runtime as incidence size grows; include a case that demonstrates possible lattice growth.

## Open questions

What counts as an “outside context” for a fragment? Are frames exact strings, whole parent nodes, positional windows, or normalized templates? Does a class represent interchangeable fillers, shared context signatures, or both? These choices affect the incidence table and therefore define different systems.

See [DESIGN_OPTIONS.md](../DESIGN_OPTIONS.md#c-abstraction-model).
