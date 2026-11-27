# Plan 02 — Exact Literal Graph and 1D Online Induction

## Motivation

The core research claim is that an exact, overlap-aware fragment graph can answer context queries and preserve alternative decompositions without storing every transitive containment edge. This must be established before semantic or application-layer benefits can be evaluated.

## Proposed changes

- Formalize a 1D literal node’s identity independently of its occurrences.
- Represent all distinct containment offsets needed for reconstruction and upward context traversal.
- Define the cover relation on nodes and its labeled occurrence/offset data.
- Implement online discovery from the current input and overlap probes as specified by the chosen invariant.
- Model provisional/staged nodes and dissolution as explicit state transitions, preserving parent/child invariants during rewiring.
- Keep an exact reference implementation/oracle from [Plan 01](01-oracle-and-formal-spec.md).
- Add stress measurements for periodic, repetitive, random, and natural-language-like inputs.

## Dependencies

[Plan 01](01-oracle-and-formal-spec.md). Existing engine code can be adapted, but its current semantics must be checked against the written specification.

## Acceptance tests

- Differential comparison with the oracle on exhaustive small strings and randomized corpora.
- The `abcabca` case checks the stated provisional-node/dissolution behavior only if the formal closure rule predicts that result.
- `ababa` checks that all required overlaps/offsets survive and redundant transitive edges are absent.
- Test repeated child identity at several offsets and upward reachability to every containing occurrence.
- After dissolution, verify no dangling references, stale offsets, duplicate cover edges, or reconstruction mismatches.
- Test incremental input-order permutations if the design claims order-independent final graphs.
- Measure node, edge, and occurrence counts versus input length. Publish observations separately from proven worst-case bounds.

## Not included

No fuzzy semantics, slots, GPU work, or claim that this representation is already a minimal grammar/CDAWG. See [FOUNDATIONS.md](../FOUNDATIONS.md#6-grammar-compression-and-np-hardness).
