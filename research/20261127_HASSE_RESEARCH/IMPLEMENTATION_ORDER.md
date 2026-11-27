# Implementation order

The starting node is the current positioned 1D stack, not a proposed rewrite. Repository state is documented in [crate map](../../README.md#L13-L16), [trace model](../../context-trace/README.md#L33-L48), [insert](../../context-insert/README.md#L17-L26), [read](../../context-read/README.md#L3-L15), [API](../../context-api/README.md#L3-L19), and [ngrams oracle](../../ngrams/README.md#L3-L5).

```mermaid
flowchart TD
  R[Current repo: positioned 1D graph/search/insert/read/v3 oracle DONE] --> G1[GOAL-01 baseline contract]
  G1 --> G2[GOAL-02 periodic run study]
  G1 --> G3[GOAL-03 CDAWG/suffix benchmark]
  G1 --> G5[GOAL-05 exhaustive oracle incl. corrected Rust sketch]
  G1 --> G17[GOAL-17 semantic atom layer]
  G5 --> G4[GOAL-04 dD literal induction]
  G1 --> G6[GOAL-06 typed unified extension]
  G5 --> G6
  G6 --> G7[GOAL-07 classes]
  G6 --> G8[GOAL-08 templates]
  G7 --> G9[GOAL-09 relations]
  G8 --> G9
  G7 --> G10[GOAL-10 distributional semantics]
  G10 -. optional cluster IDs .-> G17
  G9 --> G11[GOAL-11 higher tiers]
  G8 --> G12[GOAL-12 text generation]
  G4 --> G13[GOAL-13 voxel runtime]
  G4 --> G14[GOAL-14 procedural generation]
  G4 --> G15[GOAL-15 chess encoding]
  G5 --> G16[GOAL-16 parallel induction]
  G4 --> G16
  G3 -. optional benchmark .-> G2
```

## Phases and gates

- **Phase 0 — Baseline and contract.** GOAL-01 records repo-exact formulas and current examples. Entry: current v3 oracle and reader tests pass in the selected workspace. Exit: GOAL-01/AT-1 through AT-4, including `abcabca`, `ababa`, and `a^n` worked states. No changes to the existing public layers.
- **Phase 1 — Oracle correctness.** Implement GOAL-05, including the corrected Rust oracle sketch, before any dD online work. Entry: Phase 0. Exit: GOAL-05/AT-1–AT-4 and GOAL-05/AT-6–AT-9; all fixtures canonicalize consistently and Unicode/boundary tests pass.
- **Phase 2 — 1D research branches.** GOAL-02 periodic compression and GOAL-03 baselines can run in parallel after Phase 0. Exit: GOAL-02/AT-1–AT-2; GOAL-03/AT-1–AT-2. DEC-03/B (run family) can be dropped if DEC-03/A (explicit lengths) fits the memory target; GOAL-02 becomes unnecessary then.
- **Phase 3 — dD literal model.** Implement GOAL-04 against GOAL-05 oracle. Entry: Phase 1 and DEC-04/05/06 selected. Exit: GOAL-04/AT-1–AT-4 for Pareto frontier, orthant probe, EMPTY, boundaries. DEC-07/A vs /B vs /C changes candidate search order but not oracle results; use batched offline path /C first, then online corner sweep /A if equivalent.
- **Phase 4 — Unified typed node and abstraction.** GOAL-06 is independent after Phase 1; GOAL-07/08 may proceed in parallel once type/edge contracts freeze. Exit: GOAL-06/AT-1–AT-4, GOAL-07/AT-1–AT-4, GOAL-08/AT-1–AT-4. DEC-08/A would require a proof and may block this phase; DEC-08/C is default after the literal extension exists; DEC-08/B is an alternative typed graph in one extension store. DEC-11/B makes online class induction unnecessary for initial implementation.
- **Phase 5 — Relations and semantics.** GOAL-09 depends on GOAL-07 and GOAL-08. GOAL-10 can run in parallel as a scored sidecar after GOAL-01. GOAL-11 follows GOAL-09. GOAL-17 can run as a sidecar after GOAL-01 once DEC-01/D is chosen; GOAL-10 cluster IDs are an optional input. Exit: GOAL-09/AT-1–AT-4 and the corresponding GOAL-10/11/17 tests. If DEC-10/A creates unacceptable concept counts, optional fuzzy links remain an independent annotation rather than replacing FCA.
- **Phase 6 — Applications.** GOAL-12 depends on typed slots/relations; GOAL-13/14/15 depend on dD core but are separate droppable branches. GOAL-16 can prototype candidate hashes after GOAL-05, but GPU code only follows GOAL-04 profiling. Exit gates are the application AT IDs, not model-level correctness claims.

## Decision-dependent ordering

- **DEC-01/A (Unicode scalar values), DEC-01/B (bytes), DEC-01/C (domain symbols/tokens), DEC-01/D (semantic atom layer over literal spans):** choose /A, /B or /C in Phase 0; changing the unit after fixture construction invalidates offsets, hashes and oracle keys. /D adds GOAL-17 later without changing the literal unit.
- **DEC-02/A (explicit maximal-repeat selection), DEC-02/B (repo G6/settle contract), DEC-02/C (two separate predicates):** /A needs an occurrence-context oracle; /B reuses the online read lane; /C compares both and is the initial recommendation.
- **DEC-03/A (explicit lengths), DEC-03/B (run family):** /A keeps GOAL-02 as a scaling experiment; /B requires virtual-node expansion before serializing or answering exact occurrence queries.
- **DEC-04/A (all signed-face diversity), DEC-04/B (maximal box extensions), DEC-04/C (repo 1D criterion only):** /A and /B must pass oracle comparison before GOAL-04 online induction; /C permits geometry/cover enumeration but leaves dD selection undecided.
- **DEC-05/A (EMPTY is an ordinary symbol), DEC-05/B (out-of-domain padding), DEC-05/C (EMPTY is wildcard):** /C delays GOAL-04/05/07 until a compatibility relation is defined; /A or /B allows an exact oracle first.
- **DEC-06/A (orientation-preserving), DEC-06/B (explicit symmetry actions):** /B adds transforms to candidate identity, covers and voxel compilation before those goals can pass; /A permits the first exact dD baseline.
- **DEC-07/A (corner sweep), DEC-07/B (axis-by-axis), DEC-07/C (offline/batched candidates):** /A and /B require exhaustive oracle equivalence before online acceptance; /C is the oracle-first path and can make online discovery unnecessary for offline corpora.
- **DEC-08/A (single unified partial order), DEC-08/B (typed edge relations), DEC-08/C (separate graph layers):** /A blocks GOAL-06–09 pending a proof; /B keeps edge types in one extension graph; /C leaves literal storage untouched and bridges through a sidecar, the default.
- **DEC-09/A (tiers 0–3), DEC-09/B (literal/class/relation only):** /A requires a tier-3 schema type and oracle before GOAL-11; under /B the meta-schema and transformation-orbit branch is explicitly deferred.
- **DEC-10/A (exact FCA), DEC-10/B (similarity clustering), DEC-10/C (FCA plus scored links):** /A enables deterministic class tests; /B needs threshold calibration and cannot claim an exact lattice; /C follows /A while keeping scores separate.
- **DEC-11/A (online abstraction), DEC-11/B (post-pass):** /A delays GOAL-07/08 until retraction semantics are validated; /B supports an immutable literal baseline.
- **DEC-12/A (fixed geometry), DEC-12/B (elastic segments with anchors):** /A permits fixed-slot templates first; /B requires binding-dependent offsets before GOAL-08 can pass.
- **DEC-13/A (edge filter), DEC-13/B (direct subtype edge):** /A adds path state to generation; /B simplifies downward traversal but requires the subtype class node to exist.
- **DEC-14/A (parent binding rows), DEC-14/B (shared k-ary relation node), DEC-14/C (shared relation with parent-local references):** /A allows a local prototype; /B/C need port wiring and join evaluation before generation. Ternary data stays k-ary unless lossless projection is proven.
- **DEC-15/A (keep exact literals), DEC-15/B (dissolve structurally redundant literals), DEC-15/C (curated semantic exceptions):** /B changes retention and is incompatible with the current no-input-mark model without metadata; /A is the repo-safe default.
- **DEC-16/A (atom-level standalone), DEC-16/B (fragment-level standalone), DEC-16/C (hybrid retrieval/constraint layer):** atom retrieval precedes fragment emission; /C adds an external model or legal constraint service but does not block graph retrieval.
- **DEC-17/A (SVO/SVDAG), DEC-17/B (instances/BVH), DEC-17/C (brick atlas):** choose only after the GOAL-13 compiler reconstructs the source exactly; runtime benchmarking changes the application branch, not the authoritative graph.
- **DEC-18/A (board-volume), DEC-18/B (state+action symbols), DEC-18/C (board motifs plus legal engine):** /A requires explicit state symbols; /C uses the graph as features and leaves rules/search to a standard engine.
- **DEC-19/A (GPU candidate discovery only), DEC-19/B (CPU parallel batches), DEC-19/C (no accelerator until profile):** /C is the baseline; /A or /B proceeds only after CPU profiling, with deterministic canonical merge and oracle comparison.

## Parallel and droppable work

- In Phase 2, GOAL-02 and GOAL-03 are independent; GOAL-10 can prototype signatures once GOAL-01 contract is stable. GOAL-17 is independent of all other goals except GOAL-01.
- In Phase 4, GOAL-07 and GOAL-08 can be designed in parallel but share GOAL-06's type/edge contract. GOAL-13, GOAL-14 and GOAL-15 are separate application branches after GOAL-04.
- If DEC-03/A (explicit lengths) is sufficient, GOAL-02 compression code is droppable. If DEC-16/C (hybrid retrieval/constraint layer) is chosen, standalone generation goals may be dropped in favor of hybrid use. If DEC-17/A (SVO/SVDAG), DEC-17/B (instances/BVH), or DEC-17/C (brick atlas) shows no benefit, voxel compiler experiments can stop without changing the research graph. If DEC-18/C (board motifs plus legal engine) is selected, chess is an evaluator experiment, not full board induction. If DEC-01/D (semantic atom layer over literal spans) is not chosen, GOAL-17 is droppable without affecting the literal graph.
