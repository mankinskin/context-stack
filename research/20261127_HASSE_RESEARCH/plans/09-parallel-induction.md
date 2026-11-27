# Plan 09 — Parallel and GPU-Assisted Induction

## Motivation

The conversation proposes GPU acceleration for matching, rolling hashes, sorting candidate anchors, boundary expansion, and face-context filtering, while keeping irregular graph mutation on the CPU. This is a plausible split only after the CPU algorithm is correct and profiling identifies suitable bottlenecks.

## Proposed changes

1. Profile the correct CPU implementation on representative inputs and report time by stage.
2. Select one bulk operation (for example, anchor hashing/grouping) with a stable input/output contract.
3. Implement a GPU candidate generator; treat hashes as candidate keys only.
4. Verify every candidate exactly before graph insertion.
5. Keep graph mutation, transitive reduction, and staged dissolution on CPU for the initial version.
6. Add additional kernels only after the first stage is correct and produces end-to-end benefit.

## Dependencies

[Plan 02](02-literal-dag.md) or [Plan 03](03-multidimensional-induction.md), plus [Plan 01](01-oracle-and-formal-spec.md). The GPU path is not a prerequisite for any application.

## Acceptance tests

- GPU candidate output is a superset of every exact CPU match; after exact verification, accepted matches equal the CPU oracle’s set.
- Inject hash collisions deliberately and verify no false match reaches the graph.
- Test deterministic output across runs and device configurations where feasible.
- Compare full graph outputs with CPU results after insertion and dissolution.
- Measure end-to-end throughput, transfer overhead, memory use, candidate count, and CPU/GPU utilization.
- Retain the GPU path only if it improves a stated target workload without changing results.

## Deferred choices

CUDA, Vulkan compute, and WebGPU are alternatives. Rolling hashes, Zobrist hashes, and exact packed comparison have different collision/performance properties. The conversation’s “milliseconds” and “O(1) amortized” claims require measurement and are not assumed here.
