# GOAL-02 — Periodic-run nodes

## 1. Motivation

The author explicitly notes that `a^n` currently keeps every length and proposes special nodes to save space [T6, L203–224], [T6, L232–240](../../../20261127_HASSE_CONVERSATION.md#L232). CLM-09/10 make the complexity question explicit; see THY-02/03.

## 2. Current state in the repo

- **Exists:** repeated substrings and positioned covers in [v3 ngrams](../../../../ngrams/README.md#L66-L75); periodic read cases are fixture scenarios [reader plan](../../../../context-read/agents/plans/20261122_PLAN_POSITIONED_READER.md#L351-L366).
- **Partial:** the reader plan lists `a^n` self-expansion and periodic partial-tail deviations, but no run-family node [reader plan](../../../../context-read/agents/plans/20261122_PLAN_POSITIONED_READER.md#L351-L366).
- **New:** an optional compressed run view with exact expansion to ordinary nodes; don't replace canonical vertex set by default.

## 3. Concrete changes

**Common:** measure explicit and compressed forms against identical occurrence/query APIs.

**DEC-03/B (only if measurements justify):** define `RunFamily { base: Vec<Symbol>, min_repeats, max_repeats, source_occurrences }`; retain exact `a^k` virtual member identity on expansion. Keep serialization opt-in.

1. Detect a periodic candidate only after exact period verification.
2. Store period and repetition interval; do not infer all intermediate labels are equivalent.
3. Resolve virtual member `base^k` to its exact occurrence list and cover.
4. Fall back to explicit nodes when period contains a partial tail or a query requires an interior offset.

## 4. Acceptance tests

- **GOAL-02/AT-1 — DEC-03/A:** `aaaaaa` explicit mode returns labels `a,aa,aaa,aaaa,aaaaa,aaaaaa` when selected by the configured corpus rule; root cover equals oracle output. Lane: ngrams oracle.
- **GOAL-02/AT-2 — DEC-03/B:** compressed `a^1000` expands exactly to the explicit canonical member set and every member's occurrence offsets; no query result differs. Lane: exhaustive small inputs with n≤10 and one stress case.
- **GOAL-02/AT-3 — DEC-03/B:** `(ab)^4a` is not collapsed into a pure `(ab)^k` family; the trailing partial period remains explicit. Lane: v3 fixtures.

## 5. Dependencies

- **Dependencies:** GOAL-01.
- **Open questions:** DEC-02, DEC-03.
