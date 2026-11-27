# THY-08 — Typed AND/OR nodes, slots, relations and ports

## Definition

(analysis) A unified extension node has an interface/boundary signature, zero or more typed slots, spatial AND edges with offsets/port maps, OR specialization edges, and optionally k-ary relation records [T18, L974–1004](../../20261127_HASSE_CONVERSATION.md#L974), [T22, L1191–1207](../../20261127_HASSE_CONVERSATION.md#L1191), [T30, L1978–1998](../../20261127_HASSE_CONVERSATION.md#L1978). (analysis) Keep relations typed: spatial containment and specialization need not form one order. (analysis) Existing literal nodes are the zero-slot, exact-payload base case; they keep the existing positioned composition unchanged.

## Argument

The representation threads meet in the request for shared slots, typed realizations, and explicit port maps [T18, L974–1004](../../20261127_HASSE_CONVERSATION.md#L974), [T22, L1191–1205](../../20261127_HASSE_CONVERSATION.md#L1191).

1. The conversation's structural threads meet in the request for a common node with inside/outside, AND composition, OR variants, slots, ports and boundary [T17, L834–861](../../20261127_HASSE_CONVERSATION.md#L834), [T27, L1592–1610](../../20261127_HASSE_CONVERSATION.md#L1592).
2. AND means simultaneous parts of one realization; OR means a choice or subtype [T18, L925–944](../../20261127_HASSE_CONVERSATION.md#L925). One node may have both, but a canonical rule must decide when a concrete literal is represented compositionally and when as an explicit exception (T27).
3. Slot IDs are local to a node. An edge map wires parent slots to child ports; binding environments propagate top-down. A k-ary shared relation owns coupled tuples once [T25, L1440–1460](../../20261127_HASSE_CONVERSATION.md#L1440), [T25, L1464–1499](../../20261127_HASSE_CONVERSATION.md#L1464), [T26, L1510–1539](../../20261127_HASSE_CONVERSATION.md#L1510).
4. (analysis) Pairwise relation projections may lose correlations; retain the full k-ary relation unless a lossless join is proved (CLM-53).

## Worked examples

### Spatial AND versus conceptual OR

| Edge | Meaning | Example | Composition rule |
|---|---|---|---|
| AND / spatial | all parts participate in one realization at coordinates | frame@0 AND pane@1 | coordinate coverage and overlap agreement |
| OR / specialization | choose one subtype or a tuple realization | CITY→Tokyo OR CITY→Berlin | membership/typed compatibility, not spatial union |


### Required node-kind/tier classification

| Tier | Node kind | Slots | AND children | OR children | `(d,m)` example |
|---:|---|---|---|---|---|
| 0 | literal | none | positioned maximal proper children | none | `(1,0)` string; `(3,0)` voxel box |
| 1 | class | no template slots; members define the choice domain | none for a pure class | member literals and narrower subclasses | `(0,1)` `[CITY]` |
| 2 | template / relation | template has typed slots; relation has k typed ports | template anchors and slot refs | narrower templates; relation tuple/subrelation alternatives | `(1,2)` `Capital(country,city)` |
| 3 | meta-schema | parameters over schemas/rules | schema composition | specialized schema families | `(d,3)` transformation/grammar orbit |
| hybrid | AND+OR node | arbitrary validated slots | fixed layout | exception/variant branch | e.g. idiom override |

The `(d,m)` shorthand is descriptive, not an asserted mathematical coordinate system (CLM-42).

### Port-wiring scenarios A–C

The cases follow the conversation’s wiring examples: [T30, L1978–2000](../../20261127_HASSE_CONVERSATION.md#L1978), [T30, L2002–2016](../../20261127_HASSE_CONVERSATION.md#L2002), [T30, L2020–2034](../../20261127_HASSE_CONVERSATION.md#L2020).

| Scenario | Parent slots | Child ports | Map | Check |
|---|---|---|---|---|
| A: child `$0 is in $1`; parent `$0 visited $1, which is in $2` | person, city, country | city, country | `{1→0,2→1}` | unused parent person does not become a child argument |
| B: parent `from $0 to $1`; children `from $0 to` and `$0 to $1` | origin, destination | left has origin; right has both | `{0→0}` and `{0→0,1→1}` | binding origin reaches both overlaps consistently |
| C: general CITY×COUNTRY narrowed to Japan-city pair | city, country | city | `{0→0}` plus fixed country `Japan` | country is constrained, not silently discarded |

### OR transitive reduction and coupled join

(analysis) Let `[CITY]={Berlin,Hamburg,Tokyo,Osaka}`, `[GERMAN_CITY]={Berlin,Hamburg}`, and `[JAPANESE_CITY]={Tokyo,Osaka}`. The OR cover edges are `CITY→GERMAN_CITY`, `CITY→JAPANESE_CITY`, then each subtype to its two literal members; `CITY→Tokyo` and `CITY→Berlin` are omitted as transitive shortcuts. In template `$city, $country`, the relation tuples `{(Tokyo,Japan),(Berlin,Germany)}` give a join: binding `$city=Tokyo` returns only `Japan`, while the unbound slot product must not invent `(Tokyo,Germany)`.

### Hybrid idiom override

(analysis) `kick the [OBJECT]` has an AND realization for the fixed frame and typed object slot, plus an explicit OR exception for literal `kick the bucket`. The ordinary `kick the ball` remains compositionally derivable; the idiom node is not removed based only on structural coverage. (analysis)

### 2D boundary + abstract hybrid

(analysis) A 2×2 wall node has spatial AND children `frame@(0,0)` and `pane@(...)`, with a `PANE_STYLE` slot constrained by OR choices `[clear]` or `[stained]`. A particular pane occurrence must fill the same slot binding wherever overlapping child templates refer to it. This example keeps geometry/port semantics distinct.

## Relation to the implementation

- Current trace model has `Occurrence`, `Composition`, `PositionedVertex`; graph writes are sealed and higher-level mutation belongs to context-insert [trace](../../../context-trace/src/positioned/model/vertex.rs#L32-L47), [insert](../../../context-insert/README.md#L62-L70).
- New fields on existing graph vertices conflict with its structural allowlist and no-content-index rule [binding rules](../../../context-trace/README.md#L68-L76). Put abstraction nodes and typed edges in an extension layer.
- `context-api` is the public command boundary; only read/create/import add graph vertices [API](../../../context-api/README.md#L17-L19).

## Verdict

Typed AND/OR is a coherent proposed schema, not a proven single Hasse order. Port maps are technically useful only with explicit arity, variance, binding consistency and canonicalization rules. CLM-26–30/42/43/48/49/52–56.

## Used by

GOAL-06, GOAL-07, GOAL-08, GOAL-09, GOAL-11, GOAL-12.
