# GOAL-10 — Distributional inside/outside semantics

## 1. Motivation

The author proposes recursive semantics from context occurrence and asks whether inside/outside signatures can propagate [T2, L42–60](../../../20261127_HASSE_CONVERSATION.md#L42), [T18, L917–945](../../../20261127_HASSE_CONVERSATION.md#L917). Claims CLM-39/40/44/46/51; see THY-06.

## 2. Current state in the repo

- **Exists:** literal parent occurrences and graph navigation [positioned model](../../../../context-trace/src/positioned/model/vertex.rs#L39-L47).
- **Partial:** context search returns literal contexts but no weighted signatures, prototypes or fixed-point updates.
- **New:** sidecar context vectors and convergence/evaluation tests; no modification to literal node identity.

## 3. Concrete changes

**Common:** expose occurrence/context features from read-only graph traversal. Store inside and outside vectors separately, with evidence IDs for every nonzero feature. Implement damped update only as DEC-10/C annotation, not class membership. Store sparse prototype contexts and separate inside/outside signatures; version every update and stop on a specified norm tolerance or iteration cap.

## 4. Acceptance tests

- **GOAL-10/AT-1 — DEC-10/C:** four miniature sentences `the cat sleeps`, `the dog sleeps`, `feed the cat`, `feed the dog`; exact frame counts for `cat` and `dog` are each 2 and vectors equal. Lane: new oracle layer.
- **GOAL-10/AT-2 — DEC-10/C:** distinct frames `visited Tokyo` and `visited Berlin` yield different weighted signatures; changing a score never changes literal graph diff. Lane: exhaustive small inputs.
- **GOAL-10/AT-3 — DEC-10/C:** run damped update on the four-sentence corpus for at most 50 iterations at tolerance 1e-6; assert finite vectors and either norm delta ≤1e-6 or explicit non-convergence status. Lane: new oracle layer.
- **GOAL-10/AT-4 — DEC-10/C:** every nonzero prototype weight cites at least one source occurrence and exact frame ID. Lane: new oracle layer.

## 5. Dependencies

- **Dependencies:** GOAL-01; GOAL-07 optional.
- **Open questions:** DEC-08, DEC-10, DEC-11.
