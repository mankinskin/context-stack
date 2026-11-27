# Plan 08 — Chess Pattern Features and Move Ranking

## Motivation

Chess is proposed as a domain where board geometry and game history may reveal recurring structures and tactical patterns. The graph could support interpretable retrieval or features, but it does not replace chess rules, legal move generation, or search.

## Proposed changes

1. Choose an encoding: sequence of full board states, board/action slices, or a separate event/history index.
2. Include all state needed to determine legal moves: side to move, castling rights, en-passant state, and other rule-relevant data.
3. Use a standard legal move generator as the authority for candidate moves.
4. Extract graph features for current positions and candidate successors; train or calibrate outcome/policy values without leaking results.
5. Compare graph features against a conventional baseline and optionally integrate them into a search engine.

## Dependencies

A validated 2D/3D indexing layer from [Plan 03](03-multidimensional-induction.md) is reusable but not strictly required for an initial position-sequence prototype. No language abstraction or voxel-rendering dependency.

## Acceptance tests

- Every generated move is accepted by an independent legal-move implementation; include castling, en passant, promotion, check, and checkmate cases.
- Round-trip encoded positions and histories exactly, including game metadata.
- Split data by game/source/time to prevent position overlap and outcome leakage.
- Evaluate policy accuracy, value calibration, Elo or match results against a fixed baseline, and tactical puzzle performance.
- Report contribution with graph features ablated; explanations must identify the actual matched training examples.

## Limit

Patterns correlated with wins are not necessarily causal or useful for move choice. “A motif occurs in winning games” is a feature hypothesis, not a guarantee of playing strength.
