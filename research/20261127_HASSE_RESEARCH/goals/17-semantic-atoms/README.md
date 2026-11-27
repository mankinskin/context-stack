# GOAL-17 — Semantic atoms over the literal alphabet

## 1. Motivation

The assistant suggests replacing raw characters with semantic atoms, i.e. building the DAG over discrete semantic tokens such as VQ-VAE codes or clustered embedding IDs [T1, L29–29](../../../20261127_HASSE_CONVERSATION.md#L29). This is a choice of atom alphabet, so it belongs to DEC-01, not to tier-2/3 schemas (GOAL-11). Semantic codes are lossy: two different literal spans can receive the same code, so they may add generalization only beside the exact literal graph, never in place of it.

## 2. Current state in the repo

- **Exists:** the oracle's atoms are Unicode scalar values, one `char` each, and offsets count `char`s [ngrams atoms](../../../../ngrams/README.md#L66-L68); the active model stores discrete literal atoms and positioned composites [trace model](../../../../context-trace/src/positioned/model/vertex.rs#L20-L47).
- **Partial:** a caller can change what counts as a symbol only by encoding it before reading; there is no codebook, semantic atom vocabulary or span mapping back to source text.
- **New:** a versioned semantic alphabet, semantic occurrences with literal source spans, and a sidecar graph over code sequences.

## 3. Concrete changes

**Common:** semantic atoms (token clusters, VQ codes, tags) are caller-provided symbols and are not assumed to be learned by the literal graph. The literal graph keeps its DEC-01 literal unit; adding, changing or removing a semantic layer never changes literal vertices, covers or offsets.

**DEC-01/D (semantic atom layer over literal spans):**

```rust
struct SemanticCode(u32);
struct SemanticAlphabet { id: AlphabetId, version: u32, source: AlphabetSource }
enum AlphabetSource { VqCodebook, EmbeddingClusters, Tags }
struct SourceSpan { input: InputId, start: usize, end: usize } // literal atom offsets, half-open
struct SemanticOccurrence { code: SemanticCode, span: SourceSpan }
struct SemanticInput { alphabet: AlphabetId, input: InputId, atoms: Vec<SemanticOccurrence> }
fn source_span(layer: &SemanticLayer, input: InputId, start: usize, len: usize) -> Result<SourceSpan, SpanError>;
fn literal_slice(graph: &LiteralGraph, span: &SourceSpan) -> Result<String, SpanError>;
```

1. Accept semantic sequences only with an explicit alphabet ID and version; each semantic atom carries the literal span it was derived from.
2. Validate spans before building anything: `start < end ≤ input length`, spans strictly increasing and non-overlapping within one input; reject otherwise with `SpanError`.
3. Build the semantic graph as a separate sidecar (DEC-08/C) by running the existing 1D induction over code sequences; its offsets count semantic atoms.
4. Map every semantic fragment occurrence reversibly to source: semantic offsets `[i, i+len)` map to `SourceSpan { start: atoms[i].span.start, end: atoms[i+len-1].span.end }`, and `literal_slice` returns the exact literal text from the literal graph.
5. Keep literal identity authoritative: equal codes never merge literal vertices, and a query for a literal fragment returns only literal occurrences.
6. When the alphabet version changes, invalidate only the semantic sidecar.

**DEC-01/C (domain symbols/tokens):** if a caller wants tokens to be the literal unit itself, that is DEC-01/C and needs no semantic layer.

## 4. Acceptance tests

- **GOAL-17/AT-1 — DEC-01/D:** literal input 0 `the cat sat` (11 scalar atoms under DEC-01/A) with semantic atoms `S3=[0,3)`, `S7=[4,7)`, `S9=[8,11)`. `source_span` for semantic offset 1, length 1 returns `{input 0, 4..7}` and `literal_slice` returns `cat`; semantic offsets 0–2 map to `{input 0, 0..11}` and return `the cat sat`. The literal graph diff before and after adding the layer is empty. Lane: unit test.
- **GOAL-17/AT-2 — DEC-01/D:** inputs 0 `the cat sat` and 1 `the dog sat down`, with `cat` and `dog` both coded `S7`, the first and third words coded as in AT-1, and `down=[12,16)` coded `S12`. The semantic sequence `S3 S7 S9` occurs exactly at `(input 0, 0)` and `(input 1, 0)`; expanding the second returns `{input 1, 0..11}` and `the dog sat`. The literal graph still has distinct `cat` and `dog` content and no `S7` vertex; the literal query `cat` returns only `(input 0, 4)`. Lane: new oracle layer.
- **GOAL-17/AT-3 — DEC-01/D:** for input `the cat sat`, a semantic atom with span `[9,12)` and a pair with overlapping spans `[0,4)` and `[3,7)` are each rejected with `SpanError` before any semantic node is built. Lane: unit test.

## 5. Dependencies

- **Dependencies:** GOAL-01; GOAL-10 optional as a source of clustered IDs.
- **Open questions:** DEC-01, DEC-08, DEC-10.
