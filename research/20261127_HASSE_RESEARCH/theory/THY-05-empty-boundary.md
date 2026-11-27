# THY-05 — dD face closure and EMPTY semantics

## Definition

A dD fragment is a labeled hyperrectangle with shape `s∈N^d`, occurrence origin `p`, and per-axis bounds. A signed face context is the adjacent one-cell-thick hyperrectangle on one of `2d` sides, or a boundary value when no such cell exists. A proposed closure rule retains a fragment only when each signed face has at least two distinct context signatures over its occurrences; this is a design option, not an established generalization [T7, L259–262](../../20261127_HASSE_CONVERSATION.md#L265).

EMPTY must have one declared interpretation: ordinary symbol, outside padding, or wildcard. Outside boundary is not automatically equivalent to an in-grid EMPTY cell.

## Argument

1. (analysis) Equality-matching EMPTY as an ordinary symbol is the simplest exact model (CLM-19), but requires a separate boundary token to avoid conflating geometry with data.
2. (analysis) A wildcard changes equality into compatibility, which need not be transitive; it changes hashing, deduplication and occurrence sets.
3. (analysis) Test each signed face independently. A composite `boundary shell` can hide a one-axis extension; conversely face diversity alone does not prove no larger extension under every dD closure rule.
4. (analysis) The T29 oracle sketch tests face slices but uses `None` for boundary, so distinct inputs or occurrence-specific boundaries can be conflated. CLM-64 identifies this unresolved detail.

## Worked examples

(analysis) Use two 3×2 grids (rows separated by `/`): `G1=aaEMPTY/aab` and `G2=aab/aaEMPTY`. In both, the 2×2 box `F=aa/aa` occurs at `(0,0)`; its signed x-boundary on the negative side is outside the grid, and its y-boundaries are also outside. The positive x faces are `[EMPTY,b]` and `[b,EMPTY]`, respectively.

| Signed face | G1 context | G2 context | Distinct? |
|---|---|---|---|
| negative x | `B(G1,−x)` | `B(G2,−x)` | yes, input IDs differ |
| positive x | `[EMPTY,b]` | `[b,EMPTY]` | yes, exact slices differ |
| negative y | `B(G1,−y)` | `B(G2,−y)` | yes, input IDs differ |
| positive y | `B(G1,+y)` | `B(G2,+y)` | yes, input IDs differ |

(analysis) With per-input boundary markers, every face varies and the proposed signed-face rule retains `F`; replacing all boundaries by one `None` collapses each boundary pair and incorrectly rejects it. A wildcard EMPTY would further match `EMPTY` to `b`, changing the positive-face comparison. These are explicit oracle expectations, not general claims about all dD closure definitions.

## Relation to the implementation

- Existing v3 oracle is 1D Unicode scalar strings with char offsets; empty corpora/texts are rejected [ngrams input](../../../ngrams/README.md#L38-L39), while empty/single-character API contracts are tested directly [read fixtures](../../../context-read/README.md#L121-L123).
- There is no dD grid model, EMPTY cell, or face-closure module in current crates.
- Proposed layouts belong in a new extension, not `context-trace`'s literal vertex shape, which currently has positioned 1D composition [context-trace](../../../context-trace/src/positioned/model/composition.rs#L26).

## Verdict

The signed-face rule is plausible but unproven; EMPTY-as-symbol is an implementable first path but not universally correct. Claims CLM-19, CLM-25, CLM-30 and CLM-64. DEC-04/05 gate dD implementation.

## Used by

GOAL-04, GOAL-05, GOAL-13, GOAL-15, GOAL-17.
