# GOAL-08 — Typed gapped templates and long-range bindings

## 1. Motivation

The author wants abstract nodes to constrain wildcard gaps, support long-range coherence and carry repeated variables [T15, L712–732](../../../20261127_HASSE_CONVERSATION.md#L712), [T22, L1187–1207](../../../20261127_HASSE_CONVERSATION.md#L1187). Claims CLM-39–40/50; see THY-06/08/10.

## 2. Current state in the repo

- **Exists:** exact positioned literal graph, maximal covers and a search/insert response pipeline.
- **Partial:** reader has staged roots [stage model](../../../../context-read/README.md#L21-L32) but no wildcard, variable, slot, active-template stack or variable binding support.
- **New:** typed slots, fixed or elastic anchors, template induction and generation-time environment. This is an extension layer; `read` remains the only public graph mutation interface.

## 3. Concrete changes

**Common:** induce after literal graph; retain literal roots and fragments. DEC-12/A first; consider elastic B only after fixed slots pass. Place API behind context-api and do not alter trace/search/insert layering.

**DEC-11/B + DEC-12/A:**

```rust
struct TemplateId(u64);
struct ClassId(u64);
struct OccurrenceId(u64);
struct GapId(u32);
struct NodeId(u64);
struct SlotId(u16);
struct Slot { id: SlotId, sort: ClassId, width: Option<usize>, repeated_as: Option<SlotId> }
struct Anchor { literal: VertexIndex, segment_index: usize }
struct Template { id: TemplateId, slots: Vec<Slot>, anchors: Vec<Anchor>,
    order: Vec<TemplatePart>, support: BTreeSet<OccurrenceId> }
enum TemplatePart { Anchor(usize), Slot(SlotId), Gap(GapId) }
struct ActiveBinding { slot: SlotId, value: NodeId, source: OccurrenceId }
struct ActiveTemplate { template: TemplateId, next_part: usize, bindings: BTreeMap<SlotId,NodeId> }
```

1. Group literal frames only when their anchor sequence and slot boundaries match exactly.
2. Require at least two distinct fillers and the declared support rule; never create unconstrained wildcard holes.
3. Bind repeated slot IDs to one value; reject a continuation if it conflicts with active binding.
4. Run generation with an explicit stack of active templates; expire a frame only on closure, rejection or defined scope boundary.
5. Add elastic anchors only as DEC-12/B, with measured offsets computed after slot materialization.

**Invariants (DEC-11/B + DEC-12/A):** slot IDs are unique and local; each slot has a declared sort; repeated IDs bind to the same value; fixed geometry must match; frame anchors reconstruct the source occurrence; no unconstrained wildcard is generated.

**Algorithm (DEC-11/B + DEC-12/A):** group same frames → identify typed filler classes → create slots → validate repeated bindings → maintain the active-template stack during generation.

**Binding/materialization details (DEC-12/A):** a fixed slot binds a content node whose width equals its declared extent; repeated slot IDs reuse that binding. Variable-length fillers are deferred to DEC-12/B, where later anchor positions are computed after substitution rather than stored as absolute literal offsets.

**DEC-12/B (elastic follow-up):** a template anchor is stored relative to a preceding segment boundary; materialization computes subsequent concrete offsets from the selected filler widths. The first fixed-span path remains the correctness oracle for this later option.

## 4. Acceptance tests

- **GOAL-08/AT-1 — DEC-12/A:** `in Berlin today`, `in Tokyo today`, `in Oslo today` produce template `in [CITY] today` with exactly one slot and three supported fillers. Lane: new oracle layer.
- **GOAL-08/AT-2 — DEC-12/A:** one frame `in Berlin today` alone produces no class-backed template at support 2. Lane: exhaustive small inputs.
- **GOAL-08/AT-3 — DEC-12/A:** active template binds `$person=DrAris`; a repeated `$person` slot rejects `DrBea` and accepts `DrAris`. Lane: context-api acceptance.
- **GOAL-08/AT-4 — DEC-12/B:** template `Welcome to [CITY]!` renders `San Francisco` as exact string `Welcome to San Francisco!`; computed start of `!` is 24 Unicode scalars after `Welcome to ` (13) plus `San Francisco` (13) = 26? Use direct count: `Welcome`7 + space1=8 + `to`2=10 + space1=11; San=3 + space=1 + Francisco=9 =>13; total before ! =24. Assert index 24 and output length 25. Lane: new oracle layer.
- **GOAL-08/AT-5 — DEC-12/A:** unknown wildcard `*` with no declared class is rejected; no template node emitted. Lane: exhaustive small inputs.

## 5. Dependencies

- **Dependencies:** GOAL-05, GOAL-06, GOAL-07.
- **Open questions:** DEC-10, DEC-11, DEC-12, DEC-13, DEC-15.
