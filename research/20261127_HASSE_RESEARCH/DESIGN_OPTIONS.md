# Deferred Design Options

Design decisions in this file are intentionally **not selected**. The plans refer here rather than presenting one speculative branch as settled. The original conversation is [the source record](../20261127_HASSE_CONVERSATION.md).

## A. Literal representation and eligibility

### Symbol units

- **Bytes:** simple and compact; Unicode text may split characters.
- **Unicode scalar values:** character-oriented, but grapheme clusters and token semantics remain unresolved.
- **Tokens:** better aligned with language modeling; requires a tokenizer and tokenizer-version policy.
- **Domain symbols:** pixels, voxel/material IDs, chess pieces/actions; most suitable for application-specific branches.

### Fragment eligibility

- **Occurrence threshold:** retain fragments appearing at least \(k\) times.
- **Distinct-context threshold:** require diversity of external context, as proposed for the current graph.
- **Face closure:** for \(d\) dimensions, require diversity on each of \(2d\) neighboring faces.
- **Other formal closure:** choose a closure operator that can be defined independently of implementation.

These produce different node sets and complexity behavior; they cannot be silently interchanged.

## B. Geometry and empty cells

- Treat `EMPTY` as an ordinary symbol: exact equality, including background.
- Treat `EMPTY` as padding/out-of-domain: boundary-aware and distinct from a real empty cell.
- Treat a hole as a wildcard: matching semantics and masks are required.
- Support all three with tagged values: more expressive, but increases the state space.

Rotation/reflection invariance is also open. If enabled, transformed occurrence coordinates and materialization rules must be explicit.

## C. Abstraction model

- **Exact FCA path:** classes arise from identical formal incidence/context sets. Deterministic and testable, but may be too strict and can have a large lattice.
- **Weighted distributional path:** compare context vectors using Jaccard/cosine or another metric, then cluster. More tolerant, but thresholds, non-transitivity, and explanation become design concerns.
- **No abstraction initially:** retain literal graph and use it as an exact retrieval baseline.

Fuzzy similarity should not be represented as an ordinary Hasse edge unless a valid partial order is defined.

## D. Template and slot geometry

- **Fixed-size slot:** fills a predetermined spatial region; suitable for equal-sized objects.
- **Elastic/variable-length slot:** shifts following sequence offsets when a filler changes length; needs a segment/anchor coordinate model.
- **Arbitrary gap/skip pattern:** captures distant co-occurrence but greatly expands matching and induction choices.
- **Constrained gap:** a typed slot between anchors; more selective, but depends on a working class/constraint layer.

## E. Where bindings live

1. **Parent-to-child edge filter:** local narrowing of one slot; simple, but context-specific filters may repeat.
2. **Parent binding table:** stores valid joint rows where slots meet; straightforward semantics, but can duplicate tuples across templates.
3. **Shared relation node:** canonical n-ary relation reused by templates; reduces duplicate tuples but requires relation-to-template wiring and a definition of relation specialization.

These are distinct storage models. The conversation discusses all three; implementation must select one or define a rigorous translation among them.

## F. Graph semantics: one graph or typed layers

- **Single heterogeneous graph:** all structures are nodes with tagged edges (spatial containment, class specialization, relation membership). Requires relation-specific traversal rules.
- **Separate linked layers:** literal containment, concept lattice, relation database, and templates are separate but cross-reference nodes. Easier to state invariants; less visually unified.
- **One partial order:** only viable if all edge semantics are shown to form a compatible partial order. The conversation has not established this.

## G. Generation target

- **Exact retrieval/continuation:** rank observed continuations by counts, context length, or a calibrated probability model.
- **Standalone fragment generator:** compose overlapping fragments; requires backtracking/termination policy and quality evaluation.
- **Hybrid neural model:** use graph retrieval/provenance alongside a neural proposal or verifier. Requires interface, latency, quality, and attribution evaluation.

The claims of “zero hallucination,” “zero-compute” decoding, and guaranteed valid output are not acceptance criteria.

## H. 3D runtime target

- **SVO/SVDAG compiler:** power-of-two hierarchical partition; compare exact voxel/material output.
- **BVH/BLAS-TLAS or instancing:** reusable fragments become geometry/primitives and instances.
- **Brick map / 3D DDA:** fixed-size blocks plus coarse indexing.
- **Mesh/surface extraction:** rasterization-oriented output.
- **Direct Hasse traversal on GPU:** exploratory only; irregular pointer chasing and overlapping children may be a poor runtime fit.

Choose by measured target workload rather than assuming one export path dominates.

## I. Chess state and time

- Store successive full board states as a third dimension.
- Store move/action events and derive board states.
- Store local spatial motifs with a separate game-history/event index.

Whichever path is chosen must encode side to move, castling rights, en-passant availability, and any other state that affects legal moves. The graph should complement—not replace—a trusted legal move generator.
