# GOAL-03 — CDAWG and suffix-structure comparison

## 1. Motivation

The conversation recommends comparing memory and query behavior with compact DAWGs and suffix arrays [T1, L28–30](../../../20261127_HASSE_CONVERSATION.md#L28), [T5, L192–201](../../../20261127_HASSE_CONVERSATION.md#L192). Claims CLM-03/09/11–16; see THY-03.

## 2. Current state in the repo

- **Exists:** v3 ngrams oracle and reader benchmark infrastructure [context-read benches](../../../../context-read/README.md#L191-L201).
- **Partial:** current benchmark compares reader to ngrams oracle, not CDAWG/suffix arrays [bench description](../../../../context-read/README.md#L191-L201).
- **New:** reproducible benchmark harness with identical corpus, symbol unit, exact query workloads, compressed bytes, build time and query latency.

## 3. Concrete changes

**Common:** pin datasets/seeds and report structures by their actual semantics, not just label names. Include unary and periodic stress cases.

**DEC-03/A:** compare current graph first; optional run-compressed GOAL-02/B is a separate row.

1. Inputs: all binary strings n≤8 for correctness, then fixed text and synthetic corpora with recorded seeds.
2. Measure node count, occurrence-edge count, bytes on disk/RSS, build time, exact occurrence query p50/p95, context traversal visits.
3. Compare equivalent query outputs; an index that cannot return all positional occurrences is not an equivalent baseline.
4. Record construction and query cost separately; no inference that NP-hard optimization applies to graph enumeration.

## 4. Acceptance tests

- **GOAL-03/AT-1 — DEC-03/A:** for every binary string length≤8, suffix-array, CDAWG and graph occurrence queries return identical sorted positions for every substring. Lane: exhaustive small inputs.
- **GOAL-03/AT-2 — DEC-03/A:** for `a^n` with n=128,256,512, report bytes, nodes, edges and build time as separate numeric columns; test fails if output omits any metric, not on a speed threshold. Lane: benchmark.

## 5. Dependencies

- **Dependencies:** GOAL-01; GOAL-02 optional.
- **Open questions:** DEC-01, DEC-03, DEC-19.
