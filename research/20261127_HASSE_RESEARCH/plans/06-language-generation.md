# Plan 06 — Language Continuation and Long-Range Coherence

## Motivation

The proposed 1D generator uses the longest matching prompt suffix, traverses corpus continuations, and ranks candidate fragments. Later proposals add abstract classes, gapped templates, coreference bindings, and a hybrid neural model. These should be evaluated as staged experiments rather than assumed benefits.

## Proposed changes

### Baseline: literal continuation

- Define tokenization, context lookup, candidate continuation boundaries, scoring, fallback, and termination.
- Keep candidate provenance: source corpus items and matching offsets.
- Compare different context lengths and scoring/smoothing policies.

### Optional extension: abstractions and long-range slots

- Add only after exact classes and binding propagation pass their own tests.
- Represent open typed templates and repeated variable IDs in explicit generator state.
- Measure whether slots improve consistency rather than assuming they do.

### Optional extension: neural hybrid

- Specify whether the graph proposes, filters, retrieves evidence for, or verifies model output.
- Record which portion of output is directly supported by retrieved corpus fragments.

## Dependencies

Literal baseline: [Plan 02](02-literal-dag.md). Typed templates: [Plans 04](04-abstraction-and-fca.md) and [05](05-relations-and-slots.md). No voxel or chess dependency.

## Acceptance tests

- Held-out next-token/continuation evaluation against n-gram and retrieval baselines using the same corpus split.
- Report perplexity or ranking metrics, exact-match continuation, latency, memory, and abstention/fallback rates.
- Measure coherence over controlled long-range tasks with repeated entities/variables; count binding violations.
- Verify every claimed provenance citation maps to actual source offsets and survives output concatenation.
- Use leakage-resistant train/test splits (for example, document-level rather than random overlapping windows).
- For hybrid models, ablate graph retrieval and neural components separately; report end-to-end compute and latency.

## Claims to avoid

Exact source fragments do not guarantee that a stitched statement is true, coherent, non-infringing, or safe. “Zero hallucination” and “zero-compute decoding” are not valid acceptance criteria. See [FOUNDATIONS.md](../FOUNDATIONS.md#3-distributional-semantics).
