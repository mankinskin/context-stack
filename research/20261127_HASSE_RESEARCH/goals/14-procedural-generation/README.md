# GOAL-14 — Procedural generation and WFC-like use

## 1. Motivation

The assistant suggests using overlap/border constraints for procedural voxel worlds [T10, L499–499](../../../20261127_HASSE_CONVERSATION.md#L499). Claim CLM-63; the proposal is separate from literal graph induction.

## 2. Current state in the repo

- **Exists:** exact positioned 1D graph and fixture oracle [trace model](../../../../context-trace/src/positioned/model/composition.rs#L26), [ngrams](../../../../ngrams/README.md#L66-L75).
- **Partial:** no dD tile compatibility or constraint solver.
- **New:** optional generator consuming dD fragments as tiles with explicit boundary compatibility and backtracking.

## 3. Concrete changes

**Common:** add compatibility signatures and a solver as an application layer after GOAL-04; never treat arbitrary overlap as legal adjacency.

1. Generate candidate placements with exact shared-face equality.
2. Propagate domains; detect empty domains and backtrack or report unsatisfiable.
3. Verify output against every boundary constraint and source-symbol alphabet.

## 4. Acceptance tests

- **GOAL-14/AT-1 — DEC-05/A:** input tiles `A=[[a,b],[c,d]]`, `B=[[b,e],[d,f]]` placed at offsets `(0,0)` and `(0,1)` produce exact 2×3 grid `a b e / c d f`. Lane: exhaustive small inputs.
- **GOAL-14/AT-2 — DEC-05/A:** tiles with mismatched shared edge are rejected; solver reports unsatisfiable for the only possible placement. Lane: exhaustive small inputs.

## 5. Dependencies

- **Dependencies:** GOAL-04, GOAL-05.
- **Open questions:** DEC-05, DEC-06, DEC-17.
