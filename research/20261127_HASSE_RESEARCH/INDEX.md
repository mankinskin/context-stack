# Hasse-Graph Research Package

**Status:** Research synthesis and decision aid; not an approved architecture or a claim that the proposed algorithms are correct.

This package distills [the captured conversation](../20261127_HASSE_CONVERSATION.md) into candidate goals, shared foundations, design alternatives, validation criteria, and a dependency-aware implementation order. It distinguishes mathematical definitions from suggestions and from claims that still require proof, literature checks, or experiments.

## What the conversation is trying to achieve

The central proposal is to represent a corpus as a graph of reusable fragments. A fragment can be found in larger fragments that contain it, and can be decomposed into smaller fragments, including overlapping ones. The proposed transitive reduction stores only cover relationships while preserving reachability and occurrence offsets.

From that base, the conversation explores several increasingly ambitious goals:

| Goal | Intended outcome | Main supporting claim in the conversation | Current evidence status | Source thread |
| --- | --- | --- | --- | --- |
| Exact literal fragment graph | Reconstruct and search all exact fragment occurrences and contexts without storing every containment edge. | Containment is a partial order; its cover graph can omit transitive edges while retaining reachability. | Sound as an abstract order-theoretic direction; the exact node, occurrence, and edge invariants still need formalization. | [Hasse diagram proposal](../20261127_HASSE_CONVERSATION.md#why-your-structure-is-a-hasse-diagram) |
| Efficient induction | Build the graph online, including overlapping maximal fragments and later dissolution of staged nodes. | Incremental discovery plus staged updates can avoid repeatedly rebuilding a full index. | Algorithm proposal; correctness and worst-case bounds are unproven here. | [Online induction](../20261127_HASSE_CONVERSATION.md#why-your-1d-algorithm-works-and-what-makes-it-special) |
| Multidimensional induction | Extend fragments from strings to axis-aligned grids and volumes. | Shapes and offsets can be vectors; candidate closure can inspect the \(2d\) surrounding faces. | Plausible research direction; the proposed closure and cover rules need an oracle and proof. | [1D-to-\(d\)D proposal](../20261127_HASSE_CONVERSATION.md#how-maximal-repeat-generalizes-to-d-dimensions) |
| Interpretable language generation | Generate continuations from observed fragments, with provenance and possible model hybridization. | Exact retrieval gives traceable evidence; overlap matching gives variable-length context. | A hypothesis. Exact provenance does not guarantee coherent, true, or legally usable output. | [Text generation](../20261127_HASSE_CONVERSATION.md#how-1d-text-generation-works-step-by-step) |
| Abstract concepts and slots | Generalize literal nodes into substitution classes, gapped templates, and context-sensitive constraints. | Formal Concept Analysis (FCA) organizes exact object-context incidence; typed slots can constrain substitutions. | FCA is established; its proposed integration with spatial containment is not yet a defined model. | [Concept lattice](../20261127_HASSE_CONVERSATION.md#why-your-d-d-hasse-diagram-already-contains-a-concept-lattice) |
| Multi-slot relations | Represent correlated values, such as country-capital pairs, once and reuse them across templates. | A shared relation node can factor tuple constraints rather than copying tables into every template. | One of several unresolved storage and semantics choices. | [Relation nodes](../20261127_HASSE_CONVERSATION.md#the-architectural-shift-lift-binding-tables-into-first-class-relation-nodes) |
| Voxel representation/rendering | Reuse repeated 3D pieces and compile them to a GPU-oriented representation. | Sparse voxel DAGs, octrees, instancing, brick maps, and acceleration structures offer candidate runtime formats. | Separate application branch; performance and compression benefits require benchmarks. | [Voxel compilation](../20261127_HASSE_CONVERSATION.md#why-your-dag-maps-directly-to-svdags-and-improves-on-them) |
| Chess patterns | Learn recurring board configurations and move sequences, then score legal candidate moves. | A spatial-temporal representation can index repeated positions and motifs. | Exploratory application. A graph alone does not provide legal move generation or strong play. | [Chess proposal](../20261127_HASSE_CONVERSATION.md#what-your-3d-hasse-diagram-naturally-discovers-in-chess) |
| Parallel/GPU induction | Offload bulk matching and filtering while retaining graph mutation on the CPU. | Hashing, sorting, and candidate comparisons contain data-parallel work. | Optimization proposal; do not pursue before a correct CPU baseline and measured bottleneck exist. | [CPU/GPU split](../20261127_HASSE_CONVERSATION.md#the-hybrid-cpugpu-architecture) |

## Major conversation threads

1. **Literal graph and induction:** exact fragments, occurrences, overlap covers, staged nodes, dissolution, transitive reduction, and complexity.
2. **Generalized geometry:** arbitrary-dimensional rectangles/boxes, face contexts, and a move from 1D to 2D/3D.
3. **Language model:** exact continuation, comparison with transformers, provenance, and long-range coherence.
4. **Abstraction and relations:** classes, slots, FCA, variable bindings, and unified node representations.
5. **Application branches:** voxel rendering and chess.
6. **Execution and validation:** offline oracle, property/permutation testing, CPU/GPU division.

Threads 1–4 share a representation question, but are not automatically one system. The voxel and chess branches reuse some geometry and indexing ideas but have distinct correctness criteria. GPU induction is an optimization branch that depends on a correct baseline, not a prerequisite for the other goals.

See [THREADS_AND_DECISIONS.md](THREADS_AND_DECISIONS.md) for where the threads converge, separate, and require explicit choices.

## Package map

- [IMPLEMENTATION_ORDER.md](IMPLEMENTATION_ORDER.md) — proposed phases and prerequisites across the package.
- [FOUNDATIONS.md](FOUNDATIONS.md) — shared theories, definitions, motivations, and caveats.
- [DESIGN_OPTIONS.md](DESIGN_OPTIONS.md) — alternatives explicitly left open; each path is labeled rather than merged into a false consensus.
- [THREADS_AND_DECISIONS.md](THREADS_AND_DECISIONS.md) — conversation structure, decision register, and what a coherent design must settle.
- Focused implementation plans:
  - [Oracle and formal specification](plans/01-oracle-and-formal-spec.md)
  - [Literal 1D graph and induction](plans/02-literal-dag.md)
  - [Multidimensional induction](plans/03-multidimensional-induction.md)
  - [Abstract classes and FCA](plans/04-abstraction-and-fca.md)
  - [Slots, relations, and bindings](plans/05-relations-and-slots.md)
  - [Language generation and coherence](plans/06-language-generation.md)
  - [Voxel compilation and rendering](plans/07-voxel-rendering.md)
  - [Chess pattern engine](plans/08-chess-patterns.md)
  - [Parallel and GPU induction](plans/09-parallel-induction.md)

## How to use these plans

Each plan separates motivation, proposed changes, prerequisites, acceptance tests, and unresolved choices. Acceptance tests describe evidence needed to consider a goal complete; they are not claims that the conversation already supplied a working implementation. Shared definitions live in [FOUNDATIONS.md](FOUNDATIONS.md) to avoid repeating them.

The recommended order deliberately starts with a precise model and a slow independent oracle. Application branches and accelerators should be selected only after the core behavior is measurable.
