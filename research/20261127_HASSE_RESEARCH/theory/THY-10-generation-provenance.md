# THY-10 — Generation, provenance and truth

## Definition

(analysis) A generated output may carry (1) provenance to source occurrences for each emitted literal fragment, (2) a derivation showing how edges/slots composed it, and (3) a truth or task-validity judgment from an external checker. These are separate properties. Provenance is not entailment.

## Argument

The assistant's generation proposals include longest suffix matching, overlap continuation, candidate scoring and hybrid use (T1/T14). It also states that stitching true fragments can create a false statement [T14, L681–689](../../20261127_HASSE_CONVERSATION.md#L681), which defeats the claimed “zero hallucination” guarantee [T3, L115–115](../../20261127_HASSE_CONVERSATION.md#L115) (CLM-37/38/67). Use the graph to expose evidence and constraints; use domain checks or calibrated models to judge generated assertions. (analysis)

## Worked examples

(analysis) These cases separate source-span provenance from semantic entailment.

| Stored fragments | Stitch | Provenance | Truth |
|---|---|---|---|
| `Tokyo is in Japan` and `Berlin is in Germany` | `Tokyo is in Germany` | both word spans may have corpus origins | false relation; evidence path must not assert entailment |
| `kick the ball` and `kick the bucket` | template slot fill | emits source phrase | context/idiom meaning differs; literal structure alone does not choose semantics |
| `P` prefix continuation fragments | sample a candidate | each edge has occurrence pointer | novel concatenation may be unobserved, even with full span citations |

## Relation to the implementation

- `context-api` exposes search/occurrence contexts and a public `read` command, but no generation command [commands](../../../context-api/README.md#L61-L66).
- Existing graph stores exact literal content/positions, not truth labels or generation scores [ngrams](../../../ngrams/README.md#L66-L75).

## Verdict

Traceable source fragments are possible; zero hallucination is incorrect as a truth guarantee. CLM-37/38/67.

## Used by

GOAL-12, GOAL-13, GOAL-14, GOAL-15.
