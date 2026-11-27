# GOAL-07 — Abstract classes and sub-type lattices

## 1. Motivation

The author asks how partial context compatibility (Berlin/Tokyo) and FCA can fit inside a literal dD graph [T20, L1056–1076](../../../20261127_HASSE_CONVERSATION.md#L1056), [T21, L1116–1140](../../../20261127_HASSE_CONVERSATION.md#L1116). Claims CLM-44–46/51; see THY-06/07.

## 2. Current state in the repo

- **Exists:** exact literal vertices and parent occurrences [trace model](../../../../context-trace/src/positioned/model/vertex.rs#L39-L47); v3 oracle retains literal nodes only [ngrams](../../../../ngrams/README.md#L66-L75).
- **Partial:** context search can report literal ancestor contexts, but no equivalence class objects, FCA closure or fuzzy similarity scores.
- **New:** an FCA layer over explicit frame/filler incidence and optional soft scores kept out of the exact concept lattice.

## 3. Concrete changes

**Common:** build classes post-pass (DEC-11/B), referencing literal IDs and frame identities. Do not equate G6 retention with class support.

**DEC-10/A (exact FCA), optional DEC-10/C (scores as annotations):**

```rust
struct ObjectId(u64);
struct AttributeId(u64);
struct ClassId(u64);
struct LiteralId(u64);
struct Incidence { objects: BTreeMap<ObjectId,BTreeSet<AttributeId>> }
struct FormalConcept { extent: BTreeSet<ObjectId>, intent: BTreeSet<AttributeId> }
struct ClassNode { id: ClassId, concept: FormalConcept, parents: BTreeSet<ClassId> }
struct MemberEdge { class: ClassId, member: ObjectId }
struct SimilarityScore { left: ObjectId, right: ObjectId, metric: Metric, value: f32 }
enum Metric { Jaccard, Cosine }
```

1. Define an attribute as an exact outside frame with slot normalization; record incidence only when a literal fills the same typed slot.
2. Enumerate formal concepts by closure; assert both derivation equalities for every pair.
3. Retain the selected support threshold as metadata, so `all concepts` and support-filtered concepts are distinguishable.
4. Reduce only subset edges within the class layer; use multiple inheritance where membership genuinely overlaps.
5. If soft similarity is enabled, store scores separately and never turn a score threshold into exact membership without an explicit decision.

**DEC-10/A:** reduce subtype links only after closure; emit each immediate strict superset and preserve multiple inheritance.
6. Canonicalize a class from its closed extent/intent, then construct only immediate subset edges within the same sort.
7. On an append, rebuild the affected context attributes and re-close touched extents before publishing the new class snapshot.

**Invariants (DEC-10/A):** incidence is binary and deterministic; every emitted formal concept satisfies both closure equations; class membership references an existing literal/class; specialization is subset-preserving; similarity scores do not alter exact membership.

**Algorithm (DEC-10/A):** normalize frames → build incidence → enumerate closures → apply recorded support threshold → reduce subtype edges → attach optional score annotations.

**Membership semantics (DEC-10/A):** a class denotes its exact extent, not a fuzzy score; a subclass is a strict subset and may have multiple parents when extents overlap. The `intent` is the complete set of frames shared by every extent member, so added frames can change closure and must be recomputed.

**Canonical class identity (DEC-10/A):** class identity is the closed extent/intent pair, not a generated integer or similarity score. Multiple inheritance is represented by multiple immediate superclass links when the extent is a strict subset of each parent. A post-pass rebuilds affected closures after any new context attribute.

## 4. Acceptance tests

- **GOAL-07/AT-1 — DEC-10/A:** incidence `Berlin:{travel}`, `Tokyo:{travel,japan}`, `Osaka:{travel,japan}` yields exactly two concepts with extents `{Berlin,Tokyo,Osaka}` and `{Tokyo,Osaka}` and intents `{travel}` and `{travel,japan}`. Lane: new oracle layer.
- **GOAL-07/AT-2 — DEC-10/A:** singleton incidence `Oslo:{travel}` does not enter the support-2 class if threshold is 2. Lane: exhaustive small inputs.
- **GOAL-07/AT-3 — DEC-10/A:** for every output concept C, recomputed `extent'` equals `intent` and `intent'` equals `extent`. Lane: new oracle layer.
- **GOAL-07/AT-4 — DEC-10/C:** setting similarity threshold 0.8 does not change `FormalConcept` or membership edges; it only adds a score record. Lane: new oracle layer.
- **GOAL-07/AT-5 — DEC-10/A:** sets `CITY={Berlin,Hamburg,Tokyo,Osaka}`, `GERMAN_CITY={Berlin,Hamburg}`, `JAPANESE_CITY={Tokyo,Osaka}` produce covers `CITY→GERMAN_CITY`, `CITY→JAPANESE_CITY`, and each subtype→its two literals; no direct `CITY→Tokyo/Berlin` edges. Lane: new oracle layer.

## 5. Dependencies

- **Dependencies:** GOAL-01, GOAL-05, GOAL-06.
- **Open questions:** DEC-08, DEC-10, DEC-11, DEC-13.
