# GOAL-12 — Provenance-aware text generation and hybrid uses

## 1. Motivation

The author asks how the 1D graph might generate text and combine exact fragments with semantic slots [T1, L18–40](../../../20261127_HASSE_CONVERSATION.md#L18), [T14, L659–689](../../../20261127_HASSE_CONVERSATION.md#L659), [T15, L712–735](../../../20261127_HASSE_CONVERSATION.md#L712). Claims CLM-37–40/67; see THY-10.

## 2. Current state in the repo

- **Exists:** search, occurrence contexts, read API and exact graph provenance [read/search commands](../../../../context-api/README.md#L17-L19), [search views](../../../../context-api/README.md#L61-L66).
- **Partial:** no generator, next-fragment scoring, model mixing, speculative decoding or constrained decoder.
- **New:** separate generator service that returns output plus source occurrences, derivation and independent validity labels.

## 3. Concrete changes

**Common:** do not promise truth from source provenance. First implement deterministic suffix retrieval; later add template-based candidate selection, source attribution, probability mixing, speculative draft/verify and grammar-constrained decoding as separate modes (DEC-16/A–C). Keep public tools under context-api.

## 4. Acceptance tests

- **GOAL-12/AT-1 — DEC-16/B:** corpus contains phrase `the cat sleeps`; prompt `the cat`; generator returns continuation ` sleeps` from `input0` span `[7,14)`. Lane: context-api acceptance.
- **GOAL-12/AT-2 — DEC-16/C:** corpus has facts `Tokyo is in Japan` and `Berlin is in Germany`; a composed candidate `Tokyo is in Germany` must carry no single sentence provenance and must be marked unsupported by evidence validator. Lane: context-api acceptance.
- **GOAL-12/AT-3 — DEC-16/A:** unknown prompt suffix with no graph match returns explicit no-candidate rather than fabricated source citation. Lane: context-api acceptance.
- **GOAL-12/AT-4 — DEC-16/C:** a constrained decoder with grammar `S→aSb | ε`, restricted to non-empty derivations of depth 1–3, returns exactly `{ab,aabb,aaabbb}` and rejects `aabbb`. Lane: context-api acceptance.
- **GOAL-12/AT-5 — DEC-16/C:** speculative mode emits for corpus `the cat sleeps`, prompt `the`, and draft `cat sleeps`, verifier accepts the two-token draft and reports source spans `cat@[4,7)` and `sleeps@[8,14)`; a draft `cat barks` accepts only `cat` and then resumes verifier generation with `sleeps`; the final output is `the cat sleeps`. Lane: context-api acceptance.

## 5. Dependencies

- **Dependencies:** GOAL-01; GOAL-08/09 for abstract generation.
- **Open questions:** DEC-10, DEC-12, DEC-14, DEC-16.
