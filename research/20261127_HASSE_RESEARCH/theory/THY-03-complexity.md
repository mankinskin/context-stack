# THY-03 — Enumeration, optimization and complexity claims

## Definition

(analysis) Distinguish (a) generating a specified set of retained nodes and their covers, (b) selecting a minimum-cost grammar/cover from candidates, and (c) counting all derivations represented by a DAG. These are different computational problems. Let `N` be total input symbols and `V,E` output nodes/occurrence edges; complexity must name both the selection predicate and representation.

## Argument

The optimization-versus-construction distinction is raised in [T4, L130–156](../../20261127_HASSE_CONVERSATION.md#L130) and [T5, L169–190](../../20261127_HASSE_CONVERSATION.md#L169).

1. (analysis) Hasse reduction of an explicitly known finite partial order is polynomial (test each candidate intermediate or use a DAG reduction algorithm). This says nothing about candidate discovery or output size.
2. (analysis) Smallest grammar and shortest common superstring are distinct optimization problems with known hardness; the conversation supplies no reduction from either to this graph's fixed selection rule. Set cover over intervals on a line is not unrestricted Set Cover (CLM-12–14).
3. (analysis) A compact DAG can encode many paths, but the set of all possible covers needs a derivation semantics; graph reachability alone does not establish a packed parse forest (CLM-06/15).
4. (analysis) For one text, classical suffix-tree internal-node bounds concern specific maximal-repeat/substring equivalence classes. M1 in the repo proves a vertex family for its own oracle predicate, while `a^n` shows repeated labels and may stress edges. Do not transfer a node bound to positional edge count without proof.
5. (analysis) In dD, the candidate-box count of a grid with side lengths `n_i` is `∏ n_i(n_i+1)/2`; this is an upper bound on enumerated boxes, not on retained vertices. The number of maximal child boxes is the width of a containment antichain and is not bounded by `2d` (CLM-18).

## Worked examples

(analysis) The counts below are direct calculations from the stated definitions.

| Task | Input | Output/decision | Complexity issue |
|---|---|---|---|
| Fixed graph reduction | Given nodes `a<ab<abc`, remove direct `a→abc` | One transitive shortcut removed | Polynomial in supplied graph size |
| Minimum grammar | Given string and grammar-size cost | Choose one compact rule set | Optimization objective absent from the Hasse construction |
| `a^n` | One run of n copies | Up to n distinct repeated labels | Θ(n) node family; edge count depends on chosen cover |
| 2D enumeration | 4×4 grid | 100 possible nonempty axis-aligned rectangles (`(4·5/2)^2`) | Brute force practical as oracle; scales multiplicatively by axes |
| 2D cover antichain | A 5×5 parent P with distinct symbols and five 3×3 corpus-root children at origins `(0,0),(2,0),(0,2),(2,2),(1,1)` | The four corner children cover P; the center child is an incomparable fifth | Five maximal children exceed `2d=4` |
| Packed parse forest | Grammar `S→SS | a`, input `aaa` | Two trees: `(a·a)·a` and `a·(a·a)`; a chart shares span nodes | A compact DAG can share derivations, but this Hasse graph needs an explicit derivation mapping to claim the same property |

(analysis) For finite sets of candidates, constructing an exact reference relation is safe; performance claims must separate candidate generation, edge reduction and derivation count.

## Relation to the implementation

- The positioned oracle's retained set and maximal-cover definition are explicit [plan §§3.1–3.2](../../../ngrams/agents/plans/20261118_PLAN_POSITIONED_COMPOSITION_ORACLE.md#L84-L97).
- The plan identifies a fixed frequency set and warns that omitted substrings are not direct vertices [tradeoff](../../../ngrams/agents/plans/20261118_PLAN_POSITIONED_COMPOSITION_ORACLE.md#L64-L78).
- M1 is referenced by the dissolution/stabilization proofs; inspect its theorem in [dissolution §3.6](../../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L1173-L1193). It does not prove a universal `2N−1` bound for user-defined contexts.

## Verdict

The distinction between construction and optimization is established (CLM-05); the quoted Set Cover reduction is incorrect, the SCS/smallest-grammar transfers are unproven, and dD numeric bounds require definitions and proof (CLM-09/12–18). Goals 02–05 measure rather than assume scaling.

## Used by

GOAL-01, GOAL-02, GOAL-03, GOAL-04, GOAL-05, GOAL-16.
