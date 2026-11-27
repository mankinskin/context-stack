# Plan 05 — Templates, Slots, Relations, and Binding Propagation

## Motivation

A unary class such as `[CITY]` cannot prevent an independently selected country and city from forming an invalid pair. The conversation proposes typed slots, multi-slot relation nodes, and port mappings so context can constrain generation and overlapping templates can share bindings.

## Proposed changes

1. Define a template with ordered/spatial anchors and local slot IDs.
2. Define port wiring direction and whether mappings may omit, permute, or fix child ports.
3. Define slot constraints (classes) separately from n-ary tuple constraints (relations).
4. Select one binding-storage strategy: edge filter, parent table, or shared relation node; see [DESIGN_OPTIONS.md](../DESIGN_OPTIONS.md#e-where-bindings-live).
5. Define propagation through nested templates and overlapping child decompositions, including conflict handling.
6. Define variable-length slot materialization separately from fixed-coordinate geometry.

## Dependencies

[Plan 04](04-abstraction-and-fca.md) for exact classes, plus the literal or multidimensional template representation. The relation layer can be prototyped over 1D sequences first.

## Acceptance tests

- A tiny country/capital relation allows observed pairs and rejects unobserved cross-pairs.
- A template that references the same slot through overlapping children yields the same value in every occurrence.
- Port permutations and partial mappings are checked against explicit expected bindings.
- Conflicting constraints fail explicitly rather than silently broadening or dropping a binding.
- Nested binding propagation gives the same result as evaluating the complete tuple relation directly.
- If shared relation nodes are selected, the same tuple is stored once and referenced from multiple templates; deleting/rebuilding a template does not duplicate or lose relation data.
- If parent tables are selected, verify their scope and document the expected duplication tradeoff.

## Design note

The conversation alternates among filters on spatial edges, binding tables on parents, and first-class relation nodes. These are alternatives, not compatible descriptions of one settled implementation.
