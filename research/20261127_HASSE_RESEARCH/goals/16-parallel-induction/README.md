# GOAL-16 — Parallel candidate discovery and GPU study

## 1. Motivation

The author asks about efficient and parallel induction, preferably offloading to GPU [T12, L555–580](../../../20261127_HASSE_CONVERSATION.md#L555), [T12, L591–605](../../../20261127_HASSE_CONVERSATION.md#L591). Candidate discovery may parallelize; graph mutation remains state-dependent. Claims CLM-21/24/33–35/65/66; see THY-04.

## 2. Current state in the repo

- **Exists:** Rust search/cache [context-search](../../../../context-search/README.md#L38-L44) and deterministic `GraphEdit` mutation [context-insert](../../../../context-insert/README.md#L62-L70); oracle and benchmarks exist [context-read](../../../../context-read/README.md#L191-L201).
- **Partial:** no GPU kernels, batched candidate protocol or accelerator baseline.
- **New:** profile-guided candidate discovery experiment, exact CPU verification, canonical deterministic merge.

## 3. Concrete changes

**Common:** profile CPU first and identify the fraction spent in exact matching, face extraction, sorting, transfer and graph edits.

**DEC-19/A only after profile:** GPU computes collision-tolerant candidate hashes/coordinates; CPU verifies exact content, applies closure and graph edit. Candidate results are sorted by canonical key before publication.

1. Baseline CPU run on fixed input set and produce stage timings.
2. Batch independent anchors; GPU hash outputs include source grid, origin and shape.
3. Recheck every hash candidate exactly; never trust a hash as equality.
4. Compare canonical graph result after each batch with oracle.
5. Keep serial and GPU version switchable; reject if final graph differs.

## 4. Acceptance tests

- **GOAL-16/AT-1 — DEC-19/A:** deliberately force equal hashes for different 2×2 blocks; exact verification rejects the collision and final graph matches CPU oracle. Lane: exhaustive small inputs.
- **GOAL-16/AT-2 — DEC-19/A:** candidate results shuffled across 100 orderings; canonical final graph and sorted occurrence sets are identical. Lane: exhaustive small inputs.
- **GOAL-16/AT-3 — DEC-19/C:** baseline report includes candidate count, exact comparisons, graph edits, memory, transfer and throughput. Lane: benchmark.

## 5. Dependencies

- **Dependencies:** GOAL-04, GOAL-05; GOAL-03 benchmarking discipline.
- **Open questions:** DEC-07, DEC-19.
