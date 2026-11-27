# THY-01 — Positional containment and Hasse covers

## Definition

Let each distinct finite string or axis-aligned labeled box be an element of `V`. Define `x ≤ y` iff the content of `x` occurs as a contiguous interval/sub-box of `y` at at least one translation. Equal contents are one element. This is a finite partial order: reflexive, antisymmetric on canonical content, and transitive. An occurrence is `(y, offset)`; its offset is not part of the order element. A cover `x ⋖ y` has no `z` with `x < z < y`. A Hasse diagram retains these cover pairs; a positional composition may retain every occurrence label `(offset,x)` for each cover.

## Argument

1. (analysis) Containment composes: an occurrence of `x` in `z` and `z` in `y` translate to an occurrence of `x` in `y`.
2. (analysis) If each item has a canonical content identity, mutual containment implies equal content and therefore the same element.
3. (analysis) Removing transitive edges preserves reachability, but removing duplicate offsets would lose occurrence reconstruction. Keep cover topology and occurrence labels conceptually distinct.
4. [T9, L397–415](../../20261127_HASSE_CONVERSATION.md#L397) makes this identification; CLM-01 and CLM-02 qualify its multigraph wording. (analysis) The graph is therefore a labeled cover DAG, not literally a multigraph poset unless its occurrence edges are modeled as parallel labels.

## Worked examples

**1D `ababa`:** positions are numbered from zero.

(analysis) The occurrence intervals below show the actual inclusion reduction.

(analysis) The table derives the cover occurrences from the content spans.

| Candidate child in `ababa` | Occurrence offsets | Contained in `aba`? | Parent cover labels |
|---|---:|---|---|
| `aba` | 0, 2 | no | `(0,aba)`, `(2,aba)` |
| `ba` | 1, 3 | yes, at 1 inside `aba@0` and at 1 inside `aba@2` | omitted as a direct cover |
| `a` | 0,2,4 | yes, via `aba` | omitted as direct cover |

The full cover is `aba@0` plus `aba@2`; their union covers positions 0–4 and overlaps at position 2.

**2D occurrence labels:** a 3×2 grid `[[a,b,a],[c,d,e]]` contains the atom `a` at offsets `(0,0)` and `(2,0)`. It has one child content element and two occurrence labels; reachability does not distinguish offsets, but reconstruction does. (analysis)

## Relation to the implementation

- `context-trace/README.md` describes `Occurrence`, `Composition`, `PositionedVertex` and `Navigate` [occurrence type](../../../context-trace/src/positioned/model/composition.rs#L26), [composition type](../../../context-trace/src/positioned/model/composition.rs#L114), [vertex type](../../../context-trace/src/positioned/model/vertex.rs#L39-L47).
- `ngrams/README.md` says v3 stores every maximal proper retained occurrence with character offsets, overlaps allowed, and drops contained/duplicate occurrences [v3 composition](../../../ngrams/README.md#L66-L75).
- `context-insert/README.md` places mutation in `GraphEdit` and insertion on `Response` [insert](../../../context-insert/README.md#L17-L26). No other crate should mutate the graph.

## Verdict

CLM-01 is established; CLM-02 is overstated because offsets label embeddings, while the Hasse order acts on content. This distinction is the base invariant for GOAL-01, GOAL-04 and GOAL-06.

## Used by

GOAL-01, GOAL-04, GOAL-05, GOAL-06, GOAL-13.
