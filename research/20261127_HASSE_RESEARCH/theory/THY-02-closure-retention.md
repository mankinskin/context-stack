# THY-02 — Closure, contexts, periodic runs and dissolution

## Definition

For an occurrence of fragment `X`, define a context signature by the chosen immediate boundary data: left extension, right extension, or their ordered pair, with distinct start/end markers. A right-maximal repeat has at least two distinct right extensions; a two-sided maximal repeat has at least two distinct left and right extensions. These predicates are not definitionally identical at an arbitrary intermediate graph state. M1/M2 prove that at the oracle fixed point, for non-atom/non-input vertices, maximal-repeat membership is equivalent to at least two parent occurrences; inputs are exempt [M1](../../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L1173-L1193), [M2](../../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L296-L297), [G6](../../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L136-L150).

Let `occ(X)` be absolute occurrence positions in a corpus. If a strict superstring `Y` contains `X` at fixed offset `d` and `occ(X) = occ(Y)+d`, then every occurrence of `X` has the same extension supplied by `Y` on at least one side; this witnesses non-maximality under that side's extension criterion. Conversely, if all occurrences share one exact left (or right) extension, the extended substring `Y` has corresponding occurrence set equal after translating by one symbol, subject to boundaries and per-input sentinel definitions.

## Argument

1. The author requires “frequent” to mean at least two occurrences in distinct minimal contexts and explicitly gives `abc` as non-frequent in `abcabca`, `abca` as frequent [T6, L203–224](../../20261127_HASSE_CONVERSATION.md#L203).
2. (analysis) `abc` occurs at offsets 0 and 3. Left contexts are start-boundary and `c`; right contexts are both `a`. Hence full pairs differ, but the right extension is uniform. The assistant's “zero context diversity” claim is wrong if `context` means the full pair [T6, L213–213](../../20261127_HASSE_CONVERSATION.md#L213) (CLM-08).
3. (analysis) In `abcabca`, `abca` occurs at 0 and 3. Its right contexts are `b` and end, so it is right-maximal. This explains the user's intended dissolution with a fixed right extension for `abc`.
4. The dissolution plan proves oracle vertex selection via M1 and identifies G6 as an invariant of the committed graph, not the user's general natural-language notion of two distinct contexts [dissolution](../../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L136-L150). `settle` dissolves a staged composite with one parent occurrence and discards one with none [settle](../../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L201-L214).
5. Rule S′ is a sufficient permanence test: two fixed parent occurrences stabilize a staged node; it is not the vertex-selection rule and differs from `settle`'s ≤1-parent removal [S′](../../../context-read/agents/plans/20261126_PLAN_CHEAP_STABILIZATION.md#L97-L105).

## Worked examples

### `abcabca` occurrences and contexts

(analysis) The table computes each occurrence and its two immediate contexts from the string.

| Fragment | Occurrence starts | Left context | Right context | Fixed-offset superstring witness |
|---|---:|---|---|---|
| `abc` | 0, 3 | start, `c` | `a`, `a` | `abca` at offset 0 at both locations; `occ(abc)=occ(abca)+0` |
| `abca` | 0, 3 | start, `c` | `b`, end | none with one common right extension |

### Online dissolution linkage

The full per-symbol trace belongs with the induction algorithm in [THY-04](THY-04-online-dd-induction.md); the repo walkthrough and final graph remain the evidence for the staged dissolution rule.

### Periodic `a^n`

(analysis) For `aaaaaa`, explicit retained labels may include `a`, `aa`, `aaa`, `aaaa`, `aaaaa`, and input `aaaaaa`; each longer repeated prefix can create a chain of parent links. A run node `(base=a, min=1, max=6)` is a proposed compression view, not an ordinary substring node. Expanding it must recover each exact label and occurrence. This distinction keeps query equivalence testable.

## Relation to the implementation

- G6 and input exemption are in the [dissolution plan](../../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L136-L150); graph validation separately checks retention [context-trace](../../../context-trace/README.md#L68-L76).
- The current `settle` contract is exact for staged vertices and local parent counts [settle pseudocode](../../../context-read/agents/plans/20261125_PLAN_DISSOLUTION.md#L201-L214).
- Rule S′ is implemented as early stabilization optimization [plan index](../../../context-read/agents/plans/20261126_PLAN_CHEAP_STABILIZATION.md#L4).
- The v3 oracle retains corpus roots, atoms and frequency-selected tokens, not arbitrary closure classes [ngrams](../../../ngrams/README.md#L66-L75).

## Verdict

The fixed-offset criterion correctly witnesses a uniform one-sided extension under the stated occurrence-set assumptions; it is not identical to G6 or Rule S′. CLM-07–10, CLM-56. Use DEC-02 and DEC-03 before interpreting retention or adding run nodes.

## Used by

GOAL-01, GOAL-02, GOAL-04, GOAL-05, GOAL-06.
