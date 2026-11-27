# Conversation Threads and Design Decisions

This document explains how the subjects in [the conversation](../20261127_HASSE_CONVERSATION.md) relate. The implementation sequence is in [IMPLEMENTATION_ORDER.md](IMPLEMENTATION_ORDER.md); definitions and theory are in [FOUNDATIONS.md](FOUNDATIONS.md).

## Threads and their relationship

### A. Exact fragment graph and online induction

The starting goal is a corpus index of exact fragments with positional containment links. Nodes should be reusable; edges should preserve overlapping decompositions and allow upward context lookup. The online algorithm described by the user finds matches incrementally, probes overlaps, stages provisional nodes, and dissolves a node when later input makes it redundant.

This is the foundation for all other proposals. However, the conversation uses several terms—“frequent,” “maximal,” “minimal context,” “closed,” “cover,” and “occurrence”—without one formal definition. In particular, a poset edge describes a cover relation between node types, while distinct offsets describe distinct occurrences. Those should not be conflated.

### B. Multidimensional geometry

The proposed extension replaces scalar positions and lengths with coordinate and shape vectors. A 2D/3D fragment is an axis-aligned hyperrectangle; matching may have several incomparable maximal shapes at one origin; closure checks inspect the \(2d\) neighboring faces.

This extends Thread A, but it does not follow automatically that the 1D incremental proof generalizes. It needs its own finite oracle and tests for Pareto-maximal shapes, corner joins, coverage, boundaries, and dissolution. The rendering and chess branches can reuse a validated geometry layer, but have different semantics layered on it.

### C. Language generation and semantic generalization

The conversation proposes two different abilities:

1. **Exact continuation/retrieval:** use observed fragments and their counts/contexts to continue a prompt.
2. **Generalization:** group fragments by similar contexts, use abstract classes and gapped templates, and carry bindings across long distances.

The first can be tested on a literal graph. The second requires new semantics: how similarity is measured, what makes a slot legal, how constraints compose, and how generation selects among alternatives. Long-range consistency is not supplied merely by indexing longer fragments; it needs an explicit state/binding mechanism.

### D. FCA, abstract classes, and relations

FCA offers a formal way to derive exact concepts from an incidence relation between objects and attributes. The conversation maps objects to fillers/fragments and attributes to contexts/frames. It then proposes typed slots, multiple inheritance, relation nodes, and a common AND/OR representation.

These are related but distinct layers:

- FCA produces exact extent/intent concepts for a specified incidence table.
- Distributional similarity is a graded heuristic and is not the same operation as FCA.
- A slot is a place in a template; a type/class restricts what can fill it.
- A relation constrains several slots jointly.
- Spatial containment, class membership, and relation specialization are different edge semantics, even if a future system stores them in one graph.

This thread meets A at the data model and B at spatial templates, but should be implemented as an explicit extension after the literal graph and test oracle stabilize.

### E. Voxel rendering

The Hasse graph is proposed as an authoring/indexing representation, with a compiled runtime form. Candidate runtime routes include SVO/SVDAG, BVH/BLAS-TLAS, brick maps, and instanced meshes. The text also suggests direct GPU traversal and claims of alignment-independent reuse.

This is an application branch from validated 3D fragments, not a required stage for language or chess. The compile target is an open choice. Correctness is equality of rendered/materialized geometry; speed and compression are empirical outcomes.

### F. Chess

Chess is a test domain for spatial-temporal motifs, outcome-weighted scoring, and candidate move ranking. It is not simply “3D voxel induction”: a chess state has turn, castling rights, en-passant state, move legality, and nonlocal attack relations. A conventional chess move generator and evaluation/search baseline are required; the fragment graph could supply retrieval features or a policy/value component.

The chess branch can reuse a generic spatial index only after an encoding is chosen. It can be pursued independently from natural-language slots and voxel rendering.

### G. Parallel/GPU induction

The suggested division is GPU candidate discovery (hashes, sorting, comparisons) and CPU graph updates (rewiring, transitive reduction, dissolution). This depends on the CPU algorithm having an exact candidate contract and a profiling baseline. Hash equality must only generate candidates; exact comparisons must resolve collisions.

It is a later optimization branch. It does not settle the algorithm’s correctness or complexity.

## Decisions needed for one coherent system

No choice below is made by this package. The alternatives and consequences are catalogued in [DESIGN_OPTIONS.md](DESIGN_OPTIONS.md).

| Decision | Why it matters | Blocking work |
| --- | --- | --- |
| What is the base symbol unit: bytes, Unicode scalar values, tokens, or domain-specific symbols? | Changes equality, positions, corpus boundaries, memory, and generation. | Formal oracle and benchmarks. |
| What exactly makes a fragment eligible: occurrence count, distinct left/right contexts, all-face diversity, or a closure operator? | Defines the node set and complexity claims. | Literal induction and d-D closure. |
| Are nodes fragment values, equivalence classes of values, or occurrence sets? | Determines whether offsets are edge labels, occurrence records, or both. | Canonical graph representation and transitive reduction. |
| How are corpus boundaries and `EMPTY` represented? | Affects closure, padding, object/background semantics, and wildcard behavior. | 1D/2D oracle. |
| Are abstract edges exact membership or fuzzy similarity? | Only exact subset/member relations form the intended partial order directly; similarity is generally not transitive. | FCA and semantic extension. |
| Are spatial composition, specialization, and relation bindings separate typed edges? | A single untyped “Hasse order” risks mixing unrelated relations. | Unified node/edge schema. |
| Where do slot constraints live? | Edge filters, parent binding tables, and shared relation nodes have different sharing and propagation behavior. | Multi-slot generator. |
| Are slots fixed-size, variable-length, or arbitrary gaps? | Determines coordinate arithmetic and overlap validity. | Template representation. |
| Is generation a retrieval system, standalone generator, or hybrid with a neural model? | Changes metrics, state, cost, provenance, and safety requirements. | Language plan. |
| Which renderer/export format is targeted? | SVDAG, acceleration structures, brick maps, and rasterized instances have different data layouts. | Voxel compiler. |
| What is the chess state encoding and evaluation/search role? | Avoids mistaking local motif similarity for legal play or tactical strength. | Chess plan. |
| Which workload justifies GPU work? | Prevents optimizing the wrong bottleneck. | CPU benchmark and parallel plan. |

## Outcomes enabled if goals succeed

- A correct exact fragment index would enable context search, reconstruction, corpus attribution, and a foundation for measured compression comparisons.
- A validated \(d\)-dimensional engine would enable reusable spatial/temporal fragment extraction.
- Exact concept and relation layers could enable constrained substitution and explainable structured generation.
- A tested generator could enable corpus-grounded completion, with explicit limitations on novelty, truth, and coherence.
- A rendering compiler could enable deduplicated voxel assets in a GPU-oriented runtime format.
- A chess integration could provide interpretable pattern features for legal move ranking, not a chess engine by itself.
- A GPU backend could improve throughput only if it preserves CPU-oracle results and demonstrates a real workload speedup.
