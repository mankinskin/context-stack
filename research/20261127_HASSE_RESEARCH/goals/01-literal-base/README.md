# GOAL-01 — Literal 1D positioned graph contract

## 1. Motivation

The author wants an exact containment DAG with all maximal child occurrences and context traversal [T1, L1–20](../../../20261127_HASSE_CONVERSATION.md#L1), plus a specific online largest-match/postfix/staging workflow [T8, L309–311](../../../20261127_HASSE_CONVERSATION.md#L309). Supporting claims are CLM-01–07/69–70; see THY-01/02/03.

## 2. Current state in the repo

- **Exists:** positioned vertices/compositions and parent occurrences in [`vertex.rs`](../../../../context-trace/src/positioned/model/vertex.rs#L39-L47) and [`composition.rs`](../../../../context-trace/src/positioned/model/composition.rs#L26); search in [`context-search`](../../../../context-search/README.md#L27-L44); `GraphEdit` and insertion in [`context-insert`](../../../../context-insert/README.md#L17-L26); reader/stage in [`context-read`](../../../../context-read/README.md#L21-L32); v3 oracle in [`ngrams`](../../../../ngrams/README.md#L66-L75).
- **Partial:** v3 stores only roots, atoms and oracle-selected tokens; author “two minimal contexts” maps to M1/M2 maximal repeats only after defining separate left/right context sets [T6, L203–204](../../../20261127_HASSE_CONVERSATION.md#L203); G6 is equivalent for non-atom/non-input vertices at the oracle fixed point, while inputs are exempt [G6](../../../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L136-L150).
- **New:** an explicit written mapping between the author's frequency rule, M1/M2 maximal repeats, G6, `settle`, and Rule S′; no replacement of active implementation.

## 3. Concrete changes

**Common:** document production fields/invariants without changing graph storage: `PositionedGraph` owns dense vertices, atom index and generation; `PositionedVertex` contains index/key/width/node/parent offsets; `Composition` stores sorted `(offset, child)` occurrences. See [graph fields](../../../../context-trace/src/positioned/committed/graph.rs#L61-L67), [vertex fields](../../../../context-trace/src/positioned/model/vertex.rs#L39-L47) and [composition](../../../../context-trace/src/positioned/model/composition.rs#L26), [cover type](../../../../context-trace/src/positioned/model/composition.rs#L114).

**DEC-02/C (separate predicates):**

```rust
struct PositionedGraph<G> { vertices: Vec<PositionedVertex<G>>,
    atoms: HashMap<AtomOf<G>, VertexIndex>, generation: u64 }
enum VertexNode<A, I> { Atom(A), Composite(Composition<I>) }
struct PositionedVertex<G> { index: VertexIndex, key: VertexKey, width: TokenWidth,
    node: VertexNode<AtomOf<G>, CommittedIndex>,
    parents: BTreeMap<VertexIndex, BTreeSet<AtomPosition>> }
struct Occurrence<I> { offset: AtomPosition, child: Token<I> }
struct Composition<I>(Vec<Occurrence<I>>)
struct Token<I> { index: I, width: TokenWidth }
struct ContextSignature { left: BoundaryOrSymbol, right: BoundaryOrSymbol }
enum BoundaryOrSymbol { Start(InputId), End(InputId), Symbol(Symbol) }
struct RetentionReport { repo_g6: bool, author_context_rule: bool,
    left_contexts: BTreeSet<BoundaryOrSymbol>, right_contexts: BTreeSet<BoundaryOrSymbol> }
type Symbol = char;
type AtomPosition = usize;
type InputId = usize;
```

1. Keep repo output canonical and compute author's criterion only in an analysis report.
2. For each substring, enumerate all occurrences and distinct left/right context signatures, including distinct input boundaries.
3. Independently validate maximal positioned covers (no duplicate/contained occurrence; full coverage).
4. Compare the selected set with M1/M2 and G6; record smallest counterexamples instead of merging definitions.
5. Keep reads/inserts behind existing layers: trace < search < insert < read; public commands through context-api.

**Invariants (common / DEC-02/C):** G1 unique content; G2 complete maximal composition; G3 reciprocal parent links; G4 overlap closure; G5 unique minimal host [insert plan](../../../../context-read/agents/plans/20261122_PLAN_POSITIONED_INSERT.md#L96-L100). G6 is a retention check on committed non-atom/non-input vertices, not a field. Input roots are explicitly exempt.

**Algorithm (common / DEC-02/C):** 1. Search for the longest match and retain its `Response`. 2. Insert only from that search response. 3. Update root/composition through `GraphEdit`. 4. Settle staged low-parent-count vertices after every reader step. 5. Compare each completed read with ngrams v3.

**Mutation boundary (common):** positioned search returns a `Response`; `insert_match` consumes that response and never searches. `GraphEdit` owns writes, the reader is the only public read path, and context-api is the tool boundary. Inputs are exempt from G6 by identity of the staged root; no persistent input mark is introduced.

## 4. Acceptance tests

- **GOAL-01/AT-1 — common:** corpus `abcabca`; `abc` occurrences are `(0,0),(0,3)`, both right symbols `a`, left contexts `START(input0),c`; `abca` occurs at 0,3 with right contexts `b,END(input0)`. Assert author and repo predicates are reported separately.
- **GOAL-01/AT-2 — common:** `ababa`; expected root covers `aba@0,aba@2`; overlap at atom offset 2 is preserved; no direct `a` edge when `a` is contained in retained `aba`. Lane: ngrams oracle and v3 fixtures.
- **GOAL-01/AT-3 — DEC-02/C:** inputs `xax` and `yay`; `a` occurs at `(input0,1)` with context `(x,x)` and `(input1,1)` with `(y,y)`. Assert exact two signatures and two distinct input IDs. Lane: exhaustive small inputs.
- **GOAL-01/AT-4 — common:** `Composition::new([a@0,ab@0])` returns `Contained`, not a valid composition. Lane: v3 structural validator.

## 5. Dependencies

- **Dependencies:** none for the baseline; GOAL-05 enables extended exhaustive context comparison.
- **Open questions:** DEC-01, DEC-02, DEC-03.
