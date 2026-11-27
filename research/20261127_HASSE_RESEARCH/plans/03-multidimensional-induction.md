# Plan 03 — Multidimensional Fragment Induction

## Motivation

The conversation extends strings to discrete grids and volumes for image/voxel patterns and chess boards over time. A dimension-generic shape/offset representation is attractive, but incomparable maximal boxes and face-boundary semantics make this a new correctness problem, not a mechanical type conversion.

## Proposed changes

1. Generalize shape and offset to dimension-length coordinate vectors.
2. Define exact axis-aligned box containment, slicing, cell indexing, and reconstruction.
3. Define what a neighboring face contains at an input boundary and how `EMPTY` differs from padding or wildcard.
4. Implement a brute-force 2D oracle enumerating all subrectangles and occurrences.
5. Adapt candidate discovery to retain the complete Pareto frontier of incomparable maximal matches at a corner.
6. Generalize overlap probing to boundary subrectangles and staged-node dissolution only after the oracle specifies the expected graph.
7. Add 3D only after the 2D path is correct.

## Dependencies

[Plan 01](01-oracle-and-formal-spec.md) and [Plan 02](02-literal-dag.md). Rendering and chess plans can build on validated geometry but have additional domain-specific requirements.

## Acceptance tests

- Exhaustive tiny grids over a small alphabet: online output equals the independent 2D oracle.
- Test a wide-short and a narrow-tall match at the same origin; both incomparable maximal candidates must be retained.
- Test all boundary faces, one-cell dimensions, repeated shapes at different offsets, and strict `EMPTY` values.
- Test overlap across already-covered cells and corner-join cases; reconstruction must match the source grid exactly.
- Test transitive reduction separately from the rule that maximal children cover all parent cells.
- For 3D, repeat the oracle comparison on tiny volumes and check all six faces.
- Benchmark exhaustive-oracle growth to document practical test sizes; do not infer general asymptotic bounds from small tests.

## Unresolved design

The face-diversity rule, wildcard/empty semantics, rotations/reflections, and exact meaning of “maximal” remain open; see [DESIGN_OPTIONS.md](../DESIGN_OPTIONS.md#b-geometry-and-empty-cells).
