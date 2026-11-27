# Plan 07 — Voxel Reuse and Rendering Compilation

## Motivation

The conversation suggests using repeated 3D fragments to reduce redundant voxel storage, then compiling to a GPU-friendly structure. The Hasse graph is best treated initially as an authoring/indexing representation; the runtime format is a separate decision.

## Proposed changes

1. Choose voxel symbol and attribute semantics (occupancy, material, color, normals).
2. Validate 3D fragment matching and exact reconstruction using [Plan 03](03-multidimensional-induction.md).
3. Implement an offline compiler from the validated graph to one selected runtime path:
   - SVO/SVDAG;
   - BLAS/TLAS or instancing;
   - brick map/3D DDA;
   - extracted mesh/surface.
4. Preserve an explicit mapping from runtime primitives/instances back to canonical fragments and source offsets if provenance is needed.
5. Compare against an uncompressed reference volume and a conventional baseline.

## Dependencies

Validated 3D geometry from [Plan 03](03-multidimensional-induction.md). No FCA or language-generation dependency unless abstract voxel styles are explicitly chosen.

## Acceptance tests

- Compiled output reconstructs the same occupancy and attributes as the source for every test asset.
- Compare rendered images or ray hits against a trusted dense-volume reference over fixed camera/ray sets.
- Include non-power-of-two dimensions, non-aligned repeated pieces, empty regions, overlaps, and materials.
- Measure build time, memory, compressed size, GPU memory traffic, frame time, and quality on target hardware.
- Compare each selected runtime route against at least one standard baseline; do not assume the Hasse representation is faster.

## Deferred choice

The conversation recommends SVDAG in one thread and direct BVH/brick/mesh alternatives in another. Select one based on target queries and benchmarks; “arbitrary offsets” in the authoring graph do not automatically translate into a faster GPU structure.
