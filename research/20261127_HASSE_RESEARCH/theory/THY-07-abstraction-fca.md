# THY-07 — Abstraction tiers and Formal Concept Analysis

## Definition

(analysis) For a formal context `(O,A,I)`, `O` is a set of objects, `A` attributes, and `o I a` means object `o` has attribute `a`. Derivations `X'` and `Y'` map sets to common attributes/objects. A formal concept `(E,J)` is closed when `E'=J` and `J'=E`; this extends the conversation's Extent/Intent account [T21, L1120–1134](../../20261127_HASSE_CONVERSATION.md#L1120). Concepts are ordered by extent inclusion (dually, reverse intent inclusion). A class from shared outside frames is an extent of fillers with a closed intent of frames.

A proposed abstraction hierarchy indexes dimension `d` (spatial axes) separately from tier `m` (abstraction complexity): tier 0 literal, tier 1 class, tier 2 relation/schema, tier 3 meta-schema [T16, L774–789](../../20261127_HASSE_CONVERSATION.md#L774).

## Argument

1. (analysis) `Berlin` and `Tokyo` need not have identical contexts. A broad exact shared frame can define a broader extent; Japan-specific frames define a narrower extent containing Tokyo plus other members [T20, L1084–1108](../../20261127_HASSE_CONVERSATION.md#L1084), [T21, L1120–1134](../../20261127_HASSE_CONVERSATION.md#L1120).
2. (analysis) FCA closure, unlike Jaccard similarity, is exact relative to the selected incidence relation (CLM-46/51). It can produce many concepts; a support filter changes the lattice and must be stated [T21, L1120–1140](../../20261127_HASSE_CONVERSATION.md#L1120).
3. (analysis) Tier 2 relations encode valid tuples, not only individually valid slot fillers. Tier 3 schemas over relations are a further research proposal, without a current induction rule [T16, L774–789](../../20261127_HASSE_CONVERSATION.md#L774), [T16, L795–807](../../20261127_HASSE_CONVERSATION.md#L795).
4. Dimension and tier can coexist in one model schema, but they are semantically unlike coordinate axes (CLM-42/43). Represent both as tagged domains, not one untyped coordinate vector. (analysis)

## Worked examples

(analysis) The incidence tables below compute formal closures by direct intersection.

Incidence table:

(analysis) This small relation computes a broad and a narrower closed concept.

| Filler object | `traveled to _` | `visited in Japan _` |
|---|---:|---:|
| Berlin | 1 | 0 |
| Tokyo | 1 | 1 |
| Osaka | 1 | 1 |

Closure yields:

| Extent | Intent | Meaning |
|---|---|---|
| `{Berlin, Tokyo, Osaka}` | `{traveled to _}` | broad city-like class |
| `{Tokyo, Osaka}` | `{traveled to _, visited in Japan _}` | narrower subclass |

(analysis) For a 2D example, let frame A be `aaa/___/aaa` with side anchors `a`, and frame B be `bbb/___/bbb` with side anchors `b`; each `_` is a 1×1 center slot. The four input boxes are `aaa/aRa/aaa`, `aaa/aBa/aaa`, `bbb/bRb/bbb`, and `bbb/bBb/bbb`, where `R` and `B` are the red and blue filler symbols. Incidence therefore has extent `{R,B}` and intent `{frameA,frameB}`; each realization is a whole 3×3 box with an exact center fill.

(analysis) The relation `{(Japan,Tokyo),(Germany,Berlin)}` cannot be replaced by the Cartesian product of its projections. A ternary relation also cannot in general be reconstructed from pairwise projections (CLM-53).

## Relation to the implementation

- Existing graph vertices are exact literals; no FCA class nodes or slots are present [ngrams v3 retained set](../../../ngrams/README.md#L66-L68).
- The current `PositionedVertex`/graph fields have a structural allowlist and no content keyed index; new concept objects should be extension-owned [context-trace](../../../context-trace/README.md#L68-L76).
- FCA and distributional semantics are absent; class induction belongs in a post-pass or separate crate selected by DEC-11.

## Verdict

FCA concepts and the extent/intent order are established mathematical tools. Their use for semantic classes is a design choice; tiers 2–3 and a unified order remain proposed. CLM-41–48/51.

## Used by

GOAL-06, GOAL-07, GOAL-09, GOAL-10, GOAL-11.
