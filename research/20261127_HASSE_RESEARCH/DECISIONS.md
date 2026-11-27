# Decision register

Options within each DEC answer the same question. Select paths only after the stated experiment. Claim IDs point to the sole audit in `CLAIMS.md`.

## DEC-01 — What is an input symbol?

**Question:** What unit does literal content and offset arithmetic use? Conversation: [T1, L1–20](../20261127_HASSE_CONVERSATION.md#L1), [T1, L29–29](../20261127_HASSE_CONVERSATION.md#L29), [T29, L1890–1910](../20261127_HASSE_CONVERSATION.md#L1890). Goals: GOAL-01/04/12/17. Claims: CLM-03, CLM-60.

- **DEC-01/A (Unicode scalar values):** Use `char`-like scalar atoms; offsets count scalars. Pros: matches ngrams v3's stated char offsets; simple text handling. Cons: grapheme clusters and token semantics are not captured.
- **DEC-01/B (bytes):** Use bytes and byte offsets. Pros: exact UTF-8 storage and efficient slicing. Cons: fragments can split codepoints and differ from v3 fixture semantics.
- **DEC-01/C (domain symbols/tokens):** Caller supplies discrete symbols, including words, moves or voxels. Pros: supports all domains. Cons: tokenization becomes a required external contract and corpus comparisons need normalization.
- **DEC-01/D (semantic atom layer over literal spans):** Keep the literal unit from /A, /B or /C and add caller-provided semantic atoms (VQ-VAE codes, clustered embedding IDs, tags) as a separate alphabet whose occurrences map reversibly to literal source spans (GOAL-17). Pros: fuzzy generalization without losing exact literal identity. Cons: a second graph and a versioned codebook to maintain; codes are lossy, so semantic matches never replace literal ones.

**Deciding experiment:** run 1D fixtures with ASCII, `é`, a combining sequence and emoji under scalar/byte/token modes; require exact round-trip and documented offset outputs. For /D, map every semantic occurrence back to its literal span and assert an empty literal graph diff (GOAL-17/AT-1–AT-2). **Dependencies:** none; decide before GOAL-01/04 and any oracle.

## DEC-02 — What selects a literal node?

**Question:** Which implementation contract selects vertices, given M1/M2 equivalence at the fixed point? The criteria are not semantically distinct when the author rule is formalized as left- and right-branching with unique input boundaries; differences remain for staged states and input exemptions. Conversation: [T6, L203–224](../20261127_HASSE_CONVERSATION.md#L203), [T8, L309–335](../20261127_HASSE_CONVERSATION.md#L309). Repo: [G6](../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L136-L150). Goals: GOAL-01/02/04. Claims: CLM-07–10, CLM-56.

- **DEC-02/A (explicit maximal-repeat selection):** Apply the author’s rule directly as the M1 predicate: ≥2 left and ≥2 right contexts with unique per-input boundaries. Pros: transparent corpus-level label test and direct oracle comparison. Cons: boundary/context calculation is a separate pass from online edits.
- **DEC-02/B (repo G6/settle contract):** Keep roots, atoms and the oracle-selected labels; during online read, G6 requires ≥2 parent occurrences for non-atom/non-input composites. M1/M2 make this equivalent to /A at the fixed point. Pros: reuses current reader and graph-local `settle`. Cons: input exemption and staged intermediate states remain distinct from the corpus-level predicate.
- **DEC-02/C (two separate predicates):** Retain all repo vertices but tag and evaluate the author's context-closed subset as a research view. Pros: preserves behavior and tests the distinction. Cons: duplicate labels/views and additional query semantics.

**Deciding experiment:** for all strings over `{a,b}` up to length 8 and small multi-input corpora, compute occurrence contexts, M1/M2 maximal repeats, oracle vertex set and G6; report counterexamples and exact overlap. **Dependencies:** DEC-01; DEC-03 periodic policy; GOAL-05 oracle.

## DEC-03 — How are periodic runs represented?

**Question:** Are `a^n` labels explicit or run-compressed? Conversation: [T6, L232–248](../20261127_HASSE_CONVERSATION.md#L232). Goals: GOAL-02/03. Claims: CLM-09/10.

- **DEC-03/A (explicit lengths):** Keep each selected `a^k` label and positioned cover. Pros: simple, query-compatible and exact. Cons: Θ(n) nodes and potentially many edges.
- **DEC-03/B (run family):** Store `(base, min, max, occurrence map)` as a compressed family. Pros: compresses periodic chains. Cons: changes node identity, containment and API output; needs a family-aware traversal.

**Deciding experiment:** for `a^n`, `(ab)^n`, `p^n t`, compare bytes, edges, lookup latency and exact occurrence expansion for n=1…10,000. **Dependencies:** DEC-02, GOAL-01; GOAL-03.

## DEC-04 — What is dD closure?

**Question:** Which face condition determines retained boxes? Conversation: [T7, L265–288](../20261127_HASSE_CONVERSATION.md#L265), [T8, L365–377](../20261127_HASSE_CONVERSATION.md#L365). Goals: GOAL-04/05. Claims: CLM-17/18/25/64.

- **DEC-04/A (all signed-face diversity):** Every one of `2d` immediate outer face contexts must vary across occurrences. Pros: direct lift of the proposed rule. Cons: potentially too strict; boundary labels and corner interaction need definition.
- **DEC-04/B (maximal box extensions):** Retain iff no common nonempty one-cell extension exists along any signed axis, comparing exact occurrence sets. Pros: operationally tests extendability. Cons: may differ from face-signature diversity and needs outside-boundary handling.
- **DEC-04/C (repo 1D criterion only):** Keep dD selection undecided and implement geometry/cover enumeration first. Pros: avoids asserting unproved closure. Cons: no dD `frequent` node set until later [T6, L203–204](../20261127_HASSE_CONVERSATION.md#L203).

**Deciding experiment:** enumerate all boxes in small binary grids, compare A/B, and test true counterexamples, boundary-only repeats and per-input sentinels. **Dependencies:** DEC-05, DEC-06, GOAL-05 oracle; selected path determines GOAL-04 order.

## DEC-05 — What does EMPTY mean?

**Question:** Is EMPTY data, padding, or wildcard? Conversation: [T7, L257–272](../20261127_HASSE_CONVERSATION.md#L257), [T10, L490–490](../20261127_HASSE_CONVERSATION.md#L490). Goals: GOAL-04/05/13. Claims: CLM-19/30/64.

- **DEC-05/A (ordinary symbol):** EMPTY matches only EMPTY. Pros: simple exact equality and stable hashes. Cons: padding may merge unrelated exterior spaces unless boundary context is separate.
- **DEC-05/B (out-of-domain padding):** Padding is outside the grid and not a symbol. Pros: clear geometric boundary. Cons: holes inside a shape require a distinct symbol; padded grids need shape masks.
- **DEC-05/C (wildcard):** EMPTY matches any cell under a mask relation. Pros: supports incomplete observations. Cons: matching ceases to be equality; equivalence, transitivity and canonicalization require redesign.

**Deciding experiment:** same 3×3 arrays with interior voids, exterior padding and different source extents; assert occurrence sets and face signatures. **Dependencies:** DEC-04 and oracle.

## DEC-06 — Are rotations/reflections equivalent?

**Question:** Is matching orientation-preserving or symmetry-invariant? Conversation: [T7, L300–307](../20261127_HASSE_CONVERSATION.md#L300), [T10, L505–505](../20261127_HASSE_CONVERSATION.md#L505). Goals: GOAL-04/13/15. Claims: CLM-28/29.

- **DEC-06/A (orientation-preserving):** Coordinates compare exactly. Pros: keeps offsets and occurrence inheritance simple. Cons: rotated motifs remain distinct.
- **DEC-06/B (explicit symmetry actions):** Store transform labels and canonical orbit representatives. Pros: shares rotated/reflected motifs. Cons: transforms change coordinates, edge wiring and boundary contexts.

**Deciding experiment:** asymmetric 2D and 3D motifs plus their rotations; verify exact transform map and reconstruction. **Dependencies:** DEC-04/05; voxel runtime DEC-17.

## DEC-07 — How are dD candidates discovered?

**Question:** Which sweep/probe schedule constructs the same final graph? Conversation: [T8, L323–351](../20261127_HASSE_CONVERSATION.md#L323), [T12, L591–605](../20261127_HASSE_CONVERSATION.md#L591). Goals: GOAL-04/16. Claims: CLM-22–24/26/65.

- **DEC-07/A (corner sweep):** Pareto-maximal boxes at each corner, then orthant postfix probes largest first. Pros: preserves author's online analogy. Cons: probe completeness and antichain size unproved.
- **DEC-07/B (axis-by-axis):** 1D induction over slices/IDs. Pros: reuses existing methods. Cons: can miss boxes whose maximality is coupled across axes.
- **DEC-07/C (offline/batched candidates):** Enumerate or batch exact candidate boxes, then apply deterministic graph edits. Pros: easy oracle comparison and parallel discovery. Cons: weak online latency and large candidate sets.

**Deciding experiment:** exhaustive all 2D grids up to 4×4 over two symbols; compare final node/occurrence/covers and work counts. **Dependencies:** DEC-04/05/06 and GOAL-05; GOAL-16 can prototype C independently.

## DEC-08 — What graph semantics do edges have?

**Question:** One mixed order or typed relations? Conversation: [T17, L899–907](../20261127_HASSE_CONVERSATION.md#L899), [T18, L974–1004](../20261127_HASSE_CONVERSATION.md#L974), [T24, L1362–1395](../20261127_HASSE_CONVERSATION.md#L1362). Goals: GOAL-06–09. Claims: CLM-42/43/48/49/54.

- **DEC-08/A (single unified partial order):** Spatial containment and specialization edges jointly define `≤`. Pros: one traversal/reduction API if a lawful order is proved. Cons: mixed paths can violate antisymmetry/transitivity and offsets do not apply to membership.
- **DEC-08/B (typed edge relations):** `SpatialContains(offset)`, `Specializes`, `Realizes(tuple)` retain separate contracts. Pros: truthful semantics and safe mixed queries. Cons: more traversals and per-relation indexes.
- **DEC-08/C (separate graph layers):** Literal graph remains unchanged; abstract layer references literal IDs. Pros: conforms to repo structural allowlist [binding rules](../../context-trace/README.md#L68-L76). Cons: cross-layer navigation needs explicit bridge API.

**Deciding experiment:** specify relation algebra; test transitivity, antisymmetry and mixed cycles on Berlin/Tokyo templates. **Dependencies:** DEC-02/10/11; default recommendation C.

## DEC-09 — What counts as an abstraction tier?

**Question:** Are tiers 0–3 first-class schema levels? Conversation: [T16, L774–789], [T16, L818–824](../20261127_HASSE_CONVERSATION.md#L818), [T17, L858–891](../20261127_HASSE_CONVERSATION.md#L858). Goals: GOAL-06/11. Claims: CLM-41/42.

- **DEC-09/A (tiers 0–3):** literal, class, relation/template, meta-schema/transformation. Pros: captures all proposals under a roadmap. Cons: higher tiers lack induction definitions.
- **DEC-09/B (literal + class + relation only):** defer meta-schemas and symmetry orbits. Pros: buildable test scope. Cons: postpone user's general hierarchy.

**Deciding experiment:** require each tier to have a canonical type, membership/instance relation, induction rule and finite oracle. **Dependencies:** DEC-08/10; GOAL-06 first.

## DEC-10 — How are abstract classes induced?

**Question:** Exact FCA or similarity grouping? Conversation: [T20, L1084–1112](../20261127_HASSE_CONVERSATION.md#L1084), [T21, L1120–1153](../20261127_HASSE_CONVERSATION.md#L1120). Goals: GOAL-07/10. Claims: CLM-44/46/51.

- **DEC-10/A (exact FCA):** Build classes from formal contexts, extents and intents; require closure. Pros: deterministic, auditable and oracle-friendly. Cons: concept count can be exponential; results depend on feature definition.
- **DEC-10/B (similarity clustering):** Weighted/thresholded context vectors. Pros: tolerates noisy, partial overlap. Cons: threshold-dependent and not a lattice without additional constraints.
- **DEC-10/C (FCA base + scored links):** Preserve exact concepts; store soft similarity as separate annotation. Pros: avoids conflating truth and proximity. Cons: two query channels.

**Deciding experiment:** hand incidence table for CITY/JAPANESE_CITY, compare exact closures and similarity clusters; count concepts and held-out substitutions. **Dependencies:** DEC-08/11; GOAL-05/07.

## DEC-11 — When are classes/templates induced?

**Question:** Online sweep or post-pass? Conversation: [T21, L1173–1185](../20261127_HASSE_CONVERSATION.md#L1173), [T22, L1244–1265](../20261127_HASSE_CONVERSATION.md#L1244). Goals: GOAL-07/08. Claims: CLM-39/47.

- **DEC-11/A (online):** update extents/templates during literal sweep. Pros: immediate query availability. Cons: changing contexts require retraction and complicate streaming retention.
- **DEC-11/B (post-pass):** build literals first, then derive abstractions. Pros: keeps base graph immutable and makes closure batches deterministic. Cons: latency and incremental update cost.

**Deciding experiment:** compare outputs under all input permutations and after append-only updates; measure retractions. **Dependencies:** DEC-02/10; recommended B for first prototype.

## DEC-12 — How do slots occupy space?

**Question:** Fixed-span holes or elastic anchors? Conversation: [T22, L1223–1238](../20261127_HASSE_CONVERSATION.md#L1223), [T19, L1036–1054](../20261127_HASSE_CONVERSATION.md#L1036). Goals: GOAL-06/08/09. Claims: CLM-50.

- **DEC-12/A (fixed geometry):** Slot has declared extent/shape and substitutions must match it. Pros: preserves exact spatial offsets. Cons: excludes variable-length Berlin/New York substitution.
- **DEC-12/B (elastic segments with anchors):** Offsets bind to segment boundaries; materialization computes concrete coordinates. Pros: supports variable-width fillers. Cons: overlap and cover calculations become binding-dependent.

**Deciding experiment:** template `Welcome to [CITY]!` with `Oslo` and `San Francisco`; assert exact emitted text, anchor positions and overlap consistency. **Dependencies:** DEC-01/05/08.

## DEC-13 — How is unary narrowing represented?

**Question:** Filter on an edge or direct class edge? Conversation: [T25, L1440–1460](../20261127_HASSE_CONVERSATION.md#L1440), [T23, L1287–1312](../20261127_HASSE_CONVERSATION.md#L1287). Goals: GOAL-07/08. Claims: CLM-45/49.

- **DEC-13/A (edge filter):** Parent→CITY carries a JAPANESE_CITY entry constraint. Pros: keeps general type target shared. Cons: filtering becomes path-state and edge identity matters.
- **DEC-13/B (direct subtype edge):** Parent points to JAPANESE_CITY. Pros: simple reachability. Cons: can duplicate context-specific constraints and may hide general type compatibility.

**Deciding experiment:** query broad and narrow templates; ensure Tokyo admitted and Berlin excluded only in Japan context. **Dependencies:** DEC-08/10/12.

## DEC-14 — Where do coupled bindings live?

**Question:** Parent table or shared relation node? Conversation: [T25, L1464–1499](../20261127_HASSE_CONVERSATION.md#L1464), [T26, L1510–1539], [T26, L1542–1557](../20261127_HASSE_CONVERSATION.md#L1542), [T30, L1980–1998](../20261127_HASSE_CONVERSATION.md#L1980). Goals: GOAL-09. Claims: CLM-52–54/63.

- **DEC-14/A (parent binding rows):** Each parent template stores observed tuples. Pros: local evaluation and easy first version. Cons: repeated tuples duplicated across templates.
- **DEC-14/B (shared k-ary relation node):** One canonical relation stores tuple facts; templates wire local slots to relation ports. Pros: deduplicates shared tuples and supports joins. Cons: relation identity/projections and arity must be explicit; pairwise decomposition is not generally lossless.
- **DEC-14/C (shared relation with parent-local references):** Relation stores facts; edges carry only a port map/filter. Pros: deduplicated and compositional. Cons: more complex query semantics.

**Deciding experiment:** same CITY_COUNTRY tuples used by three templates; ensure exactly two tuples stored once and reject Tokyo/Germany. Also test parity relations `R_even={000,011,101,110}` and `R_odd={001,010,100,111}`: all pairwise projections are `{00,01,10,11}`, while the ternary sets differ. **Dependencies:** DEC-08/10/12/13; GOAL-09.

## DEC-15 — Do explained literals dissolve?

**Question:** Keep or dissolve literal sentences explained by a template? Conversation: [T23, L1315–1343](../20261127_HASSE_CONVERSATION.md#L1315), [T27, L1620–1644](../20261127_HASSE_CONVERSATION.md#L1620). Repo: [inputs and G6](../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L136-L150). Goals: GOAL-06/08/12. Claims: CLM-56.

- **DEC-15/A (keep exact literals):** Literal/input vertices remain; template is an added analysis/generation layer. Pros: preserves repository retention and idiom evidence. Cons: more nodes.
- **DEC-15/B (dissolve by literal redundancy):** Remove literal only under exact structural coverage and independently preserved input identity. Pros: reduces duplicates. Cons: repo has no stored input mark; semantic idiom cannot be inferred from cover alone.
- **DEC-15/C (keep semantic exceptions only):** Requires a separately trained/curated idiom tag. Pros: explicit exception handling. Cons: annotation source and criterion are new.

**Deciding experiment:** compare `kick the ball` and `kick the bucket` with identical structural template but different documented contexts; no automatic semantic claim without data. **Dependencies:** DEC-02/08/11; repo default A.

## DEC-16 — What is the generation unit and role?

**Question:** Atom vs fragment; standalone vs hybrid. Conversation: [T14, L661–689](../20261127_HASSE_CONVERSATION.md#L661), [T1, L20–40](../20261127_HASSE_CONVERSATION.md#L20). Goals: GOAL-12. Claims: CLM-37/38/39/40.

- **DEC-16/A (atom-level standalone):** predict one symbol at a time from graph context. Pros: comparable likelihoods and simple constraint checks. Cons: exact matching sparsity and weaker coherence.
- **DEC-16/B (fragment-level standalone):** emit variable-length node spans. Pros: reuses stored phrases and exact provenance. Cons: overlaps can produce inconsistent or false composites.
- **DEC-16/C (hybrid retrieval/constraint layer):** graph proposes/evidences candidates; a language model/search layer handles global coherence. Pros: separates evidence from reasoning. Cons: needs a second model and calibrated combination.

**Deciding experiment:** held-out corpus generation; report token perplexity, provenance coverage, factuality, coherence and latency separately. **Dependencies:** DEC-10/12/14; GOAL-12.

## DEC-17 — What is the voxel runtime format?

**Question:** SVDAG, BVH/instances or brick map? Conversation: [T10, L474–480](../20261127_HASSE_CONVERSATION.md#L474), [T10, L486–499](../20261127_HASSE_CONVERSATION.md#L486), [T11, L520–550](../20261127_HASSE_CONVERSATION.md#L520). Goals: GOAL-13/14. Claims: CLM-28–32.

- **DEC-17/A (SVO/SVDAG):** compile to aligned octree nodes. Pros: compact regular traversal and known child-mask layout. Cons: arbitrary-size overlapping boxes need partition/encoding.
- **DEC-17/B (instances/BVH):** compile reusable fragments to instances and acceleration structures. Pros: supports arbitrary placements. Cons: per-instance and intersection overhead.
- **DEC-17/C (brick atlas):** pack non-overlapping bricks with coarse grid and DDA. Pros: predictable local memory. Cons: brick boundaries and atlas fragmentation.

**Deciding experiment:** same voxel scenes, identical lossless materials, compare bytes/voxel, build time, ray throughput and error. **Dependencies:** DEC-05/06; GOAL-04/13. No format is assumed faster.

## DEC-18 — How is chess encoded?

**Question:** Board states as 8×8×time or action-annotated histories? Conversation: [T13, L612–636](../20261127_HASSE_CONVERSATION.md#L612). Goals: GOAL-15. Claims: CLM-36.

- **DEC-18/A (board-volume):** each time slice is piece/EMPTY cells. Pros: matches dD literal model. Cons: loses side-to-move, castling, en-passant and move legality unless added.
- **DEC-18/B (state+action symbols):** encode full game state and transition/move. Pros: preserves rule-relevant state. Cons: larger alphabet and less local geometry.
- **DEC-18/C (board motifs + legal engine):** use graph only as feature retrieval; standard chess library owns legality/search. Pros: clear boundary of responsibility. Cons: not a standalone chess model.

**Deciding experiment:** encode a minimal pair of identical boards differing only in castling rights and show distinct legal moves. **Dependencies:** DEC-01/04/06; GOAL-15.

## DEC-19 — What is the GPU scope?

**Question:** Offload what, and retain which serial state? Conversation: [T12, L559–580], [T12, L591–605](../20261127_HASSE_CONVERSATION.md#L591). Goals: GOAL-04/16. Claims: CLM-21/24/33–35/65/66.

- **DEC-19/A (GPU candidate discovery only):** hashes/filter candidates on GPU, verify exact matches and mutate graph on CPU. Pros: preserves deterministic online edits; parallelizes regular work. Cons: PCIe transfer and candidate explosion may dominate.
- **DEC-19/B (CPU parallel batches):** parallelize independent candidates on CPU. Pros: simpler debugging and transfer-free. Cons: less dense throughput.
- **DEC-19/C (no accelerator until profile):** optimize current Rust path first. Pros: avoids speculative complexity. Cons: defers GPU experiment.

**Deciding experiment:** profiles on the exact same candidate set; compare throughput, peak memory, collision rechecks, transfer and final canonical hash. **Dependencies:** GOAL-04/05 and DEC-07; default C then A only if profiling supports it.

## Towards one coherent design

Take decisions in dependency order: DEC-01/C (domain symbols); DEC-02/C (two separate predicates); DEC-03/A (explicit lengths); DEC-04/C (repo 1D criterion only); DEC-05/A (EMPTY is an ordinary symbol); DEC-06/A (orientation-preserving); DEC-07/C (offline/batched candidates); DEC-08/C (separate graph layers); DEC-10/A (exact FCA); DEC-11/B (post-pass); DEC-12/A (fixed geometry); DEC-13/B (direct subtype edge); DEC-14/C (shared relation with parent-local references); DEC-15/A (keep exact literals); DEC-16/C (hybrid retrieval/constraint layer); DEC-17/A (SVO/SVDAG), DEC-17/B (instances/BVH), or DEC-17/C (brick atlas), selected after benchmark; DEC-18/C (board motifs with legal engine); and DEC-19/C (no accelerator until profile), with DEC-19/A (GPU candidate discovery only) considered only if the measured profile warrants it.

- **Combination 1 — faithful exact core:** DEC-01/C (domain symbols), DEC-02/C (two separate predicates), DEC-03/A (explicit lengths), DEC-04/C (repo 1D criterion only), DEC-05/A (EMPTY is an ordinary symbol), DEC-06/A (orientation-preserving), DEC-07/C (offline/batched candidates), DEC-08/C (separate graph layers), DEC-10/A (exact FCA), DEC-11/B (post-pass), DEC-12/A (fixed geometry), DEC-13/B (direct subtype edge), DEC-14/C (shared relation with parent-local references), and DEC-15/A (keep exact literals). Enables a tested literal graph plus post-pass exact classes and typed relation joins without changing existing graph storage.
- **Combination 2 — measured applications:** add DEC-16/C (hybrid retrieval/constraint layer), DEC-17/B (instances/BVH) as the first voxel compiler experiment, DEC-18/C (board motifs plus legal engine), and DEC-19/C (no accelerator until profile). This produces testable retrieval, rendering and legal-move features without assuming a GPU win; DEC-17/A (SVO/SVDAG) or DEC-17/C (brick atlas) may replace the runtime only if the byte/throughput benchmark selects it, and DEC-19/A only if profiling supports candidate offload. Applications stay independently droppable.

Any future single-order design requires a proof of antisymmetry/transitivity under mixed spatial and specialization paths before changing DEC-08/C.
