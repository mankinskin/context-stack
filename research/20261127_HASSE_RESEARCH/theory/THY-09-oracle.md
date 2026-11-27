# THY-09 — Exact oracle, signatures and invariance tests

## Definition

(analysis) A reference oracle for a finite input enumerates all candidate fragments, computes exact occurrence sets, applies the declared retention predicate, derives the maximal positioned covers, and canonicalizes the labeled graph [T28, L1652–1662](../../20261127_HASSE_CONVERSATION.md#L1652). A graph signature must include node kind/content/shape/slots and every edge label, offset and port map. For online induction, compare the state after every prefix with the corresponding offline oracle result.

## Argument

1. Exhaustive enumeration is appropriate for small strings/grids and independent of the online schedule [T28, L1652–1662](../../20261127_HASSE_CONVERSATION.md#L1652), [T29, L1708–1722](../../20261127_HASSE_CONVERSATION.md#L1708).
2. `Exact` means exact relative to explicit symbol unit, EMPTY/boundary rules, closure predicate, input-root handling and FCA support threshold. The code sketch does not settle those by itself (CLM-57).
3. BTree ordering gives deterministic serialization but is not alone graph isomorphism; canonical signatures should memoize a topological traversal and preserve sharing/edge kinds (CLM-61).
4. The supplied Rust `str_grid` uses byte length and scalar iteration, so `é` is a minimal mismatch (CLM-60). Closure check also needs source-grid-specific boundary sentinels. (analysis)

## Worked examples

(analysis) Each row is a hand-computable oracle expectation.

(analysis) These rows calculate exact oracle expectations from the examples and repository schema.

| Case | Expected exact property |
|---|---|
| `abcabca` | retained includes `abca`, excludes `abc`; root cover `abca@0,abca@3` |
| `ababa` | child cover includes `aba@0,aba@2`; no direct `a` edge if `aba` is retained and contains it |
| `é` | scalar grid has shape `[1]`, one atom; byte mode has shape `[2]` only if bytes are symbols |
| 2×2 repeated boxes | occurrence list records two origins and source-grid IDs; boundary face uses distinct outside marker |
| permutation | canonical node/edge signature identical under all permutations only if oracle semantics are order-independent |

The v3 oracle explicitly warns that structural validation cannot prove every maximal occurrence is present; its tests independently enumerate substring covers [ngrams](../../../ngrams/README.md#L79-L86). That is the right division between structural and semantic checks.

## Relation to the implementation

- `ngrams::graph::parse_corpus` is the v3 source oracle; fixtures are generated independently from the reader and compared exactly [context-read](../../../context-read/README.md#L112-L117).
- `context_trace::positioned::diff` and v3 snapshots support canonical fixture comparisons [context-trace](../../../context-trace/README.md#L51-L58).
- The repo already tests read/insert behavior against oracle fixtures; the dD/FCA oracle and corrected Rust sketch are new.

## Verdict

Brute force is a suitable correctness reference after its semantics are formalized. The supplied sketch needs corrections before authority; CLM-57–62. GOAL-05/17 add small exhaustive cases and exact graph signatures.

## Used by

GOAL-04, GOAL-05, GOAL-07, GOAL-09, GOAL-17.
