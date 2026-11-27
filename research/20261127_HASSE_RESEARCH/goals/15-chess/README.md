# GOAL-15 — Chess pattern evaluation

## 1. Motivation

The author asks whether 8×8×time fragments could curate winning moves [T13, L610–635](../../../20261127_HASSE_CONVERSATION.md#L610). The assistant's strength statements are unsupported (CLM-36); see THY-10.

## 2. Current state in the repo

- **Exists:** no chess schema is listed in the [repository map](../../../../README.md#L7-L21); no 2D/time model is present in the positioned [trace model](../../../../context-trace/src/positioned/model/vertex.rs#L39-L47).
- **Partial:** GOAL-04 would supply dD literal boxes, but not chess rules.
- **New:** domain encoding and pattern evaluator behind an external legal move generator/search; no claim of standalone strength.

## 3. Concrete changes

**Common:** keep game state features (side to move, castling, en-passant, clocks) separate from board cells. Candidate moves must be legal under a standard rules engine. Train/evaluate on held-out games.

**DEC-18/C:** use Hasse matches as features; score legal moves with support and outcome statistics, then compare to uniform/legal and conventional baselines.

## 4. Acceptance tests

- **GOAL-15/AT-1 — DEC-18/C:** FENs `r3k2r/8/8/8/8/8/8/R3K2R w KQkq - 0 1` and `r3k2r/8/8/8/8/8/8/R3K2R w - - 0 1` differ only in castling rights; `O-O` is legal in the first and absent in the second. Graph feature matching alone must not merge full game states. Lane: application acceptance.
- **GOAL-15/AT-2 — DEC-18/C:** for FEN `4r2k/8/8/8/8/8/4R3/4K3 w - - 0 1`, every returned move is in a standard legal move set and `Ra2` is absent because the rook on e2 is pinned to the king on e1. Lane: application acceptance.
- **GOAL-15/AT-3 — DEC-18/C:** report held-out win/draw/loss, calibration and legality separately; test harness rejects report if any metric is missing. Lane: benchmark.

## 5. Dependencies

- **Dependencies:** GOAL-04, GOAL-05; GOAL-10 optional.
- **Open questions:** DEC-01, DEC-06, DEC-18.
