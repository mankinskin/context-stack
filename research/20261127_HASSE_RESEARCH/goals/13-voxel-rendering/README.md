# GOAL-13 — Voxel compression and rendering

## 1. Motivation

The author wants to use a dD Hasse representation for efficient sparse voxel structures and asks whether SVDAG conversion is necessary [T10, L465–480](../../../20261127_HASSE_CONVERSATION.md#L465), [T11, L516–553](../../../20261127_HASSE_CONVERSATION.md#L516). Claims CLM-28–32; see THY-05.

## 2. Current state in the repo

- **Exists:** no voxel/grid model or renderer is listed in the [repository map](../../../../README.md#L7-L21); positioned storage is 1D [trace model](../../../../context-trace/src/positioned/model/vertex.rs#L39-L47).
- **Partial:** dD literals (GOAL-04) would provide an authoring representation only.
- **New:** lossless compiler to SVDAG, BVH/instance or brick-map runtime; measured against a plain grid and each other.

## 3. Concrete changes

**Common:** preserve authoritative Hasse graph; compiler emits a separate runtime object. Exact EMPTY/material policy and transforms are explicit; overlapping child covers must be partitioned or composited before raster/ray traversal.

**DEC-17/A + DEC-17/B + DEC-17/C (choose exactly one path):** compile only after GOAL-04; store build metadata and byte counts. No claim that arbitrary Hasse fragments render directly in GPU shaders.

## 4. Acceptance tests

- **GOAL-13/AT-1 — DEC-17/A:** compile a 2×2×2 binary cube and reconstruct all 8 voxel values exactly from SVDAG traversal. Lane: new oracle layer.
- **GOAL-13/AT-2 — DEC-17/B:** two identical 2×2×2 bricks at distinct offsets produce two instances referencing one canonical brick; reconstructed volume equals source. Lane: new oracle layer.
- **GOAL-13/AT-3 — DEC-17/C:** 4×4×4 atlas brick decode is byte-for-byte identical to source material IDs; report—not assert—a performance win. Lane: new oracle layer.

## 5. Dependencies

- **Dependencies:** GOAL-04, GOAL-05.
- **Open questions:** DEC-05, DEC-06, DEC-17.
