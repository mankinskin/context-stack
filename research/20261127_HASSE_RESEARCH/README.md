# Hasse research package

## Purpose and reading guide

This package extracts the author's research agenda and reusable theory from the 30-turn conversation. Read `CONVERSATION_MAP.md` for provenance, `CLAIMS.md` for the one-time audit of assistant claims, `theory/` for concepts and worked examples, then each goal's `README.md` for implementable scope and acceptance tests. `DECISIONS.md` records unresolved choices; `IMPLEMENTATION_ORDER.md` gives a gated dependency order. IDs are the stable cross-reference vocabulary.

## Repository architecture constraints

Preserve trace < search < insert < read [crate layering](../../README.md#L46); `context_read::read` is the reader interface [reader](../../context-read/README.md#L10-L12). Only insert/read mutate the graph; `insert_match` consumes a search `Response` and never searches itself [insert contract](../../context-insert/README.md#L17-L26), while tools enter through context-api [tool boundary](../../context-api/README.md#L3-L8). The reader has no stored input mark [G6/input rules](../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L136-L150), and the active graph model has no schema-version field [graph fields](../../context-trace/src/positioned/committed/graph.rs#L61-L67); interchange format versions are separate [v3 format](../../ngrams/README.md#L45-L68).

The repository is not a blank slate: the positioned 1D literal graph, oracle, search, insertion, staged read and retention work are already implemented. See the [crate map](../../README.md#L13-L16), [positioned graph contract](../../context-trace/README.md#L33-L48), [reader and G6 notes](../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L136-L150), and [v3 oracle](../../ngrams/README.md#L66-L75). At the oracle fixed point the author’s left/right context criterion maps to M1/M2; online staging and Rule S′ are implementation mechanisms. See THY-02 and CLM-07–CLM-13.

## Goal overview

| ID | Outcome | Main claims | Repo status | Dependency depth | Link |
|---|---|---|---|---:|---|
| GOAL-01 | Preserve/document the literal 1D positioned graph contract | CLM-01–07, CLM-69–70 | Exists; additional formal alignment | 0 | [literal base](goals/01-literal-base/README.md) |
| GOAL-02 | Model periodic runs compactly | CLM-08–10/68 | Partial: `a^n` currently keeps linear nodes | 1 | [periodic runs](goals/02-periodic-runs/README.md) |
| GOAL-03 | Compare against CDAWG/suffix structures | CLM-05, CLM-11–16 | New benchmark study | 1 | [benchmarking](goals/03-benchmarking/README.md) |
| GOAL-04 | Induce 2D then 3D literal fragments | CLM-17–20/64 | New | 2 | [dD induction](goals/04-dd-induction/README.md) |
| GOAL-05 | Build a trustworthy small-input oracle, correcting and porting the supplied Rust oracle sketch | CLM-25/57–62/64 | Partial: 1D oracle exists; dD/FCA oracle new | 2 | [oracle](goals/05-oracle/README.md) |
| GOAL-06 | Unify literal, abstract, template and relation node forms | CLM-42–49/55 | New; literal embeds as zero-slot base case | 3 | [unified node](goals/06-unified-node/README.md) |
| GOAL-07 | Induce exact and optionally soft classes | CLM-39–40/44–46/51 | New | 4 | [classes](goals/07-classes/README.md) |
| GOAL-08 | Add typed gapped templates and long-range bindings | CLM-39–40/50 | New | 4 | [templates](goals/08-templates/README.md) |
| GOAL-09 | Represent shared multi-slot relations and port wiring | CLM-41–43/52–54 | New | 5 | [relations](goals/09-relations/README.md) |
| GOAL-10 | Experiment with inside/outside distributional semantics | CLM-39–40/44–46/51 | New | 5 | [distributional semantics](goals/10-distributional/README.md) |
| GOAL-11 | Investigate tier-2/3 schemas and transformation/symmetry orbits | CLM-41–42/47–49 | New research | 6 | [higher tiers](goals/11-higher-tiers/README.md) |
| GOAL-12 | Test provenance-aware text generation and hybrid decoding | CLM-37–40/67 | New | 6 | [text generation](goals/12-text-generation/README.md) |
| GOAL-13 | Compile dD structure for voxel compression/rendering | CLM-28–32 | New | 3 | [voxel rendering](goals/13-voxel-rendering/README.md) |
| GOAL-14 | Explore procedural generation/WFC-like use | CLM-63 | New | 4 | [procedural generation](goals/14-procedural-generation/README.md) |
| GOAL-15 | Evaluate a chess-specific representation | CLM-36 | New; separate domain encoding | 3 | [chess](goals/15-chess/README.md) |
| GOAL-16 | Parallelize candidate discovery; measure GPU value | CLM-21/24/33–35/65–66 | New research, not a promised speedup | 3 | [parallel induction](goals/16-parallel-induction/README.md) |
| GOAL-17 | Add semantic atoms (VQ codes, clustered embedding IDs) as a reversible layer over literal spans (DEC-01/D) | — | New sidecar; literal atoms stay Unicode scalars | 1 | [semantic atoms](goals/17-semantic-atoms/README.md) |

## Argument map by goal cluster

### Literal graph and formal complexity

The author wants an explicit positional containment graph with all maximal child occurrences, rather than one parse [T1, L1–1](../20261127_HASSE_CONVERSATION.md#L1), and asks what NP-hardness means for such an induction process [T5, L167–167](../20261127_HASSE_CONVERSATION.md#L167). (analysis) The poset/transitive-reduction claim is sound for content after equal strings are identified; offsets label occurrence embeddings rather than new order elements (THY-01, CLM-01–02).

(analysis) Constructing the graph is distinct from selecting a minimum grammar or cover. The Set-Cover/SCS transfers are overbroad or incorrect (CLM-04, CLM-12–14); parse-forest and node bounds have separate qualifications (CLM-05/09/15/16). The repo's v3 graph has exact positioned covers and a canonical oracle [v3 composition](../../ngrams/README.md#L66-L75); M1/M2 align its fixed-point maximal-repeat selection with the author's rule after left/right contexts and per-input boundaries are formalized [M1](../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L1173-L1193), [M2](../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L296-L297).

### Online induction and dD generalization

The author's staged, largest-match/postfix, pull-out and dissolution process is a required target [T8, L309–311](../20261127_HASSE_CONVERSATION.md#L309), and corresponds to parts of the repo reader/dissolution work. (analysis) In `abcabca`, `abc` occurs at offsets 0 and 3, both followed by `a`; `abca` occurs at 0 and 3 with right contexts `b` and end. The fixed-offset equality criterion explains why `abc` is not right-maximal; M1/M2 make this predicate equivalent to G6 at the oracle fixed point, while `settle` and Rule S′ are online mechanisms, not alternate selection definitions (THY-02, CLM-07–10/69).

(analysis) Pareto frontiers, orthant probes, 2d-face closure and dD bounds remain proposals requiring exhaustive small-grid comparison (THY-04/05, CLM-17–20/22–26/64). The current repository has no dD grid implementation [positioned model](../../context-trace/README.md#L33-L48).

### Unified representation and abstraction

The user threads converge on inside/outside, AND/OR, boundary/interface, slots, ports and coupled relations [T17, L834–861](../20261127_HASSE_CONVERSATION.md#L834), [T18, L917–944](../20261127_HASSE_CONVERSATION.md#L917), [T26, L1507–1539](../20261127_HASSE_CONVERSATION.md#L1507). (analysis) They do not prove spatial containment and specialization form one partial order; keep the edge relations typed until antisymmetry and transitivity of mixed paths are proved (THY-06–09, CLM-42–49).

(analysis) FCA gives exact closure only relative to a declared incidence table; distributional similarity is a separate weighted model. Shared k-ary relation nodes can deduplicate bindings, but pairwise projections may lose correlations (GOAL-07/09, CLM-44–46/51–54).

The early suggestion to build the DAG over semantic atoms such as VQ-VAE codes or clustered embedding IDs [T1, L29–29](../20261127_HASSE_CONVERSATION.md#L29) is a choice of atom alphabet (DEC-01), not a higher tier. (analysis) Codes are lossy, so GOAL-17 keeps them as a separate layer that maps back to literal spans and never replaces literal identity.

### Applications and execution

Text generation, voxel rendering, procedural generation, chess and GPU induction branch from the literal/dD base [T1, L1–1](../20261127_HASSE_CONVERSATION.md#L1), [T10, L465–465](../20261127_HASSE_CONVERSATION.md#L465), [T12, L555–555](../20261127_HASSE_CONVERSATION.md#L555), [T13, L610–610](../20261127_HASSE_CONVERSATION.md#L610). (analysis) They are separate experiments; success in one does not validate the others.

(analysis) Provenance is not truthfulness: arbitrary overlap stitching can create false statements (CLM-37/38/67). SVDAG/BVH/brick-map conversions, chess scoring, WFC-like generation and GPU performance all need end-to-end measurements or domain constraints (CLM-21/28–38/63/65–66).

## Outcomes

- GOAL-01 yields a reproducible 1D query model: enumerate occurrences and contexts, reconstruct positioned maximal covers, validate retention, and compare online reads with oracle snapshots.
- GOAL-02 yields compact run nodes or a proven reason not to compress them; GOAL-03 yields memory/time/query curves against suffix structures on identical corpora.
- GOAL-04/05 yield exact 2D/3D boxes, occurrence coordinates, Pareto covers and per-prefix online-vs-offline comparisons, with explicit EMPTY and boundary behavior; GOAL-05 also replaces the conversation's Rust oracle sketch with a corrected, bounds-checked reference.
- GOAL-06–09 yield classes and templates that answer typed substitution and coupled-binding queries without duplicating tuples; edge provenance and port wiring make valid assignments inspectable.
- GOAL-10/11 yield auditable distributions and optional higher-order schema/symmetry hypotheses, kept distinct from exact literal facts.
- GOAL-17 yields a semantic-code graph whose every occurrence expands to an exact literal source span, with an unchanged literal graph.
- GOAL-12 offers corpus-grounded continuations with source paths and measurable coherence; it does not promise zero hallucination.
- GOAL-13/14 output a tested runtime voxel format or procedural samples from constraints; GOAL-15 proposes legal chess moves scored by empirical patterns and a conventional legal-move/search layer.
- GOAL-16 reports candidate throughput, transfer and graph-merge costs against CPU baselines; no GPU benefit is assumed.
- Combined GOAL-01/04/05 yields an API that returns exact occurrence coordinates, maximal covers and per-prefix graph snapshots for strings and rectangular grids.
- Combined GOAL-06–10 yields typed template filling and k-ary joins with evidence paths; an optional generation or runtime branch can consume those results without modifying literal vertices.

The coherent path recommended in `DECISIONS.md` builds on the current literal graph, validates periodic/context semantics, then implements dD oracle before dD online induction. Abstraction is a post-pass with typed edges and shared relation nodes; applications remain droppable branches.
