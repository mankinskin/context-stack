# Plan 01 — Formal Specification and Offline Oracle

## Motivation

The conversation proposes correctness-sensitive behavior—context closure, overlap covers, staged dissolution, FCA concepts, tuple relations, and multidimensional containment—but leaves some terms informal. A slow independent oracle makes later optimizations testable and exposes ambiguity before it becomes encoded in the online algorithm.

## Proposed changes

1. Specify the exact input alphabet and corpus/document boundaries.
2. Define a fragment’s value, occurrence identity, offset, and shape.
3. Define containment and distinguish node-level containment from each occurrence offset.
4. Define the eligibility/closure rule, including how corpus boundaries and `EMPTY` are represented.
5. Define the cover-edge relation and the conditions for reconstruction and context reachability.
6. Implement brute-force enumeration for small 1D corpora; add independent 2D and FCA/relation oracle layers only when their semantics are fixed.
7. Serialize a canonical graph signature that includes node content, shape, edge kind, offset/port mapping, and occurrence data relevant to equality.

Do not treat the conversation’s Rust snippets as drop-in code; they are proposals and include incomplete pseudocode.

## Dependencies

None. This is the prerequisite for [the literal graph](02-literal-dag.md), [multidimensional induction](03-multidimensional-induction.md), and all extensions.

## Acceptance tests

- Hand-worked cases: a single atom, unique fragment, `abcabca`, `ababa`, and a periodic run such as `aaaaa`.
- Exhaustively enumerate all strings over a small alphabet up to a small length; independently verify expected nodes, occurrences, offsets, reachability, and cover edges.
- For any corpus permutation-invariance claim, permute document/input order and compare canonical outputs; retain corpus identity if the intended model is order-sensitive.
- Reconstruct each source item from root/cover data under the defined reconstruction procedure.
- Verify that two occurrences of the same child at different offsets remain distinguishable.
- Ensure oracle code does not call the online algorithm’s helpers for the behavior it is intended to validate.

## Open decisions

Use [DESIGN_OPTIONS.md](../DESIGN_OPTIONS.md) for symbol units, closure criterion, boundary values, and whether abstraction is included in the oracle. Add features one at a time; a monolithic “all-feature” oracle would be difficult to trust.
